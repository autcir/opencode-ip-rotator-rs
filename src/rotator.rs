use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::process::Command;

use crate::config::Config;
use crate::db::Db;
use crate::http::probe_client;
use crate::metrics::UsageStats;
use crate::proxy_pool::ProxyPool;

pub struct IpHistoryEntry {
    pub ip: String,
    pub country: String,
    pub flag: String,
    pub timestamp: String,
    pub reason: String,
}

pub struct Rotator {
    pub cfg: Config,
    pub db: Arc<Db>,
    pub proxy_pool: Arc<ProxyPool>,
    pub usage: Arc<UsageStats>,
    probe: reqwest::Client,
    rotation_lock: tokio::sync::Mutex<()>,
    current_ip: RwLock<Option<String>>,
    rotation_count: AtomicU64,
    ip_history: Mutex<VecDeque<IpHistoryEntry>>,
    last_trigger: Mutex<Option<Instant>>,
    rotating: AtomicBool,
    rotate_notify: tokio::sync::Notify,
    exhausted_ips: Mutex<HashMap<String, Instant>>,
}

struct RotatingGuard<'a> {
    flag: &'a AtomicBool,
    notify: &'a tokio::sync::Notify,
}

impl Drop for RotatingGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

impl Rotator {
    pub fn new(
        cfg: Config,
        db: Arc<Db>,
        proxy_pool: Arc<ProxyPool>,
        usage: Arc<UsageStats>,
    ) -> Self {
        let probe = probe_client(None, Duration::from_secs(8));
        Self {
            cfg,
            db,
            proxy_pool,
            usage,
            probe,
            rotation_lock: tokio::sync::Mutex::new(()),
            current_ip: RwLock::new(None),
            rotation_count: AtomicU64::new(0),
            ip_history: Mutex::new(VecDeque::new()),
            last_trigger: Mutex::new(None),
            rotating: AtomicBool::new(false),
            rotate_notify: tokio::sync::Notify::new(),
            exhausted_ips: Mutex::new(HashMap::new()),
        }
    }

    pub fn mark_ip_exhausted(&self, ip: &str, ttl_secs: u64) {
        let ttl = ttl_secs.max(60);
        if let Ok(mut map) = self.exhausted_ips.lock() {
            let now = Instant::now();
            map.retain(|_, until| *until > now);
            map.insert(ip.to_string(), now + Duration::from_secs(ttl));
        }
    }

    pub fn is_ip_exhausted(&self, ip: &str) -> bool {
        if let Ok(mut map) = self.exhausted_ips.lock() {
            let now = Instant::now();
            map.retain(|_, until| *until > now);
            return map.contains_key(ip);
        }
        false
    }

    pub fn is_rotating(&self) -> bool {
        self.rotating.load(Ordering::SeqCst)
    }

    /// Waits (bounded) for an in-progress rotation to finish so requests do
    /// not fall back to the exhausted direct host IP while WARP restarts.
    pub async fn wait_rotation_idle(&self, max_secs: u64) {
        let fut = self.rotate_notify.notified();
        tokio::pin!(fut);
        fut.as_mut().enable();
        if self.is_rotating() {
            let _ = tokio::time::timeout(Duration::from_secs(max_secs.max(1)), fut).await;
        }
    }

    pub fn current_ip(&self) -> Option<String> {
        self.current_ip.read().ok().and_then(|g| g.clone())
    }

    pub fn set_current_ip(&self, ip: Option<String>) {
        if let Ok(mut guard) = self.current_ip.write() {
            *guard = ip;
        }
    }

    pub fn rotation_count(&self) -> u64 {
        self.rotation_count.load(Ordering::Relaxed)
    }

    pub fn history_json(&self) -> Vec<Value> {
        self.ip_history
            .lock()
            .map(|h| {
                h.iter()
                    .map(|e| {
                        json!({
                            "ip": e.ip,
                            "country": e.country,
                            "flag": e.flag,
                            "timestamp": e.timestamp,
                            "reason": e.reason,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Verifies the egress IP through WARP's SOCKS proxy regardless of the
    /// current cooldown, updating WARP health from the result. Returns None
    /// only when the WARP path itself is unusable.
    pub async fn warp_egress_ip(&self) -> Option<String> {
        let proxy = self.cfg.warp_proxy_url.clone();
        let timeout = Duration::from_secs(self.cfg.warp_probe_timeout.max(1));
        match tokio::time::timeout(
            timeout,
            public_ip_via_proxy(&proxy, self.cfg.warp_force_ipv6, timeout),
        )
        .await
        {
            Ok(Some(ip)) => {
                self.proxy_pool.mark_warp_healthy();
                Some(ip)
            }
            _ => {
                self.proxy_pool.mark_warp_failed();
                log::warn!(
                    "WARP SOCKS egress probe failed; marking WARP unhealthy for {}s.",
                    self.cfg.warp_failure_cooldown.max(1)
                );
                None
            }
        }
    }

    /// Returns the public egress IP and whether it was verified through WARP
    /// or falls back to the direct host connection.
    pub async fn egress_details(&self) -> (Option<String>, &'static str) {
        if self.proxy_pool.warp_proxy_available().await
            && let Some(ip) = self.warp_egress_ip().await
        {
            return (Some(ip), "warp");
        }
        (public_ip(&self.probe).await, "direct")
    }

    /// Public IP actually used for upstream requests: through WARP's SOCKS
    /// proxy when it is reachable and healthy, otherwise the direct host egress IP.
    pub async fn egress_ip(&self) -> Option<String> {
        self.egress_details().await.0
    }

    pub fn has_active_flow_leases(&self) -> bool {
        self.db.has_active_flow_leases()
    }

    pub fn find_warp_bin(&self) -> Option<String> {
        if let Some(configured) = &self.cfg.warp_cli
            && is_executable(configured)
        {
            return Some(configured.clone());
        }
        if let Ok(path) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path) {
                let candidate = dir.join("warp-cli");
                if is_executable(&candidate) {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }
        let candidates = [
            "/usr/bin/warp-cli",
            "/usr/local/bin/warp-cli",
            "/bin/warp-cli",
            "C:\\Program Files\\Cloudflare\\Cloudflare WARP\\warp-cli.exe",
            "C:\\Program Files (x86)\\Cloudflare\\Cloudflare WARP\\warp-cli.exe",
        ];
        for candidate in candidates {
            if is_executable(candidate) {
                return Some(candidate.to_string());
            }
        }
        None
    }

    /// At startup, make sure WARP is connected in local proxy mode so the
    /// proxy's upstream traffic egresses through Cloudflare WARP.
    pub async fn ensure_warp_ready(&self) {
        if !self.cfg.warp_autoconnect {
            return;
        }
        let Some(warp_bin) = self.find_warp_bin() else {
            log::info!(
                "warp-cli not found: upstream traffic uses the direct host IP until WARP is installed or proxies.txt is populated."
            );
            return;
        };
        if let Some((_, out, err)) = run_warp(&warp_bin, &["--accept-tos", "status"], 10).await {
            let combined = format!("{out}\n{err}");
            if combined.contains("Connected") && combined.contains("Proxy") {
                log::info!("WARP is already connected in proxy mode.");
                return;
            }
        }
        log::info!("Connecting Cloudflare WARP in local proxy mode...");
        let _ = run_warp(&warp_bin, &["--accept-tos", "registration", "new"], 15).await;
        if !self.cfg.in_docker {
            let _ = run_warp(&warp_bin, &["--accept-tos", "mode", "proxy"], 10).await;
        } else {
            let _ = run_warp(&warp_bin, &["--accept-tos", "mode", "warp"], 10).await;
        }
        if let Some((ok, _, _)) = run_warp(&warp_bin, &["--accept-tos", "connect"], 100).await
            && ok
        {
            tokio::time::sleep(Duration::from_secs(2)).await;
            log::info!("WARP connect command succeeded.");
        }
    }

    pub async fn shutdown_cleanup(&self) {
        let Some(warp_bin) = self.find_warp_bin() else {
            return;
        };
        log::info!("Disconnecting WARP and cleaning up...");
        let _ = run_warp(&warp_bin, &["--accept-tos", "disconnect"], 10).await;
        let _ = run_warp(&warp_bin, &["--accept-tos", "registration", "delete"], 10).await;
        log::info!("WARP cleanup complete.");
    }

    async fn on_rotated(&self, new_ip: &str, reason: &str) {
        self.usage.reset_epoch();
        self.set_current_ip(Some(new_ip.to_string()));
        let count = self.rotation_count.fetch_add(1, Ordering::SeqCst) + 1;
        let loc = ip_location(&self.probe, new_ip).await;
        let country = loc
            .get("country")
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string();
        let city = loc
            .get("city")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let flag = loc
            .get("flag")
            .and_then(Value::as_str)
            .unwrap_or("🌐")
            .to_string();
        let timestamp = chrono::Local::now().format("%H:%M:%S").to_string();
        if let Ok(mut history) = self.ip_history.lock() {
            history.push_front(IpHistoryEntry {
                ip: new_ip.to_string(),
                country: country.clone(),
                flag: flag.clone(),
                timestamp,
                reason: reason.to_string(),
            });
            while history.len() > 20 {
                history.pop_back();
            }
        }
        self.db.record_ip(new_ip, &country, &city, &flag);
        log::info!(
            "Guaranteed WARP IP rotation successful! New Verified IP: {new_ip} {flag} ({country}) (Total Rotations: {count})"
        );
        if self.cfg.auto_recycle_threshold > 0 && count >= self.cfg.auto_recycle_threshold {
            self.rotation_count.store(0, Ordering::SeqCst);
            log::warn!(
                "AUTO_RECYCLE_THRESHOLD reached ({count}/{}); rotation counter reset.",
                self.cfg.auto_recycle_threshold
            );
        }
    }

    pub async fn rotate(&self, reason: &str) -> bool {
        let _guard = match self.rotation_lock.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                log::info!(
                    "IP rotation already in progress; skipping duplicate request ({reason})."
                );
                return false;
            }
        };
        self.rotating.store(true, Ordering::SeqCst);
        let _rotating_guard = RotatingGuard {
            flag: &self.rotating,
            notify: &self.rotate_notify,
        };
        if self.has_active_flow_leases() {
            log::info!("IP rotation skipped — an active streaming flow lease is in progress.");
            return false;
        }
        let old_ip = match self.current_ip() {
            Some(ip) => Some(ip),
            None => self.egress_ip().await,
        };
        log::info!(
            "Initiating guaranteed IP rotation... (Reason: {reason} | Current IP: {})",
            old_ip.clone().unwrap_or_else(|| "unknown".to_string())
        );

        if let Some(warp_bin) = self.find_warp_bin() {
            let max_attempts = 6;
            for attempt in 1..=max_attempts {
                log::info!("WARP rotation attempt {attempt}/{max_attempts}...");
                let _ = run_warp(&warp_bin, &["--accept-tos", "disconnect"], 10).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                let _ = run_warp(&warp_bin, &["--accept-tos", "registration", "delete"], 10).await;
                for _ in 0..10 {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    if let Some((_, out, err)) =
                        run_warp(&warp_bin, &["--accept-tos", "registration", "show"], 10).await
                        && (out.contains("Missing registration")
                            || err.contains("Missing registration"))
                    {
                        break;
                    }
                }
                let _ = run_warp(&warp_bin, &["--accept-tos", "registration", "new"], 10).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
                if !self.cfg.in_docker {
                    let _ = run_warp(&warp_bin, &["--accept-tos", "mode", "proxy"], 10).await;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                let connect_ok = run_warp(&warp_bin, &["--accept-tos", "connect"], 100)
                    .await
                    .map(|(ok, _, _)| ok)
                    .unwrap_or(false);
                if connect_ok {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    if let Some(new_ip) = self.warp_egress_ip().await {
                        if Some(&new_ip) == old_ip.as_ref() {
                            log::warn!(
                                "Attempt {attempt}: Assigned IP ({new_ip}) was identical to old IP; retrying fresh registration..."
                            );
                        } else if attempt < max_attempts && self.is_ip_exhausted(&new_ip) {
                            log::warn!(
                                "Attempt {attempt}: Assigned IP ({new_ip}) is marked quota-exhausted; rotating again..."
                            );
                        } else {
                            self.on_rotated(&new_ip, reason).await;
                            return true;
                        }
                    }
                }
            }
        } else {
            log::warn!("WARP CLI ('warp-cli') not found locally. Trying proxy pool rotation...");
        }

        // Proxy pool fallback: find a proxy whose egress IP differs.
        let proxies = self.proxy_pool.snapshot();
        if !proxies.is_empty() {
            let start = self.proxy_pool.len();
            for i in 0..proxies.len().min(8) {
                let proxy = &proxies[(start + i) % proxies.len()];
                if let Some(new_ip) =
                    public_ip_via_proxy(proxy, false, Duration::from_secs(10)).await
                    && Some(&new_ip) != old_ip.as_ref()
                    && !self.is_ip_exhausted(&new_ip)
                {
                    self.on_rotated(&new_ip, &format!("{reason} (via proxy)"))
                        .await;
                    return true;
                }
            }
            log::warn!("Proxy rotation failed to provide a different IP.");
        } else {
            log::warn!("No proxies available for rotation.");
        }

        log::error!("All IP rotation methods failed (WARP, proxy).");
        log::error!(
            "No rotation path is available on this machine: install Cloudflare WARP (warp-cli), add proxies to proxies.txt, or set CUSTOM_OUTBOUND_PROXY. Current IP stays unchanged until then."
        );
        false
    }

    /// Called once per 429'd request, with a cooldown so a burst of 429s does
    /// not stampede the rotator. Returns true only on confirmed rotation.
    pub async fn trigger_rotation_on_429(&self, ignore_cooldown: bool) -> bool {
        if !self.cfg.rotate_on_429 {
            return false;
        }
        {
            let mut last = self.last_trigger.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let current_exhausted = self
                .current_ip()
                .map(|ip| self.is_ip_exhausted(&ip))
                .unwrap_or(false);
            if let Some(t) = *last
                && !ignore_cooldown
                && !current_exhausted
                && self.cfg.rotate_on_429_cooldown > 0
                && now.duration_since(t).as_secs() < self.cfg.rotate_on_429_cooldown
            {
                log::info!(
                    "Skipping IP rotation trigger (cooldown {}s).",
                    self.cfg.rotate_on_429_cooldown
                );
                return false;
            }
            *last = Some(now);
        }
        // Wait for other in-flight streams to finish so rotating never cuts
        // an active session; new requests wait on the rotation lock instead.
        let wait_secs = self.cfg.rotate_wait_for_flows_secs;
        let deadline = Instant::now() + Duration::from_secs(wait_secs);
        while self.has_active_flow_leases() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let rotated = self.rotate("Upstream 429 quota").await;
        if rotated {
            true
        } else {
            *self.last_trigger.lock().unwrap_or_else(|e| e.into_inner()) = None;
            false
        }
    }
}

fn is_executable(path: impl AsRef<std::path::Path>) -> bool {
    match std::fs::metadata(path.as_ref()) {
        Ok(meta) => meta.is_file(),
        Err(_) => false,
    }
}

/// Runs warp-cli and returns Some((success, stdout, stderr)); None on spawn
/// failure or timeout.
pub async fn run_warp(
    bin: &str,
    args: &[&str],
    timeout_secs: u64,
) -> Option<(bool, String, String)> {
    let mut cmd = Command::new(bin);
    cmd.args(args).kill_on_drop(true);
    let child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output()).await {
        Ok(Ok(output)) => Some((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Public IP / geo lookups
// ---------------------------------------------------------------------------

pub async fn public_ip(client: &reqwest::Client) -> Option<String> {
    if let Ok(resp) = client
        .get("https://api.ipify.org?format=json")
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(v) = resp.json::<Value>().await
        && let Some(ip) = v.get("ip").and_then(Value::as_str)
    {
        return Some(ip.to_string());
    }
    if let Ok(resp) = client
        .get("https://ifconfig.me/ip")
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
    {
        let ip = text.trim();
        if !ip.is_empty() {
            return Some(ip.to_string());
        }
    }
    for url in ["https://api4.my-ip.io/v2/ip.json", "https://httpbin.org/ip"] {
        if let Ok(resp) = client
            .get(url)
            .header("User-Agent", "Mozilla/5.0")
            .send()
            .await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<Value>().await
        {
            if let Some(ip) = v.get("ip").and_then(Value::as_str) {
                return Some(ip.to_string());
            }
            if let Some(origin) = v.get("origin").and_then(Value::as_str) {
                return Some(
                    origin
                        .split(',')
                        .next()
                        .unwrap_or(origin)
                        .trim()
                        .to_string(),
                );
            }
        }
    }
    None
}

pub async fn public_ip_via_proxy(
    proxy: &str,
    prefer_ipv6: bool,
    timeout: Duration,
) -> Option<String> {
    let client = probe_client(Some(proxy), timeout);
    if prefer_ipv6
        && let Ok(resp) = client
            .get("https://ipv6.icanhazip.com")
            .header("User-Agent", "Mozilla/5.0")
            .send()
            .await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
    {
        let ip = text.trim();
        if ip.contains(':') {
            return Some(ip.to_string());
        }
    }
    if let Ok(resp) = client
        .get("https://api.ipify.org?format=json")
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(v) = resp.json::<Value>().await
        && let Some(ip) = v.get("ip").and_then(Value::as_str)
    {
        return Some(ip.to_string());
    }
    if let Ok(resp) = client
        .get("https://ifconfig.me/ip")
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
    {
        let ip = text.trim();
        if !ip.is_empty() {
            return Some(ip.to_string());
        }
    }
    None
}

pub async fn ip_location(client: &reqwest::Client, ip: &str) -> Value {
    if ip.is_empty() {
        return json!({"country": "Unknown", "countryCode": "UN", "flag": "🌐"});
    }
    let url = format!("http://ip-api.com/json/{ip}");
    let unknown = json!({"country": "Unknown", "countryCode": "UN", "flag": "🌐"});
    let Ok(resp) = client.get(&url).send().await else {
        return unknown;
    };
    if !resp.status().is_success() {
        return unknown;
    }
    let Ok(data) = resp.json::<Value>().await else {
        return unknown;
    };
    let country_code = data
        .get("countryCode")
        .and_then(Value::as_str)
        .unwrap_or("UN");
    let flag: String = if country_code.len() == 2 {
        country_code
            .chars()
            .map(|c| char::from_u32(127397 + c as u32).unwrap_or(c))
            .collect()
    } else {
        "🌐".to_string()
    };
    json!({
        "country": data.get("country").and_then(Value::as_str).unwrap_or("Unknown"),
        "countryCode": country_code,
        "city": data.get("city").and_then(Value::as_str).unwrap_or(""),
        "flag": flag
    })
}

// ---------------------------------------------------------------------------
// Background loops
// ---------------------------------------------------------------------------

pub async fn periodic_rotation_loop(rotator: Arc<Rotator>) {
    let interval = rotator.cfg.warp_rotation_interval;
    if interval == 0 {
        return;
    }
    log::info!("Periodic IP rotator started. (Interval: {interval}s)");
    loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        if rotator.has_active_flow_leases() {
            log::info!(
                "Scheduled IP rotation deferred — an active streaming flow lease is in progress."
            );
            continue;
        }
        rotator.rotate("Scheduled Interval").await;
    }
}

pub async fn health_check_loop(rotator: Arc<Rotator>) {
    let interval = rotator.cfg.warp_check_interval.max(1);
    let endpoint = rotator.cfg.warp_check_endpoint.clone();
    let initial_delay = rotator.cfg.warp_retry_delay.max(1);
    let max_retries = rotator.cfg.warp_max_retries;
    let warp_timeout = Duration::from_secs(rotator.cfg.warp_probe_timeout.max(1));
    let warp_probe = probe_client(Some(&rotator.cfg.warp_proxy_url), warp_timeout);
    log::info!(
        "Health check monitor started. Endpoint: {endpoint} (Interval: {interval}s, WARP proxy: {})",
        rotator.cfg.warp_proxy_url
    );
    let mut retry_count: u32 = 0;
    loop {
        let warp_tcp_reachable = rotator.proxy_pool.warp_proxy_tcp_reachable().await;
        let (client, timeout) = if warp_tcp_reachable {
            (&warp_probe, warp_timeout)
        } else {
            (&rotator.probe, Duration::from_secs(10))
        };
        let probe_result = client
            .head(&endpoint)
            .header("User-Agent", "WARP-Guard/1.0")
            .timeout(timeout)
            .send()
            .await;
        if warp_tcp_reachable {
            match &probe_result {
                Ok(_) => rotator.proxy_pool.mark_warp_healthy(),
                Err(_) => {
                    rotator.proxy_pool.mark_warp_failed();
                    log::warn!(
                        "Health probe through WARP SOCKS failed; marking WARP unhealthy for {}s.",
                        rotator.cfg.warp_failure_cooldown.max(1)
                    );
                }
            }
        } else if !rotator.proxy_pool.warp_in_cooldown() {
            rotator.proxy_pool.mark_warp_failed();
        }
        match probe_result {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 429 {
                    retry_count += 1;
                    if retry_count <= max_retries {
                        let delay = initial_delay * (1u64 << (retry_count - 1).min(10));
                        log::warn!(
                            "HTTP 429 Rate Limit detected! Retry attempt {retry_count}/{max_retries} — Backoff delay: {delay}s"
                        );
                        tokio::time::sleep(Duration::from_secs(delay)).await;
                        rotator
                            .rotate(&format!("HTTP 429 - Attempt {retry_count}"))
                            .await;
                    } else {
                        log::error!(
                            "Maximum retry attempts ({max_retries}) reached. Pausing health check for 30s."
                        );
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        retry_count = 0;
                    }
                } else {
                    if status >= 400 {
                        log::warn!(
                            "Health check endpoint returned HTTP {status}; not rotating on non-429."
                        );
                    } else {
                        retry_count = 0;
                    }
                }
            }
            Err(err) => log::debug!("Health check error: {err}"),
        }
        tokio::time::sleep(Duration::from_secs(interval)).await;
    }
}

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use crate::config::Config;

pub struct ProxyPool {
    files: Vec<PathBuf>,
    env_list: String,
    custom_proxy: String,
    warp_proxy_url: String,
    warp_failure_cooldown: Duration,
    warp_unhealthy_until: Mutex<Option<Instant>>,
    pool: RwLock<Vec<String>>,
    index: AtomicUsize,
    loaded: Mutex<bool>,
    mtimes: Mutex<HashMap<PathBuf, SystemTime>>,
}

fn normalize_proxy(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if line.contains("://") {
        Some(line.to_string())
    } else {
        Some(format!("http://{line}"))
    }
}

impl ProxyPool {
    pub fn new(cfg: &Config) -> Self {
        let mut files = vec![cfg.proxy_list_file.clone()];
        if let Ok(cwd) = std::env::current_dir() {
            let root_file = cwd.join("proxies.txt");
            if root_file != cfg.proxy_list_file && root_file.exists() {
                files.push(root_file);
            }
        }
        Self {
            files,
            env_list: cfg.proxy_list_env.clone(),
            custom_proxy: cfg.custom_outbound_proxy.clone(),
            warp_proxy_url: cfg.warp_proxy_url.clone(),
            warp_failure_cooldown: Duration::from_secs(cfg.warp_failure_cooldown.max(1)),
            warp_unhealthy_until: Mutex::new(None),
            pool: RwLock::new(Vec::new()),
            index: AtomicUsize::new(0),
            loaded: Mutex::new(false),
            mtimes: Mutex::new(HashMap::new()),
        }
    }

    pub fn load(&self, force: bool) {
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        let mut mtimes = self.mtimes.lock().unwrap_or_else(|e| e.into_inner());

        let mut changed = force || !*loaded;
        let mut current: HashMap<PathBuf, SystemTime> = HashMap::new();
        for file in &self.files {
            if let Ok(meta) = std::fs::metadata(file)
                && let Ok(mtime) = meta.modified()
            {
                current.insert(file.clone(), mtime);
                if mtimes.get(file) != Some(&mtime) {
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }

        let mut proxies: Vec<String> = Vec::new();
        for file in &self.files {
            if let Ok(content) = std::fs::read_to_string(file) {
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    if let Some(p) = normalize_proxy(line) {
                        proxies.push(p);
                    }
                }
            } else if file.exists() {
                log::error!("Error reading proxy file {}", file.display());
            }
        }
        for part in self.env_list.split(',') {
            if let Some(p) = normalize_proxy(part) {
                proxies.push(p);
            }
        }

        // De-duplicate while preserving order.
        let mut deduped: Vec<String> = Vec::new();
        for p in proxies {
            if !deduped.contains(&p) {
                deduped.push(p);
            }
        }

        *mtimes = current;
        *loaded = true;
        let count = deduped.len();
        if let Ok(mut pool) = self.pool.write() {
            let changed_pool = *pool != deduped;
            *pool = deduped;
            if changed_pool {
                self.index.store(0, Ordering::SeqCst);
            }
        }
        if count > 0 {
            log::info!("Loaded {count} proxies into outbound/rotation pool.");
        }
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.load(false);
        self.pool.read().map(|p| p.clone()).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.snapshot().len()
    }

    fn next_from_pool(&self) -> Option<String> {
        self.load(false);
        let pool = self.pool.read().ok()?;
        if pool.is_empty() {
            return None;
        }
        let idx = self.index.fetch_add(1, Ordering::SeqCst);
        Some(pool[idx % pool.len()].clone())
    }

    /// Outbound proxy selection for an upstream request:
    /// pool (round-robin) -> CUSTOM_OUTBOUND_PROXY -> WARP local SOCKS5 (if
    /// reachable) -> direct (None).
    pub async fn next_outbound(&self, require_proxy: bool) -> Option<String> {
        if let Some(proxy) = self.next_from_pool() {
            return Some(proxy);
        }
        if !self.custom_proxy.is_empty() {
            return Some(self.custom_proxy.clone());
        }
        if self.warp_proxy_available().await {
            return Some(self.warp_proxy_url.clone());
        }
        if !require_proxy {
            log::debug!(
                "No outbound proxy configured; upstream request egresses from the direct host IP."
            );
        }
        None
    }

    /// True while WARP is inside the failure cooldown after its SOCKS egress
    /// proved unusable; requests go straight to the direct host IP meanwhile.
    pub fn warp_in_cooldown(&self) -> bool {
        let mut guard = self
            .warp_unhealthy_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(until) = *guard {
            if Instant::now() < until {
                return true;
            }
            *guard = None;
        }
        false
    }

    pub fn mark_warp_failed(&self) {
        let mut guard = self
            .warp_unhealthy_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(Instant::now() + self.warp_failure_cooldown);
    }

    pub fn mark_warp_healthy(&self) {
        let mut guard = self
            .warp_unhealthy_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    pub async fn warp_proxy_tcp_reachable(&self) -> bool {
        let Some((host, port)) = split_host_port(&self.warp_proxy_url) else {
            return false;
        };
        let addr = format!("{host}:{port}");
        matches!(
            tokio::time::timeout(
                Duration::from_millis(300),
                tokio::net::TcpStream::connect(&addr)
            )
            .await,
            Ok(Ok(_))
        )
    }

    pub async fn warp_proxy_available(&self) -> bool {
        !self.warp_in_cooldown() && self.warp_proxy_tcp_reachable().await
    }
}

pub fn split_host_port(url: &str) -> Option<(String, u16)> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split('/').next().unwrap_or(rest);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = authority.rsplit_once(':')?;
    let port = port.parse::<u16>().ok()?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_lines_are_normalized() {
        assert_eq!(
            normalize_proxy("  1.2.3.4:8080  "),
            Some("http://1.2.3.4:8080".to_string())
        );
        assert_eq!(
            normalize_proxy("socks5h://127.0.0.1:40000"),
            Some("socks5h://127.0.0.1:40000".to_string())
        );
        assert_eq!(normalize_proxy("   "), None);
        assert_eq!(normalize_proxy(""), None);
    }

    #[test]
    fn split_host_port_handles_schemes_and_credentials() {
        assert_eq!(
            split_host_port("socks5h://127.0.0.1:40000"),
            Some(("127.0.0.1".to_string(), 40000))
        );
        assert_eq!(
            split_host_port("http://user:pass@proxy.local:8080/path"),
            Some(("proxy.local".to_string(), 8080))
        );
        assert_eq!(
            split_host_port("127.0.0.1:1080"),
            Some(("127.0.0.1".to_string(), 1080))
        );
        assert_eq!(split_host_port("no-port-here"), None);
        assert_eq!(split_host_port(":80"), None);
        assert_eq!(split_host_port("host:notaport"), None);
    }
}

use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::Value;

use crate::config::Config;
use crate::db::Db;
use crate::http::probe_client;
use crate::metrics::{Metrics, UsageStats};
use crate::proxy_pool::ProxyPool;
use crate::rotator::Rotator;

pub struct AppState {
    pub cfg: Config,
    pub metrics: Metrics,
    pub usage: Arc<UsageStats>,
    pub db: Arc<Db>,
    pub proxy_pool: Arc<ProxyPool>,
    pub rotator: Arc<Rotator>,
    pub models: RwLock<Vec<Value>>,
    pub probe: reqwest::Client,
    pub short_probe: reqwest::Client,
}

impl AppState {
    pub fn new(cfg: Config) -> Self {
        let db = Arc::new(Db::new(cfg.metrics_db_path.clone()));
        let proxy_pool = Arc::new(ProxyPool::new(&cfg));
        let usage = Arc::new(UsageStats::new(0));
        let probe = probe_client(None, Duration::from_secs(8));
        let short_probe = probe_client(None, Duration::from_secs(2));
        let rotator = Arc::new(Rotator::new(
            cfg.clone(),
            db.clone(),
            proxy_pool.clone(),
            usage.clone(),
        ));
        Self {
            cfg,
            metrics: Metrics::new(),
            usage,
            db,
            proxy_pool,
            rotator,
            models: RwLock::new(Vec::new()),
            probe,
            short_probe,
        }
    }

    pub fn discovered_models(&self) -> Vec<Value> {
        self.models.read().map(|m| m.clone()).unwrap_or_default()
    }

    pub fn discovered_model_ids(&self) -> Vec<String> {
        self.discovered_models()
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str).map(|s| s.to_string()))
            .collect()
    }

    pub fn get_default_model(&self) -> String {
        if !self.cfg.default_model_override.is_empty() {
            return self.cfg.default_model_override.clone();
        }
        if let Ok(models) = self.models.read()
            && let Some(id) = models
                .first()
                .and_then(|m| m.get("id"))
                .and_then(Value::as_str)
        {
            return id.to_string();
        }
        self.cfg.default_model.clone()
    }

    pub async fn next_outbound_proxy(&self) -> Option<String> {
        // While WARP is being rotated, don't fall back to the direct host IP
        // (its quota may be exhausted): wait for the fresh WARP egress.
        if self.rotator.is_rotating()
            && self.proxy_pool.len() == 0
            && self.cfg.custom_outbound_proxy.is_empty()
        {
            self.rotator
                .wait_rotation_idle(self.cfg.rotate_wait_for_flows_secs.max(45))
                .await;
        }
        self.proxy_pool
            .next_outbound(self.cfg.require_outbound_proxy)
            .await
    }

    /// Token threshold at which we rotate preemptively: fixed
    /// AUTO_ROTATE_TOKENS if set, otherwise a fraction of the learned
    /// per-IP free budget (0 = not known yet).
    pub fn auto_rotate_threshold(&self) -> u64 {
        if self.cfg.auto_rotate_tokens > 0 {
            return self.cfg.auto_rotate_tokens;
        }
        let estimated = self.usage.estimated_budget_tokens.load(Ordering::Relaxed);
        if estimated == 0 {
            0
        } else {
            ((estimated as f64) * self.cfg.auto_rotate_preempt_ratio).max(1.0) as u64
        }
    }

    /// Records tokens consumed on the current egress IP and schedules a
    /// preemptive rotation once the budget threshold is reached.
    pub fn record_usage_tokens(self: &Arc<Self>, tokens: u64) {
        if tokens == 0 {
            return;
        }
        let now = self
            .usage
            .tokens_since_rotation
            .fetch_add(tokens, Ordering::Relaxed)
            + tokens;
        let threshold = self.auto_rotate_threshold();
        if threshold == 0 || now < threshold {
            return;
        }
        if self.usage.rotation_scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let state = self.clone();
        log::info!(
            "Token budget threshold reached ({now}/{threshold} tokens on IP {}); rotating IP preemptively.",
            state
                .rotator
                .current_ip()
                .unwrap_or_else(|| "unknown".to_string())
        );
        tokio::spawn(async move {
            // Let in-flight streams finish so rotation does not cut them off.
            let mut waited = 0u64;
            while state.rotator.has_active_flow_leases()
                && waited < state.cfg.rotate_wait_for_flows_secs
            {
                tokio::time::sleep(Duration::from_secs(1)).await;
                waited += 1;
            }
            if state.rotator.has_active_flow_leases() {
                log::info!(
                    "Active streams still running after {waited}s; deferring preemptive rotation."
                );
                state
                    .usage
                    .rotation_scheduled
                    .store(false, Ordering::SeqCst);
                return;
            }
            let ok = state.rotator.rotate("Token budget threshold reached").await;
            if !ok {
                state
                    .usage
                    .rotation_scheduled
                    .store(false, Ordering::SeqCst);
            }
        });
    }

    /// Called when upstream answers 429 FreeUsageLimitError for a quota-shaped
    /// limit. Learns the per-IP free token budget from the tokens consumed on
    /// the exhausted IP.
    pub fn note_quota_hit(self: &Arc<Self>, retry_after_secs: Option<u64>) {
        self.usage.quota_hits.fetch_add(1, Ordering::Relaxed);
        if let Some(ip) = self.rotator.current_ip() {
            let ttl = retry_after_secs
                .unwrap_or(self.cfg.exhausted_ip_ttl_secs)
                .max(self.cfg.exhausted_ip_ttl_secs);
            self.rotator.mark_ip_exhausted(&ip, ttl);
        }
        let observed = self.usage.tokens_since_rotation.load(Ordering::Relaxed);
        self.usage
            .last_quota_hit_tokens
            .store(observed, Ordering::Relaxed);
        if observed < self.cfg.auto_rotate_min_tokens {
            log::info!(
                "Free quota hit on IP {} after only {observed} tracked tokens; not updating budget estimate.",
                self.rotator
                    .current_ip()
                    .unwrap_or_else(|| "unknown".to_string())
            );
            return;
        }
        let current = self.usage.estimated_budget_tokens.load(Ordering::Relaxed);
        if observed > current {
            self.usage
                .estimated_budget_tokens
                .store(observed, Ordering::Relaxed);
            let ip = self
                .rotator
                .current_ip()
                .unwrap_or_else(|| "unknown".to_string());
            self.db.record_quota_observation(&ip, observed);
            log::info!(
                "Learned free-tier token budget ≈ {observed} tokens/IP from quota hit on {ip}; next rotation threshold ≈ {} tokens.",
                self.auto_rotate_threshold()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn test_state(configure: impl FnOnce(&mut Config)) -> Arc<AppState> {
        let mut cfg = Config::from_env();
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        cfg.metrics_db_path = std::env::temp_dir().join(format!(
            "opencode-ip-rotator-state-{}-{}.db",
            std::process::id(),
            n
        ));
        cfg.proxy_list_file = cfg.metrics_db_path.with_extension("proxies.txt");
        cfg.default_model = "fallback-model".to_string();
        cfg.default_model_override = String::new();
        cfg.auto_rotate_tokens = 0;
        cfg.auto_rotate_preempt_ratio = 0.85;
        configure(&mut cfg);
        Arc::new(AppState::new(cfg))
    }

    #[tokio::test]
    async fn auto_rotate_threshold_uses_learned_budget_and_ratio() {
        let state = test_state(|_| {});
        assert_eq!(state.auto_rotate_threshold(), 0);
        state
            .usage
            .estimated_budget_tokens
            .store(10_000, Ordering::Relaxed);
        assert_eq!(state.auto_rotate_threshold(), 8_500);
        state
            .usage
            .estimated_budget_tokens
            .store(1, Ordering::Relaxed);
        assert_eq!(state.auto_rotate_threshold(), 1);
    }

    #[tokio::test]
    async fn fixed_token_threshold_overrides_learned_budget() {
        let state = test_state(|cfg| cfg.auto_rotate_tokens = 5_000);
        state
            .usage
            .estimated_budget_tokens
            .store(10_000, Ordering::Relaxed);
        assert_eq!(state.auto_rotate_threshold(), 5_000);
    }

    #[tokio::test]
    async fn default_model_prefers_override_then_discovery_then_config() {
        let state = test_state(|_| {});
        assert_eq!(state.get_default_model(), "fallback-model");
        state
            .models
            .write()
            .expect("models lock")
            .push(json!({"id": "big-pickle"}));
        assert_eq!(state.get_default_model(), "big-pickle");
        assert_eq!(state.discovered_model_ids(), vec!["big-pickle".to_string()]);

        let overridden = test_state(|cfg| cfg.default_model_override = "forced-model".to_string());
        assert_eq!(overridden.get_default_model(), "forced-model");
    }
}

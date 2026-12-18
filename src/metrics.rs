use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

pub struct Metrics {
    pub start: Instant,
    pub total_requests: AtomicU64,
    pub successful_requests: AtomicU64,
    pub rate_limited_requests: AtomicU64,
    pub failed_requests: AtomicU64,
    pub discovered_models_count: AtomicU64,
    pub active_flows: AtomicU64,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            total_requests: AtomicU64::new(0),
            successful_requests: AtomicU64::new(0),
            rate_limited_requests: AtomicU64::new(0),
            failed_requests: AtomicU64::new(0),
            discovered_models_count: AtomicU64::new(0),
            active_flows: AtomicU64::new(0),
        }
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.start.elapsed().as_secs()
    }

    pub fn prometheus(&self, usage: &UsageStats) -> String {
        let mut out = String::new();
        let counters: [(&str, &str, u64); 5] = [
            (
                "proxy_requests_total",
                "Total proxied requests",
                self.total_requests.load(Ordering::Relaxed),
            ),
            (
                "proxy_requests_success",
                "Successful proxied requests",
                self.successful_requests.load(Ordering::Relaxed),
            ),
            (
                "proxy_requests_rate_limited",
                "Rate-limited requests",
                self.rate_limited_requests.load(Ordering::Relaxed),
            ),
            (
                "proxy_requests_failed",
                "Failed proxied requests",
                self.failed_requests.load(Ordering::Relaxed),
            ),
            (
                "proxy_quota_hits",
                "Observed upstream free-quota 429s",
                usage.quota_hits.load(Ordering::Relaxed),
            ),
        ];
        for (name, help, value) in counters {
            out.push_str(&format!(
                "# HELP {name} {help}\n# TYPE {name} counter\n{name} {value}\n"
            ));
        }
        let gauges: [(&str, &str, u64); 4] = [
            (
                "proxy_active_flows",
                "Active in-flight streaming requests",
                self.active_flows.load(Ordering::Relaxed),
            ),
            (
                "proxy_discovered_models",
                "Free OpenCode models discovered",
                self.discovered_models_count.load(Ordering::Relaxed),
            ),
            (
                "proxy_tokens_since_rotation",
                "Tokens consumed on the current egress IP since the last rotation",
                usage.tokens_since_rotation.load(Ordering::Relaxed),
            ),
            (
                "proxy_estimated_token_budget",
                "Learned free-tier token budget per IP (0 = not yet learned)",
                usage.estimated_budget_tokens.load(Ordering::Relaxed),
            ),
        ];
        for (name, help, value) in gauges {
            out.push_str(&format!(
                "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}\n"
            ));
        }
        out
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

pub struct UsageStats {
    pub tokens_since_rotation: AtomicU64,
    pub requests_since_rotation: AtomicU64,
    pub estimated_budget_tokens: AtomicU64,
    pub quota_hits: AtomicU64,
    pub last_quota_hit_tokens: AtomicU64,
    pub rotation_scheduled: AtomicBool,
}

impl UsageStats {
    pub fn new(initial_budget: u64) -> Self {
        Self {
            tokens_since_rotation: AtomicU64::new(0),
            requests_since_rotation: AtomicU64::new(0),
            estimated_budget_tokens: AtomicU64::new(initial_budget),
            quota_hits: AtomicU64::new(0),
            last_quota_hit_tokens: AtomicU64::new(0),
            rotation_scheduled: AtomicBool::new(false),
        }
    }

    pub fn reset_epoch(&self) {
        self.tokens_since_rotation.store(0, Ordering::SeqCst);
        self.requests_since_rotation.store(0, Ordering::SeqCst);
        self.rotation_scheduled.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prometheus_output_exposes_counters_and_gauges() {
        let metrics = Metrics::new();
        metrics.total_requests.store(3, Ordering::Relaxed);
        metrics.successful_requests.store(2, Ordering::Relaxed);
        let usage = UsageStats::new(12_000);
        usage.tokens_since_rotation.store(500, Ordering::Relaxed);
        usage.quota_hits.store(1, Ordering::Relaxed);

        let text = metrics.prometheus(&usage);
        assert!(text.contains("proxy_requests_total 3"));
        assert!(text.contains("proxy_requests_success 2"));
        assert!(text.contains("proxy_quota_hits 1"));
        assert!(text.contains("proxy_tokens_since_rotation 500"));
        assert!(text.contains("proxy_estimated_token_budget 12000"));
    }

    #[test]
    fn reset_epoch_clears_usage_counters_and_schedule_flag() {
        let usage = UsageStats::new(9_000);
        usage.tokens_since_rotation.store(100, Ordering::Relaxed);
        usage.requests_since_rotation.store(4, Ordering::Relaxed);
        usage.rotation_scheduled.store(true, Ordering::Relaxed);
        usage.reset_epoch();
        assert_eq!(usage.tokens_since_rotation.load(Ordering::Relaxed), 0);
        assert_eq!(usage.requests_since_rotation.load(Ordering::Relaxed), 0);
        assert!(!usage.rotation_scheduled.load(Ordering::Relaxed));
        assert_eq!(usage.estimated_budget_tokens.load(Ordering::Relaxed), 9_000);
    }
}

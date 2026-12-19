use std::env;
use std::path::{Path, PathBuf};

fn env_str(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_bool(name: &str, default: bool) -> bool {
    match env::var(name) {
        Ok(v) => {
            let v = v.trim().to_ascii_lowercase();
            !matches!(v.as_str(), "0" | "false" | "no" | "off" | "")
        }
        Err(_) => default,
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub bind_addr: String,
    pub port: u16,
    pub rotator_bind: String,
    pub rotator_port: u16,

    pub zen_target_base: String,
    pub anthropic_url: String,
    pub models_url: String,

    pub default_model: String,
    pub default_model_override: String,
    pub model_discovery_interval: u64,
    pub stream_timeout: u64,
    pub upstream_connect_timeout: u64,

    pub warp_rotator_url: String,
    pub metrics_db_path: PathBuf,
    pub proxy_list_file: PathBuf,
    pub proxy_list_env: String,
    pub custom_outbound_proxy: String,
    pub require_outbound_proxy: bool,
    pub rotate_on_429: bool,
    pub rotate_on_429_cooldown: u64,
    pub auto_rotate_tokens: u64,
    pub auto_rotate_preempt_ratio: f64,
    pub auto_rotate_min_tokens: u64,
    pub rotate_wait_for_flows_secs: u64,
    pub rotate_max_attempts: u32,
    pub exhausted_ip_ttl_secs: u64,
    pub rotator_token: String,

    pub warp_check_endpoint: String,
    pub warp_check_interval: u64,
    pub warp_rotation_interval: u64,
    pub warp_retry_delay: u64,
    pub warp_max_retries: u32,
    pub auto_recycle_threshold: u64,
    pub warp_proxy_url: String,
    pub warp_force_ipv6: bool,
    pub warp_failure_cooldown: u64,
    pub warp_probe_timeout: u64,
    pub warp_cli: Option<String>,
    pub warp_autoconnect: bool,

    #[allow(dead_code)]
    pub opencode_channel: String,
    pub opencode_version: String,
    pub opencode_client_name: String,
    pub user_agent: String,
    pub workspace: String,
    pub workspace_root: String,
    pub in_docker: bool,
}

impl Config {
    pub fn from_env() -> Self {
        let in_docker = Path::new("/.dockerenv").exists();
        let default_data_dir = if in_docker {
            PathBuf::from("/app/data")
        } else {
            env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("data")
        };

        let current_dir = env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/workspace".to_string());
        let workspace = env::var("OPENCODE_FREE_WORKSPACE")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| current_dir.clone());
        let workspace_root = env::var("OPENCODE_FREE_WORKSPACE_ROOT")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| workspace.clone());

        let opencode_version = env_str("OPENCODE_CLIENT_VERSION", "1.18.25");
        let user_agent = env_str(
            "OPENCODE_USER_AGENT",
            &format!(
                "opencode/{} ai-sdk/provider-utils/4.0.23 runtime/bun/1.3.14",
                opencode_version
            ),
        );

        let warp_cli = env::var("WARP_CLI")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());

        Self {
            bind_addr: env_str("BIND_ADDR", "127.0.0.1"),
            port: env_u64("PORT", 8000) as u16,
            rotator_bind: env_str("ROTATOR_BIND", "127.0.0.1"),
            rotator_port: env_u64("ROTATOR_PORT", 8001) as u16,

            zen_target_base: env_str(
                "OPENCODE_ZEN_TARGET_BASE",
                "https://opencode.ai/inference/openai/v1",
            ),
            anthropic_url: env_str(
                "OPENCODE_ANTHROPIC_URL",
                "https://opencode.ai/inference/anthropic/v1/messages",
            ),
            models_url: env_str(
                "OPENCODE_MODELS_URL",
                "https://opencode.ai/inference/v1/models",
            ),

            default_model: env_str("DEFAULT_MODEL", "big-pickle"),
            default_model_override: env::var("OPENCODE_DEFAULT_MODEL")
                .unwrap_or_default()
                .trim()
                .to_string(),
            model_discovery_interval: env_u64("MODEL_DISCOVERY_INTERVAL", 300),
            stream_timeout: env_u64("STREAM_TIMEOUT", 600),
            upstream_connect_timeout: env_u64("UPSTREAM_CONNECT_TIMEOUT", 8).max(1),

            warp_rotator_url: env_str("WARP_ROTATOR_URL", "http://127.0.0.1:8001"),
            metrics_db_path: PathBuf::from(
                env::var("METRICS_DB_PATH")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| {
                        default_data_dir
                            .join("metrics.db")
                            .to_string_lossy()
                            .into_owned()
                    }),
            ),
            proxy_list_file: PathBuf::from(
                env::var("PROXY_LIST_FILE")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| {
                        default_data_dir
                            .join("proxies.txt")
                            .to_string_lossy()
                            .into_owned()
                    }),
            ),
            proxy_list_env: env::var("PROXY_LIST").unwrap_or_default(),
            custom_outbound_proxy: env::var("CUSTOM_OUTBOUND_PROXY")
                .unwrap_or_default()
                .trim()
                .to_string(),
            require_outbound_proxy: env_bool("REQUIRE_OUTBOUND_PROXY", false),
            rotate_on_429: env_bool("ROTATE_ON_429", true),
            rotate_on_429_cooldown: env_u64("ROTATE_ON_429_COOLDOWN", 30),
            auto_rotate_tokens: env_u64("AUTO_ROTATE_TOKENS", 0),
            auto_rotate_preempt_ratio: env::var("AUTO_ROTATE_PREEMPT_RATIO")
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| *v > 0.0 && *v <= 1.0)
                .unwrap_or(0.85),
            auto_rotate_min_tokens: env_u64("AUTO_ROTATE_MIN_TOKENS", 2000),
            rotate_wait_for_flows_secs: env_u64("ROTATE_WAIT_FOR_FLOWS", 60),
            rotate_max_attempts: env_u64("ROTATE_MAX_ATTEMPTS", 3).max(1) as u32,
            exhausted_ip_ttl_secs: env_u64("EXHAUSTED_IP_TTL", 600),
            rotator_token: env::var("ROTATOR_TOKEN")
                .unwrap_or_default()
                .trim()
                .to_string(),

            warp_check_endpoint: env_str("WARP_CHECK_ENDPOINT", "https://opencode.ai"),
            warp_check_interval: env_u64("WARP_CHECK_INTERVAL", 15),
            warp_rotation_interval: env_u64("WARP_ROTATION_INTERVAL", 300),
            warp_retry_delay: env_u64("WARP_RETRY_DELAY", 3),
            warp_max_retries: env_u64("WARP_MAX_RETRIES", 5) as u32,
            auto_recycle_threshold: env_u64("AUTO_RECYCLE_THRESHOLD", 50),
            warp_proxy_url: env_str("WARP_PROXY_URL", "socks5h://127.0.0.1:40000"),
            warp_force_ipv6: env_bool("WARP_FORCE_IPV6", false),
            warp_failure_cooldown: env_u64("WARP_FAILURE_COOLDOWN", 60),
            warp_probe_timeout: env_u64("WARP_PROBE_TIMEOUT", 5).max(1),
            warp_cli,
            warp_autoconnect: env_bool("WARP_AUTOCONNECT", true),

            opencode_channel: env_str("OPENCODE_CLIENT_CHANNEL", "latest"),
            opencode_version,
            opencode_client_name: env_str("OPENCODE_CLIENT_NAME", "cli"),
            user_agent,
            workspace,
            workspace_root,
            in_docker,
        }
    }

    pub fn chat_url(&self) -> String {
        format!(
            "{}/chat/completions",
            self.zen_target_base.trim_end_matches('/')
        )
    }

    pub fn responses_url(&self) -> String {
        format!("{}/responses", self.zen_target_base.trim_end_matches('/'))
    }

    pub fn user_agent(&self) -> String {
        self.user_agent.clone()
    }

    pub fn bumped_user_agent(&self) -> String {
        let parts: Vec<&str> = self.opencode_version.split('.').collect();
        if parts.len() >= 2
            && let (Ok(major), Ok(minor)) = (parts[0].parse::<u64>(), parts[1].parse::<u64>())
        {
            return self.user_agent.replacen(
                &format!("opencode/{}", self.opencode_version),
                &format!("opencode/{}.{}.0", major, minor + 1),
                1,
            );
        }
        self.user_agent()
    }
}

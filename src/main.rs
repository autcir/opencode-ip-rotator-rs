mod config;
mod db;
mod discovery;
mod http;
mod metrics;
mod protocol;
mod proxy_pool;
mod rotator;
mod routes;
mod state;
mod stream;
mod upstream;

use std::sync::Arc;

use tokio::net::TcpListener;

use config::Config;
use state::AppState;

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    log::info!(
        "Starting OpenCode IP Rotator (Rust) — proxy {}:{}, admin {}:{}",
        cfg.bind_addr,
        cfg.port,
        cfg.rotator_bind,
        cfg.rotator_port
    );

    let state = Arc::new(AppState::new(cfg.clone()));
    state.db.init();
    let learned_budget = state.db.max_quota_observation();
    state
        .usage
        .estimated_budget_tokens
        .store(learned_budget, std::sync::atomic::Ordering::Relaxed);
    if learned_budget > 0 {
        log::info!(
            "Loaded learned free-tier token budget: {learned_budget} tokens/IP (preemptive threshold: {} tokens)",
            state.auto_rotate_threshold()
        );
    }
    state.proxy_pool.load(true);
    state.rotator.ensure_warp_ready().await;
    let (initial_ip, initial_route) = state.rotator.egress_details().await;
    state.rotator.set_current_ip(initial_ip.clone());
    log::info!(
        "Initial verified egress IP: {} (via {})",
        initial_ip.unwrap_or_else(|| "unknown".to_string()),
        initial_route
    );

    tokio::spawn(discovery::run(state.clone()));
    tokio::spawn(rotator::periodic_rotation_loop(state.rotator.clone()));
    tokio::spawn(rotator::health_check_loop(state.rotator.clone()));

    let admin_addr = format!("{}:{}", cfg.rotator_bind, cfg.rotator_port);
    let admin_app = routes::admin_router(state.clone());
    match TcpListener::bind(&admin_addr).await {
        Ok(listener) => {
            log::info!("Rotator admin API listening on http://{admin_addr}");
            tokio::spawn(async move {
                if let Err(err) = axum::serve(listener, admin_app).await {
                    log::error!("Admin server error: {err}");
                }
            });
        }
        Err(err) => log::error!("Failed to bind admin API on {admin_addr}: {err}"),
    }

    let proxy_addr = format!("{}:{}", cfg.bind_addr, cfg.port);
    let app = routes::app_router(state.clone());
    let listener = match TcpListener::bind(&proxy_addr).await {
        Ok(listener) => listener,
        Err(err) => {
            log::error!("Failed to bind proxy server on {proxy_addr}: {err}");
            std::process::exit(1);
        }
    };
    log::info!("OpenCode IP Rotator proxy listening on http://{proxy_addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .ok();

    log::info!("Shutting down...");
    state.rotator.shutdown_cleanup().await;
}

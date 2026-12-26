pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod rate_limit;
pub mod routes;
pub mod storage;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use iroh_relay::server::{RelayConfig, Server as RelayServer, ServerConfig as RelayServerConfig};
use tokio::net::TcpListener;

use crate::auth::{AuthRuntime, now_unix};
use crate::config::ServerConfig;
use crate::db::SqliteStore;
use crate::rate_limit::IpRateLimiter;
use crate::routes::build_router;
use crate::storage::BlobStorage;

/// Shared server state passed across Axum route handlers.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<ServerConfig>,
    pub db: SqliteStore,
    pub storage: BlobStorage,
    pub auth: Arc<AuthRuntime>,
    pub general_limiter: Arc<IpRateLimiter>,
    pub auth_limiter: Arc<IpRateLimiter>,
}

impl AppState {
    pub fn from_config(config: ServerConfig) -> Result<Self, String> {
        std::fs::create_dir_all(&config.data_dir)
            .map_err(|e| format!("create data dir `{}`: {e}", config.data_dir.display()))?;
        let db = SqliteStore::open(&config.data_dir.join("server.db"))?;
        let storage = BlobStorage::new(&config.data_dir)?;
        let auth = Arc::new(AuthRuntime::new(&config.rp_id, &config.rp_origin)?);
        let general_limiter = Arc::new(IpRateLimiter::per_minute(config.rate_limit_per_minute));
        let auth_limiter = Arc::new(IpRateLimiter::per_minute(config.auth_rate_limit_per_minute));

        Ok(Self {
            config: Arc::new(config),
            db,
            storage,
            auth,
            general_limiter,
            auth_limiter,
        })
    }

    pub fn router(&self) -> Router {
        build_router(self.clone())
    }

    /// Runs one expiry sweep removing expired sessions, tokens, uploads, and blobs from DB + disk.
    pub fn run_sweep(&self, now: u64) -> Result<(usize, usize), String> {
        let (expired_uploads, expired_blobs) = self
            .db
            .sweep_expired(now)
            .map_err(|e| format!("sweep db: {e:?}"))?;
        let u_count = expired_uploads.len();
        let b_count = expired_blobs.len();
        for id in expired_uploads {
            self.storage.remove_upload(&id);
        }
        for id in expired_blobs {
            self.storage.remove_blob(&id);
        }
        Ok((u_count, b_count))
    }
}

/// Starts the background expiry sweeper loop and returns its task handle.
pub fn spawn_expiry_sweeper(state: AppState) -> tokio::task::JoinHandle<()> {
    let interval_secs = state.config.sweep_interval_secs.max(10);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        interval.tick().await;
        loop {
            interval.tick().await;
            match state.run_sweep(now_unix()) {
                Ok((0, 0)) => {}
                Ok((u, b)) => tracing::info!(uploads = u, blobs = b, "swept expired items"),
                Err(err) => tracing::warn!(error = %err, "expiry sweep failed"),
            }
        }
    })
}

/// Spawns an embedded `iroh-relay` server bound to `bind_addr` (HTTP/WebSocket relay only).
pub async fn spawn_embedded_relay(bind_addr: SocketAddr) -> Result<RelayServer, String> {
    let mut cfg = RelayServerConfig::default();
    cfg.relay = Some(RelayConfig::new(bind_addr));
    RelayServer::spawn(cfg)
        .await
        .map_err(|e| format!("spawn embedded iroh-relay: {e}"))
}

/// Runs `quicshare-server` until `Ctrl-C` (or shutdown signal).
pub async fn run_server(config: ServerConfig) -> Result<(), String> {
    let embedded_relay = if let Some(relay_bind) = config.embedded_relay_bind {
        let server = spawn_embedded_relay(relay_bind).await?;
        tracing::info!(addr = ?server.http_addr(), "started embedded iroh-relay");
        Some(server)
    } else {
        None
    };

    let state = AppState::from_config(config.clone())?;
    let sweeper = spawn_expiry_sweeper(state.clone());
    let app = state.router();

    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|e| format!("bind `{}`: {e}", config.bind_addr))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?;
    tracing::info!(addr = %local_addr, "quicshare-server listening");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .map_err(|e| format!("server error: {e}"))?;

    sweeper.abort();
    if let Some(relay) = embedded_relay
        && let Err(err) = relay.shutdown().await
    {
        tracing::warn!(error = %err, "embedded iroh-relay shutdown error");
    }
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");
}

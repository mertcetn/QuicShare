use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

const DEFAULT_BIND_ADDR: &str = "0.0.0.0:8080";
const DEFAULT_DATA_DIR: &str = "./data";
const DEFAULT_RP_ID: &str = "localhost";
const DEFAULT_RP_ORIGIN: &str = "http://localhost:8080";
const DEFAULT_MAX_STORAGE_BYTES: u64 = 10 * 1024 * 1024 * 1024; // 10 GiB
const DEFAULT_MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB
const DEFAULT_MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024; // 8 MiB
const DEFAULT_TTL_SECS: u64 = 7 * 24 * 3600; // 7 days
const DEFAULT_MAX_TTL_SECS: u64 = 30 * 24 * 3600; // 30 days
const DEFAULT_SESSION_TTL_SECS: u64 = 7 * 24 * 3600; // 7 days
const DEFAULT_RATE_LIMIT_PER_MIN: u32 = 300;
const DEFAULT_AUTH_RATE_LIMIT_PER_MIN: u32 = 20;
const DEFAULT_SWEEP_INTERVAL_SECS: u64 = 60;

/// Configuration for `quicshare-server`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub rp_id: String,
    pub rp_origin: String,
    pub relay_url: Option<String>,
    pub embedded_relay_bind: Option<SocketAddr>,
    pub max_storage_bytes: u64,
    pub max_blob_bytes: u64,
    pub max_chunk_bytes: usize,
    pub default_ttl_secs: u64,
    pub max_ttl_secs: u64,
    pub session_ttl_secs: u64,
    pub rate_limit_per_minute: u32,
    pub auth_rate_limit_per_minute: u32,
    pub sweep_interval_secs: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: DEFAULT_BIND_ADDR.parse().expect("valid default bind addr"),
            data_dir: PathBuf::from(DEFAULT_DATA_DIR),
            rp_id: DEFAULT_RP_ID.to_owned(),
            rp_origin: DEFAULT_RP_ORIGIN.to_owned(),
            relay_url: None,
            embedded_relay_bind: None,
            max_storage_bytes: DEFAULT_MAX_STORAGE_BYTES,
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
            default_ttl_secs: DEFAULT_TTL_SECS,
            max_ttl_secs: DEFAULT_MAX_TTL_SECS,
            session_ttl_secs: DEFAULT_SESSION_TTL_SECS,
            rate_limit_per_minute: DEFAULT_RATE_LIMIT_PER_MIN,
            auth_rate_limit_per_minute: DEFAULT_AUTH_RATE_LIMIT_PER_MIN,
            sweep_interval_secs: DEFAULT_SWEEP_INTERVAL_SECS,
        }
    }
}

impl ServerConfig {
    /// Loads configuration from an optional TOML file, then applies `QUICSHARE_SERVER_*` env vars.
    pub fn load(config_path: Option<&Path>) -> Result<Self, String> {
        let mut cfg = if let Some(path) = config_path {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("failed to read config `{}`: {e}", path.display()))?;
            toml::from_str::<Self>(&text)
                .map_err(|e| format!("failed to parse config `{}`: {e}", path.display()))?
        } else {
            Self::default()
        };

        cfg.apply_env()?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn apply_env(&mut self) -> Result<(), String> {
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_BIND") {
            self.bind_addr = v
                .parse()
                .map_err(|e| format!("invalid QUICSHARE_SERVER_BIND: {e}"))?;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_DATA_DIR") {
            self.data_dir = PathBuf::from(v);
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_RP_ID") {
            self.rp_id = v;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_RP_ORIGIN") {
            self.rp_origin = v;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_RELAY_URL") {
            self.relay_url = Some(v);
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_EMBEDDED_RELAY_BIND") {
            self.embedded_relay_bind = Some(
                v.parse()
                    .map_err(|e| format!("invalid QUICSHARE_SERVER_EMBEDDED_RELAY_BIND: {e}"))?,
            );
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_MAX_STORAGE_BYTES") {
            self.max_storage_bytes = parse_u64("QUICSHARE_SERVER_MAX_STORAGE_BYTES", &v)?;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_MAX_BLOB_BYTES") {
            self.max_blob_bytes = parse_u64("QUICSHARE_SERVER_MAX_BLOB_BYTES", &v)?;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_MAX_CHUNK_BYTES") {
            self.max_chunk_bytes = parse_u64("QUICSHARE_SERVER_MAX_CHUNK_BYTES", &v)? as usize;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_DEFAULT_TTL_SECS") {
            self.default_ttl_secs = parse_u64("QUICSHARE_SERVER_DEFAULT_TTL_SECS", &v)?;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_MAX_TTL_SECS") {
            self.max_ttl_secs = parse_u64("QUICSHARE_SERVER_MAX_TTL_SECS", &v)?;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_SESSION_TTL_SECS") {
            self.session_ttl_secs = parse_u64("QUICSHARE_SERVER_SESSION_TTL_SECS", &v)?;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_RATE_LIMIT_PER_MINUTE") {
            self.rate_limit_per_minute =
                parse_u64("QUICSHARE_SERVER_RATE_LIMIT_PER_MINUTE", &v)? as u32;
        }
        if let Some(v) = non_empty_env("QUICSHARE_SERVER_AUTH_RATE_LIMIT_PER_MINUTE") {
            self.auth_rate_limit_per_minute =
                parse_u64("QUICSHARE_SERVER_AUTH_RATE_LIMIT_PER_MINUTE", &v)? as u32;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.rp_id.trim().is_empty() {
            return Err("rp_id must not be empty".into());
        }
        Url::parse(&self.rp_origin).map_err(|e| format!("invalid rp_origin URL: {e}"))?;
        if let Some(ref relay) = self.relay_url {
            Url::parse(relay).map_err(|e| format!("invalid relay_url: {e}"))?;
        }
        if self.max_chunk_bytes == 0 || self.max_chunk_bytes > 64 * 1024 * 1024 {
            return Err("max_chunk_bytes must be between 1 and 64 MiB".into());
        }
        if self.max_blob_bytes == 0 || self.max_blob_bytes > self.max_storage_bytes {
            return Err("max_blob_bytes must be > 0 and <= max_storage_bytes".into());
        }
        if self.default_ttl_secs == 0 || self.default_ttl_secs > self.max_ttl_secs {
            return Err("default_ttl_secs must be > 0 and <= max_ttl_secs".into());
        }
        if self.session_ttl_secs == 0 {
            return Err("session_ttl_secs must be > 0".into());
        }
        if self.rate_limit_per_minute == 0 || self.auth_rate_limit_per_minute == 0 {
            return Err("rate limits must be > 0".into());
        }
        Ok(())
    }

    pub fn is_secure_origin(&self) -> bool {
        self.rp_origin.starts_with("https://")
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn parse_u64(name: &str, value: &str) -> Result<u64, String> {
    value
        .trim()
        .parse::<u64>()
        .map_err(|e| format!("invalid {name}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_loads_toml() {
        let cfg = ServerConfig::default();
        cfg.validate().expect("default valid");

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("server.toml");
        std::fs::write(
            &path,
            r#"
bind_addr = "127.0.0.1:9090"
rp_id = "files.example.com"
rp_origin = "https://files.example.com"
max_storage_bytes = 1048576
max_blob_bytes = 524288
max_chunk_bytes = 65536
"#,
        )
        .expect("write toml");

        let loaded = ServerConfig::load(Some(&path)).expect("load");
        assert_eq!(loaded.bind_addr, "127.0.0.1:9090".parse().expect("addr"));
        assert_eq!(loaded.rp_id, "files.example.com");
        assert!(loaded.is_secure_origin());
        assert_eq!(loaded.max_chunk_bytes, 65536);
    }
}

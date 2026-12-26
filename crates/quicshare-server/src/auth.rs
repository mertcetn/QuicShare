use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use quicshare_core::{
    DeviceId, HEADER_DEVICE_ID, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP, bytes_to_hex,
    verify_server_request,
};
use url::Url;
use uuid::Uuid;
use webauthn_rs::Webauthn;
use webauthn_rs::prelude::{PasskeyAuthentication, PasskeyRegistration, WebauthnBuilder};

use crate::db::SqliteStore;
use crate::error::ApiError;

pub const SESSION_COOKIE_NAME: &str = "quicshare_session";
pub const MIN_PASSWORD_LEN: usize = 10;
pub const MAX_PASSWORD_LEN: usize = 256;
pub const SIGNED_CLOCK_SKEW_SECS: u64 = 60;
pub const ENROLLMENT_TOKEN_TTL_SECS: u64 = 300;
const CHALLENGE_TTL: Duration = Duration::from_secs(300);
const MAX_PENDING_CHALLENGES: usize = 256;
const MAX_REPLAY_NONCES: usize = 50_000;

/// Authenticated actor for API routes that accept either the Web owner or an enrolled device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    Owner { username: String },
    Device { device_id: String },
}

impl Actor {
    pub fn kind(&self) -> &'static str {
        match self {
            Actor::Owner { .. } => "owner",
            Actor::Device { .. } => "device",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Actor::Owner { username } => username.as_str(),
            Actor::Device { device_id } => device_id.as_str(),
        }
    }
}

/// Pending Passkey registration state kept strictly server-side with a short TTL.
pub struct PendingRegEntry {
    pub state: PasskeyRegistration,
    pub label: String,
    pub prf_salt: Option<String>,
    pub created_at: Instant,
}

/// Pending Passkey authentication state kept strictly server-side with a short TTL.
pub struct PendingAuthEntry {
    pub state: PasskeyAuthentication,
    pub created_at: Instant,
}

/// In-memory TTL store for active WebAuthn challenges and Ed25519 replay nonces.
pub struct AuthRuntime {
    pub webauthn: Webauthn,
    pending_regs: Mutex<HashMap<String, PendingRegEntry>>,
    pending_auths: Mutex<HashMap<String, PendingAuthEntry>>,
    seen_nonces: Mutex<HashMap<(String, String), u64>>,
    owner_user_id: Uuid,
}

impl AuthRuntime {
    pub fn new(rp_id: &str, rp_origin: &str) -> Result<Self, String> {
        let origin = Url::parse(rp_origin).map_err(|e| format!("invalid rp_origin: {e}"))?;
        let webauthn = WebauthnBuilder::new(rp_id, &origin)
            .map_err(|e| format!("invalid webauthn config: {e}"))?
            .rp_name("QuicShare")
            .build()
            .map_err(|e| format!("build webauthn: {e}"))?;

        // Stable deterministic UUID namespace for single-owner account.
        let owner_user_id = Uuid::new_v4();

        Ok(Self {
            webauthn,
            pending_regs: Mutex::new(HashMap::new()),
            pending_auths: Mutex::new(HashMap::new()),
            seen_nonces: Mutex::new(HashMap::new()),
            owner_user_id,
        })
    }

    pub fn owner_user_id(&self) -> Uuid {
        self.owner_user_id
    }

    pub fn insert_pending_reg(&self, entry: PendingRegEntry) -> Result<String, ApiError> {
        let id = Uuid::new_v4().to_string();
        let mut map = self
            .pending_regs
            .lock()
            .map_err(|_| ApiError::internal("challenge lock poisoned"))?;
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created_at) < CHALLENGE_TTL);
        if map.len() >= MAX_PENDING_CHALLENGES {
            return Err(ApiError::too_many_requests(
                "too many pending passkey registrations",
            ));
        }
        map.insert(id.clone(), entry);
        Ok(id)
    }

    pub fn take_pending_reg(&self, id: &str) -> Result<PendingRegEntry, ApiError> {
        let mut map = self
            .pending_regs
            .lock()
            .map_err(|_| ApiError::internal("challenge lock poisoned"))?;
        let Some(entry) = map.remove(id) else {
            return Err(ApiError::bad_request(
                "unknown or expired passkey challenge",
            ));
        };
        if Instant::now().duration_since(entry.created_at) >= CHALLENGE_TTL {
            return Err(ApiError::bad_request("passkey challenge expired"));
        }
        Ok(entry)
    }

    pub fn insert_pending_auth(&self, state: PasskeyAuthentication) -> Result<String, ApiError> {
        let id = Uuid::new_v4().to_string();
        let mut map = self
            .pending_auths
            .lock()
            .map_err(|_| ApiError::internal("challenge lock poisoned"))?;
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created_at) < CHALLENGE_TTL);
        if map.len() >= MAX_PENDING_CHALLENGES {
            return Err(ApiError::too_many_requests(
                "too many pending passkey logins",
            ));
        }
        map.insert(
            id.clone(),
            PendingAuthEntry {
                state,
                created_at: now,
            },
        );
        Ok(id)
    }

    pub fn take_pending_auth(&self, id: &str) -> Result<PendingAuthEntry, ApiError> {
        let mut map = self
            .pending_auths
            .lock()
            .map_err(|_| ApiError::internal("challenge lock poisoned"))?;
        let Some(entry) = map.remove(id) else {
            return Err(ApiError::bad_request(
                "unknown or expired passkey challenge",
            ));
        };
        if Instant::now().duration_since(entry.created_at) >= CHALLENGE_TTL {
            return Err(ApiError::bad_request("passkey challenge expired"));
        }
        Ok(entry)
    }

    /// Records `(device_id, nonce)` and returns `false` on replay inside the skew window.
    pub fn check_and_record_nonce(&self, device_id: &str, nonce: &str, now: u64) -> bool {
        let Ok(mut map) = self.seen_nonces.lock() else {
            return false;
        };
        if map.len() >= MAX_REPLAY_NONCES {
            let cutoff = now.saturating_sub(SIGNED_CLOCK_SKEW_SECS * 2);
            map.retain(|_, ts| *ts >= cutoff);
            if map.len() >= MAX_REPLAY_NONCES {
                map.clear();
            }
        }
        let key = (device_id.to_owned(), nonce.to_ascii_lowercase());
        if map.contains_key(&key) {
            return false;
        }
        map.insert(key, now);
        true
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Generates a 256-bit URL-safe random token and returns `(plaintext_token, blake3_hash_hex)`.
pub fn generate_token() -> Result<(String, String), ApiError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|_| ApiError::internal("csprng failure"))?;
    let token = URL_SAFE_NO_PAD.encode(raw);
    let hash = hash_token(&token);
    Ok((token, hash))
}

pub fn hash_token(token: &str) -> String {
    bytes_to_hex(blake3::hash(token.as_bytes()).as_bytes())
}

pub async fn hash_password(password: String) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|h| h.to_string())
            .map_err(|_| ApiError::internal("password hashing failed"))
    })
    .await
    .map_err(|_| ApiError::internal("password hashing task failed"))?
}

pub async fn verify_password(password: String, stored_hash: String) -> Result<bool, ApiError> {
    tokio::task::spawn_blocking(move || {
        let Ok(parsed) = PasswordHash::new(&stored_hash) else {
            return false;
        };
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
    .await
    .map_err(|_| ApiError::internal("password verification task failed"))
}

/// Extracts the session token from either `Authorization: Bearer <token>` or the session cookie.
pub fn extract_session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(axum::http::header::AUTHORIZATION)
        && let Ok(text) = auth.to_str()
        && let Some(token) = text.strip_prefix("Bearer ")
    {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }

    if let Some(cookie_hdr) = headers.get(axum::http::header::COOKIE)
        && let Ok(text) = cookie_hdr.to_str()
    {
        for part in text.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}="))
                && !val.is_empty()
            {
                return Some(val.to_owned());
            }
        }
    }
    None
}

pub fn build_session_cookie(token: &str, max_age_secs: u64, secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_secs}{sec}"
    )
}

pub fn clear_session_cookie(secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{sec}")
}

/// Requires a valid Web owner session token.
pub fn require_owner(db: &SqliteStore, headers: &HeaderMap) -> Result<String, ApiError> {
    let token = extract_session_token(headers)
        .ok_or_else(|| ApiError::unauthorized("authentication required"))?;
    let token_hash = hash_token(&token);
    let now = now_unix();
    let valid = db
        .verify_session(&token_hash, now)
        .map_err(|e| ApiError::internal(format!("session check: {e:?}")))?;
    if !valid {
        return Err(ApiError::unauthorized("invalid or expired session"));
    }
    let owner = db
        .get_owner()
        .map_err(|e| ApiError::internal(format!("owner lookup: {e:?}")))?
        .ok_or_else(|| ApiError::unauthorized("server not initialized"))?;
    Ok(owner.username)
}

/// Requires either a valid Web owner session OR a valid Ed25519-signed device request.
pub fn require_actor(
    db: &SqliteStore,
    auth: &AuthRuntime,
    headers: &HeaderMap,
    method: &str,
    path_and_query: &str,
    body_blake3_hex: &str,
) -> Result<Actor, ApiError> {
    if headers.contains_key(HEADER_DEVICE_ID) {
        let dev_hex = header_str(headers, HEADER_DEVICE_ID)?;
        let ts_raw = header_str(headers, HEADER_TIMESTAMP)?;
        let nonce = header_str(headers, HEADER_NONCE)?;
        let sig_hex = header_str(headers, HEADER_SIGNATURE)?;

        let timestamp: u64 = ts_raw
            .parse()
            .map_err(|_| ApiError::unauthorized("invalid request timestamp"))?;
        let now = now_unix();
        if timestamp.abs_diff(now) > SIGNED_CLOCK_SKEW_SECS {
            return Err(ApiError::unauthorized("request timestamp out of range"));
        }

        let device_id: DeviceId = dev_hex
            .parse()
            .map_err(|_| ApiError::unauthorized("invalid device id"))?;
        let normalized_id = device_id.to_hex();

        let registered = db
            .get_device(&normalized_id)
            .map_err(|e| ApiError::internal(format!("device lookup: {e:?}")))?
            .is_some();
        if !registered {
            return Err(ApiError::unauthorized("device is not enrolled"));
        }

        verify_server_request(
            &device_id,
            method,
            path_and_query,
            timestamp,
            nonce,
            body_blake3_hex,
            sig_hex,
        )
        .map_err(|_| ApiError::unauthorized("invalid device signature"))?;

        if !auth.check_and_record_nonce(&normalized_id, nonce, now) {
            return Err(ApiError::unauthorized("replayed request nonce"));
        }
        let _ = db.touch_device(&normalized_id, now);
        return Ok(Actor::Device {
            device_id: normalized_id,
        });
    }

    let username = require_owner(db, headers)?;
    Ok(Actor::Owner { username })
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, ApiError> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::unauthorized(format!("missing header {name}")))
}

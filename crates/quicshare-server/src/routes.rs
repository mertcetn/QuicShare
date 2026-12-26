use std::io::SeekFrom;
use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, head, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use quicshare_core::{DeviceId, body_blake3_hex, validate_device_name, verify_enrollment_token};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use uuid::Uuid;
use webauthn_rs::prelude::{
    CreationChallengeResponse, Passkey, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};

use crate::AppState;
use crate::auth::{
    ENROLLMENT_TOKEN_TTL_SECS, MAX_PASSWORD_LEN, MIN_PASSWORD_LEN, PendingRegEntry,
    build_session_cookie, clear_session_cookie, extract_session_token, generate_token,
    hash_password, hash_token, now_unix, require_actor, require_owner, verify_password,
};
use crate::db::{BlobRecord, DbError, DeviceRecord, OwnerAccount, PasskeyRecord, UploadRecord};
use crate::error::ApiError;
use crate::storage::{ChunkWriteError, FinalizeError, parse_byte_range};

const JSON_BODY_LIMIT_BYTES: usize = 256 * 1024;
const HEADER_UPLOAD_OFFSET: &str = "upload-offset";
const HEADER_UPLOAD_LENGTH: &str = "upload-length";

pub fn build_router(state: AppState) -> Router {
    let max_chunk = state.config.max_chunk_bytes;

    let auth_routes = Router::new()
        .route("/api/v1/setup", post(setup_owner))
        .route("/api/v1/auth/login", post(login_password))
        .route(
            "/api/v1/auth/passkey/login/start",
            post(passkey_login_start),
        )
        .route(
            "/api/v1/auth/passkey/login/finish",
            post(passkey_login_finish),
        )
        .route("/api/v1/devices/register", post(register_device))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT_BYTES))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_rate_limit_mw,
        ));

    let chunk_routes = Router::new()
        .route(
            "/api/v1/blobs/uploads/{upload_id}",
            axum::routing::patch(upload_chunk),
        )
        .layer(DefaultBodyLimit::max(max_chunk));

    let api_routes = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/status", get(auth_status))
        .route("/api/v1/auth/logout", post(logout))
        .route(
            "/api/v1/auth/passkey/register/start",
            post(passkey_register_start),
        )
        .route(
            "/api/v1/auth/passkey/register/finish",
            post(passkey_register_finish),
        )
        .route("/api/v1/auth/passkeys", get(list_passkeys))
        .route("/api/v1/auth/passkeys/{cred_id}", delete(delete_passkey))
        .route("/api/v1/vault", get(get_vault))
        .route("/api/v1/vault/enable-e2e", put(enable_e2e))
        .route("/api/v1/devices/enroll-token", post(create_enroll_token))
        .route("/api/v1/devices", get(list_devices))
        .route("/api/v1/devices/{device_id}", delete(delete_device))
        .route("/api/v1/blobs/uploads", post(init_upload))
        .route("/api/v1/blobs/uploads/{upload_id}", head(head_upload))
        .route(
            "/api/v1/blobs/uploads/{upload_id}/complete",
            post(complete_upload),
        )
        .route("/api/v1/blobs", get(list_blobs))
        .route(
            "/api/v1/blobs/{blob_id}",
            get(download_blob).delete(delete_blob),
        )
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT_BYTES));

    Router::new()
        .merge(auth_routes)
        .merge(chunk_routes)
        .merge(api_routes)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            general_rate_limit_mw,
        ))
        .with_state(state)
}

async fn general_rate_limit_mw(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>()
        && !state.general_limiter.allow(addr.ip())
    {
        return Err(ApiError::too_many_requests("rate limit exceeded"));
    }
    Ok(next.run(req).await)
}

async fn auth_rate_limit_mw(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>()
        && !state.auth_limiter.allow(addr.ip())
    {
        return Err(ApiError::too_many_requests(
            "too many authentication attempts",
        ));
    }
    Ok(next.run(req).await)
}

async fn healthz(State(state): State<AppState>) -> Json<serde_json::Value> {
    let used = state.db.storage_usage_bytes().unwrap_or(0);
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "storage_used_bytes": used,
        "storage_quota_bytes": state.config.max_storage_bytes,
    }))
}

#[derive(Serialize)]
struct AuthStatusResponse {
    initialized: bool,
    e2e_enabled: bool,
    has_passkeys: bool,
    relay_url: Option<String>,
    authenticated: bool,
}

async fn auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AuthStatusResponse>, ApiError> {
    let owner = state
        .db
        .get_owner()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    let has_passkeys = state
        .db
        .list_passkeys()
        .map(|p| !p.is_empty())
        .unwrap_or(false);
    let authenticated = require_owner(&state.db, &headers).is_ok();

    Ok(Json(AuthStatusResponse {
        initialized: owner.is_some(),
        e2e_enabled: owner.as_ref().is_some_and(|o| o.e2e_enabled),
        has_passkeys,
        relay_url: state.config.relay_url.clone(),
        authenticated,
    }))
}

#[derive(Deserialize)]
struct SetupRequest {
    username: String,
    password: String,
    e2e_enabled: bool,
    wrapped_vault_key: Option<String>,
    kdf_params: Option<String>,
}

#[derive(Serialize)]
struct AuthSessionResponse {
    token: String,
    username: String,
    e2e_enabled: bool,
    wrapped_vault_key: Option<String>,
    kdf_params: Option<String>,
}

async fn setup_owner(
    State(state): State<AppState>,
    Json(req): Json<SetupRequest>,
) -> Result<Response, ApiError> {
    if state
        .db
        .get_owner()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .is_some()
    {
        return Err(ApiError::conflict("server is already initialized"));
    }

    let username = validate_device_name(&req.username)
        .map_err(|e| ApiError::bad_request(format!("invalid username: {e}")))?;
    if req.password.len() < MIN_PASSWORD_LEN || req.password.len() > MAX_PASSWORD_LEN {
        return Err(ApiError::bad_request(format!(
            "password must be between {MIN_PASSWORD_LEN} and {MAX_PASSWORD_LEN} characters"
        )));
    }
    if req.e2e_enabled
        && req
            .wrapped_vault_key
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(ApiError::bad_request(
            "wrapped_vault_key is required when e2e_enabled is true",
        ));
    }

    let password_hash = hash_password(req.password).await?;
    let now = now_unix();
    let owner = OwnerAccount {
        username: username.clone(),
        password_hash,
        e2e_enabled: req.e2e_enabled,
        wrapped_vault_key: req.wrapped_vault_key.clone(),
        kdf_params: req.kdf_params.clone(),
        created_at: now,
    };

    match state.db.create_owner(&owner) {
        Ok(()) => {}
        Err(DbError::AlreadyExists) => {
            return Err(ApiError::conflict("server is already initialized"));
        }
        Err(err) => return Err(ApiError::internal(format!("{err:?}"))),
    }

    tracing::info!(
        e2e_enabled = req.e2e_enabled,
        "server owner account initialized"
    );
    issue_session_response(&state, owner).await
}

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
}

async fn login_password(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    let owner = state
        .db
        .get_owner()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .ok_or_else(|| ApiError::unauthorized("server is not initialized"))?;

    if !owner.username.eq_ignore_ascii_case(req.username.trim()) {
        return Err(ApiError::unauthorized("invalid credentials"));
    }
    let ok = verify_password(req.password, owner.password_hash.clone()).await?;
    if !ok {
        return Err(ApiError::unauthorized("invalid credentials"));
    }
    issue_session_response(&state, owner).await
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = extract_session_token(&headers) {
        let _ = state.db.delete_session(&hash_token(&token));
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if let Ok(val) = HeaderValue::from_str(&clear_session_cookie(state.config.is_secure_origin())) {
        resp.headers_mut().insert(SET_COOKIE, val);
    }
    resp
}

#[derive(Deserialize)]
struct PasskeyRegStartRequest {
    label: String,
    prf_salt: Option<String>,
}

#[derive(Serialize)]
struct PasskeyRegStartResponse {
    challenge_id: String,
    options: CreationChallengeResponse,
}

async fn passkey_register_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PasskeyRegStartRequest>,
) -> Result<Json<PasskeyRegStartResponse>, ApiError> {
    let username = require_owner(&state.db, &headers)?;
    let label = validate_device_name(&req.label)
        .map_err(|e| ApiError::bad_request(format!("invalid passkey label: {e}")))?;

    let existing = state
        .db
        .list_passkeys()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    let exclude = existing
        .iter()
        .filter_map(|r| serde_json::from_str::<Passkey>(&r.passkey_json).ok())
        .map(|p| p.cred_id().clone())
        .collect::<Vec<_>>();
    let exclude_opt = if exclude.is_empty() {
        None
    } else {
        Some(exclude)
    };

    let (options, reg_state) = state
        .auth
        .webauthn
        .start_passkey_registration(
            state.auth.owner_user_id(),
            &username,
            &username,
            exclude_opt,
        )
        .map_err(|e| ApiError::internal(format!("start passkey reg: {e}")))?;

    let challenge_id = state.auth.insert_pending_reg(PendingRegEntry {
        state: reg_state,
        label,
        prf_salt: req.prf_salt,
        created_at: std::time::Instant::now(),
    })?;

    Ok(Json(PasskeyRegStartResponse {
        challenge_id,
        options,
    }))
}

#[derive(Deserialize)]
struct PasskeyRegFinishRequest {
    challenge_id: String,
    credential: RegisterPublicKeyCredential,
    wrapped_vault_key: Option<String>,
}

#[derive(Serialize)]
struct PasskeySummary {
    cred_id: String,
    label: String,
    has_prf_vault_key: bool,
    created_at: u64,
    last_used_at: Option<u64>,
}

async fn passkey_register_finish(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PasskeyRegFinishRequest>,
) -> Result<Json<PasskeySummary>, ApiError> {
    let _username = require_owner(&state.db, &headers)?;
    let pending = state.auth.take_pending_reg(&req.challenge_id)?;
    let passkey = state
        .auth
        .webauthn
        .finish_passkey_registration(&req.credential, &pending.state)
        .map_err(|_| ApiError::bad_request("passkey registration verification failed"))?;

    let cred_id = URL_SAFE_NO_PAD.encode(passkey.cred_id().as_slice());
    let passkey_json =
        serde_json::to_string(&passkey).map_err(|e| ApiError::internal(e.to_string()))?;
    let now = now_unix();
    let has_prf = req.wrapped_vault_key.is_some();

    let record = PasskeyRecord {
        cred_id: cred_id.clone(),
        label: pending.label.clone(),
        passkey_json,
        prf_salt: pending.prf_salt,
        wrapped_vault_key: req.wrapped_vault_key,
        created_at: now,
        last_used_at: None,
    };
    state
        .db
        .insert_passkey(&record)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;

    Ok(Json(PasskeySummary {
        cred_id,
        label: pending.label,
        has_prf_vault_key: has_prf,
        created_at: now,
        last_used_at: None,
    }))
}

#[derive(Serialize)]
struct PasskeyLoginStartResponse {
    challenge_id: String,
    options: RequestChallengeResponse,
    prf_salts: Vec<PasskeyPrfHint>,
}

#[derive(Serialize)]
struct PasskeyPrfHint {
    cred_id: String,
    prf_salt: String,
}

async fn passkey_login_start(
    State(state): State<AppState>,
) -> Result<Json<PasskeyLoginStartResponse>, ApiError> {
    let records = state
        .db
        .list_passkeys()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    if records.is_empty() {
        return Err(ApiError::not_found("no passkeys registered"));
    }

    let mut passkeys = Vec::with_capacity(records.len());
    let mut prf_salts = Vec::new();
    for rec in &records {
        if let Ok(pk) = serde_json::from_str::<Passkey>(&rec.passkey_json) {
            passkeys.push(pk);
            if let Some(ref salt) = rec.prf_salt {
                prf_salts.push(PasskeyPrfHint {
                    cred_id: rec.cred_id.clone(),
                    prf_salt: salt.clone(),
                });
            }
        }
    }
    if passkeys.is_empty() {
        return Err(ApiError::internal("stored passkeys could not be decoded"));
    }

    let (options, auth_state) = state
        .auth
        .webauthn
        .start_passkey_authentication(&passkeys)
        .map_err(|e| ApiError::internal(format!("start passkey auth: {e}")))?;
    let challenge_id = state.auth.insert_pending_auth(auth_state)?;

    Ok(Json(PasskeyLoginStartResponse {
        challenge_id,
        options,
        prf_salts,
    }))
}

#[derive(Deserialize)]
struct PasskeyLoginFinishRequest {
    challenge_id: String,
    credential: PublicKeyCredential,
}

async fn passkey_login_finish(
    State(state): State<AppState>,
    Json(req): Json<PasskeyLoginFinishRequest>,
) -> Result<Response, ApiError> {
    let pending = state.auth.take_pending_auth(&req.challenge_id)?;
    let auth_result = state
        .auth
        .webauthn
        .finish_passkey_authentication(&req.credential, &pending.state)
        .map_err(|_| ApiError::unauthorized("passkey authentication failed"))?;

    let cred_id = URL_SAFE_NO_PAD.encode(auth_result.cred_id().as_slice());
    let now = now_unix();
    let records = state
        .db
        .list_passkeys()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;

    let mut passkey_wrapped = None;
    for rec in records {
        if rec.cred_id == cred_id {
            passkey_wrapped = rec.wrapped_vault_key.clone();
            if let Ok(mut pk) = serde_json::from_str::<Passkey>(&rec.passkey_json) {
                pk.update_credential(&auth_result);
                if let Ok(updated_json) = serde_json::to_string(&pk) {
                    let _ = state
                        .db
                        .update_passkey_after_login(&cred_id, &updated_json, now);
                }
            }
            break;
        }
    }

    let mut owner = state
        .db
        .get_owner()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .ok_or_else(|| ApiError::unauthorized("server not initialized"))?;
    if passkey_wrapped.is_some() {
        owner.wrapped_vault_key = passkey_wrapped;
    }

    issue_session_response(&state, owner).await
}

async fn list_passkeys(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PasskeySummary>>, ApiError> {
    let _username = require_owner(&state.db, &headers)?;
    let records = state
        .db
        .list_passkeys()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    Ok(Json(
        records
            .into_iter()
            .map(|r| PasskeySummary {
                cred_id: r.cred_id,
                label: r.label,
                has_prf_vault_key: r.wrapped_vault_key.is_some(),
                created_at: r.created_at,
                last_used_at: r.last_used_at,
            })
            .collect(),
    ))
}

async fn delete_passkey(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(cred_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _username = require_owner(&state.db, &headers)?;
    let deleted = state
        .db
        .delete_passkey(&cred_id)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("passkey not found"))
    }
}

#[derive(Serialize)]
struct VaultResponse {
    e2e_enabled: bool,
    wrapped_vault_key: Option<String>,
    kdf_params: Option<String>,
    relay_url: Option<String>,
}

async fn get_vault(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<VaultResponse>, ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "GET",
        &pq,
        &body_blake3_hex(&[]),
    )?;
    let owner = state
        .db
        .get_owner()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .ok_or_else(|| ApiError::not_found("server not initialized"))?;
    Ok(Json(VaultResponse {
        e2e_enabled: owner.e2e_enabled,
        wrapped_vault_key: owner.wrapped_vault_key,
        kdf_params: owner.kdf_params,
        relay_url: state.config.relay_url.clone(),
    }))
}

#[derive(Deserialize)]
struct EnableE2eRequest {
    wrapped_vault_key: String,
    kdf_params: String,
}

async fn enable_e2e(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EnableE2eRequest>,
) -> Result<StatusCode, ApiError> {
    let _username = require_owner(&state.db, &headers)?;
    if req.wrapped_vault_key.trim().is_empty() || req.kdf_params.trim().is_empty() {
        return Err(ApiError::bad_request(
            "wrapped_vault_key and kdf_params are required",
        ));
    }
    state
        .db
        .enable_e2e(req.wrapped_vault_key.trim(), req.kdf_params.trim())
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct EnrollTokenResponse {
    token: String,
    expires_at: u64,
    relay_url: Option<String>,
}

async fn create_enroll_token(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<EnrollTokenResponse>, ApiError> {
    let _username = require_owner(&state.db, &headers)?;
    let (token, hash) = generate_token()?;
    let expires_at = now_unix().saturating_add(ENROLLMENT_TOKEN_TTL_SECS);
    state
        .db
        .create_enrollment_token(&hash, expires_at)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    Ok(Json(EnrollTokenResponse {
        token,
        expires_at,
        relay_url: state.config.relay_url.clone(),
    }))
}

#[derive(Deserialize)]
struct RegisterDeviceRequest {
    enrollment_token: String,
    device_id: String,
    device_name: String,
    signature: String,
}

async fn register_device(
    State(state): State<AppState>,
    Json(req): Json<RegisterDeviceRequest>,
) -> Result<(StatusCode, Json<DeviceRecord>), ApiError> {
    let device_id: DeviceId = req
        .device_id
        .trim()
        .parse()
        .map_err(|_| ApiError::bad_request("invalid device_id"))?;
    let device_name = validate_device_name(&req.device_name)
        .map_err(|e| ApiError::bad_request(format!("invalid device_name: {e}")))?;

    verify_enrollment_token(&device_id, req.enrollment_token.trim(), &req.signature)
        .map_err(|_| ApiError::unauthorized("invalid enrollment signature"))?;

    let token_hash = hash_token(req.enrollment_token.trim());
    let now = now_unix();
    let consumed = state
        .db
        .consume_enrollment_token(&token_hash, now)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    if !consumed {
        return Err(ApiError::unauthorized(
            "invalid or expired enrollment token",
        ));
    }

    let record = DeviceRecord {
        device_id: device_id.to_hex(),
        device_name,
        enrolled_at: now,
        last_seen_at: Some(now),
    };
    state
        .db
        .upsert_device(&record)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    tracing::info!(device = %device_id.short_id(), "enrolled new device");
    Ok((StatusCode::CREATED, Json(record)))
}

async fn list_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Vec<DeviceRecord>>, ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "GET",
        &pq,
        &body_blake3_hex(&[]),
    )?;
    let devices = state
        .db
        .list_devices()
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    Ok(Json(devices))
}

async fn delete_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _username = require_owner(&state.db, &headers)?;
    let deleted = state
        .db
        .delete_device(&device_id)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("device not found"))
    }
}

#[derive(Deserialize)]
struct InitUploadRequest {
    total_size: u64,
    encrypted: bool,
    encrypted_meta: Option<String>,
    plain_name: Option<String>,
    plain_mime: Option<String>,
    expected_blake3: Option<String>,
    ttl_secs: Option<u64>,
}

#[derive(Serialize)]
struct InitUploadResponse {
    upload_id: String,
    upload_offset: u64,
    max_chunk_bytes: usize,
    expires_at: u64,
}

async fn init_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<(StatusCode, Json<InitUploadResponse>), ApiError> {
    let pq = path_and_query(&uri);
    let actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "POST",
        &pq,
        &body_blake3_hex(&body),
    )?;
    let req: InitUploadRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("invalid JSON: {e}")))?;

    if req.total_size > state.config.max_blob_bytes {
        return Err(ApiError::payload_too_large("blob exceeds max_blob_bytes"));
    }
    if req.encrypted
        && req
            .encrypted_meta
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(ApiError::bad_request(
            "encrypted_meta is required when encrypted is true",
        ));
    }

    let now = now_unix();
    let ttl = req
        .ttl_secs
        .unwrap_or(state.config.default_ttl_secs)
        .clamp(60, state.config.max_ttl_secs);
    let expires_at = now.saturating_add(ttl);
    let upload_id = Uuid::new_v4().to_string();

    let record = UploadRecord {
        upload_id: upload_id.clone(),
        owner_kind: actor.kind().to_owned(),
        owner_id: actor.id().to_owned(),
        total_size: req.total_size,
        received_offset: 0,
        encrypted: req.encrypted,
        encrypted_meta: if req.encrypted {
            req.encrypted_meta
        } else {
            None
        },
        plain_name: if req.encrypted { None } else { req.plain_name },
        plain_mime: if req.encrypted { None } else { req.plain_mime },
        expected_blake3: req.expected_blake3,
        created_at: now,
        expires_at,
    };

    match state
        .db
        .create_upload(&record, state.config.max_storage_bytes)
    {
        Ok(()) => {}
        Err(DbError::QuotaExceeded) => {
            return Err(ApiError::insufficient_storage(
                "server storage quota exceeded",
            ));
        }
        Err(err) => return Err(ApiError::internal(format!("{err:?}"))),
    }

    if let Err(err) = state.storage.create_upload(&upload_id) {
        return Err(ApiError::internal(err));
    }

    Ok((
        StatusCode::CREATED,
        Json(InitUploadResponse {
            upload_id,
            upload_offset: 0,
            max_chunk_bytes: state.config.max_chunk_bytes,
            expires_at,
        }),
    ))
}

async fn head_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Path(upload_id): Path<String>,
) -> Result<Response, ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "HEAD",
        &pq,
        &body_blake3_hex(&[]),
    )?;
    let upload = state
        .db
        .get_upload(&upload_id)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .ok_or_else(|| ApiError::not_found("upload not found"))?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut().insert(
        HEADER_UPLOAD_OFFSET,
        HeaderValue::from(upload.received_offset),
    );
    resp.headers_mut()
        .insert(HEADER_UPLOAD_LENGTH, HeaderValue::from(upload.total_size));
    Ok(resp)
}

async fn upload_chunk(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Path(upload_id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "PATCH",
        &pq,
        &body_blake3_hex(&body),
    )?;
    let upload = state
        .db
        .get_upload(&upload_id)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .ok_or_else(|| ApiError::not_found("upload not found"))?;
    if upload.expires_at <= now_unix() {
        return Err(ApiError::not_found("upload expired"));
    }

    let expected_offset: u64 = headers
        .get(HEADER_UPLOAD_OFFSET)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::bad_request("missing Upload-Offset header"))?
        .trim()
        .parse()
        .map_err(|_| ApiError::bad_request("invalid Upload-Offset header"))?;

    let storage = state.storage.clone();
    let uid = upload_id.clone();
    let total_size = upload.total_size;
    let new_offset = tokio::task::spawn_blocking(move || {
        storage.append_chunk(&uid, expected_offset, total_size, &body)
    })
    .await
    .map_err(|_| ApiError::internal("chunk write task failed"))?
    .map_err(|err| match err {
        ChunkWriteError::OffsetMismatch { actual } => {
            ApiError::conflict(format!("offset mismatch; server offset is {actual}"))
        }
        ChunkWriteError::ExceedsDeclaredSize => {
            ApiError::payload_too_large("chunk exceeds declared total_size")
        }
        ChunkWriteError::Io(e) => ApiError::internal(e),
    })?;

    state
        .db
        .set_upload_offset(&upload_id, new_offset)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;

    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut()
        .insert(HEADER_UPLOAD_OFFSET, HeaderValue::from(new_offset));
    Ok(resp)
}

async fn complete_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Path(upload_id): Path<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<BlobRecord>), ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "POST",
        &pq,
        &body_blake3_hex(&body),
    )?;
    let upload = state
        .db
        .get_upload(&upload_id)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .ok_or_else(|| ApiError::not_found("upload not found"))?;
    if upload.expires_at <= now_unix() {
        state.storage.remove_upload(&upload_id);
        return Err(ApiError::not_found("upload expired"));
    }

    let blob_id = Uuid::new_v4().to_string();
    let storage = state.storage.clone();
    let uid = upload_id.clone();
    let bid = blob_id.clone();
    let expected_size = upload.total_size;
    let expected_hash = upload.expected_blake3.clone();

    let actual_hash = tokio::task::spawn_blocking(move || {
        storage.finalize_upload(&uid, &bid, expected_size, expected_hash.as_deref())
    })
    .await
    .map_err(|_| ApiError::internal("finalize task failed"))?
    .map_err(|err| match err {
        FinalizeError::SizeMismatch { expected, actual } => ApiError::bad_request(format!(
            "upload incomplete: expected {expected} bytes, got {actual}"
        )),
        FinalizeError::HashMismatch => ApiError::bad_request("BLAKE3 hash mismatch"),
        FinalizeError::Io(e) => ApiError::internal(e),
    })?;

    let blob = BlobRecord {
        blob_id,
        uploader_kind: upload.owner_kind,
        uploader_id: upload.owner_id,
        size_bytes: upload.total_size,
        blake3_hash: actual_hash,
        encrypted: upload.encrypted,
        encrypted_meta: upload.encrypted_meta,
        plain_name: upload.plain_name,
        plain_mime: upload.plain_mime,
        created_at: now_unix(),
        expires_at: upload.expires_at,
    };

    if let Err(err) = state.db.commit_upload_to_blob(&upload_id, &blob) {
        state.storage.remove_blob(&blob.blob_id);
        return Err(ApiError::internal(format!("{err:?}")));
    }

    tracing::info!(
        blob_id = %blob.blob_id,
        size = blob.size_bytes,
        encrypted = blob.encrypted,
        "committed cloud blob"
    );
    Ok((StatusCode::CREATED, Json(blob)))
}

async fn list_blobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Vec<BlobRecord>>, ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "GET",
        &pq,
        &body_blake3_hex(&[]),
    )?;
    let blobs = state
        .db
        .list_blobs(now_unix())
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    Ok(Json(blobs))
}

async fn download_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Path(blob_id): Path<String>,
) -> Result<Response, ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "GET",
        &pq,
        &body_blake3_hex(&[]),
    )?;
    let blob = state
        .db
        .get_blob(&blob_id, now_unix())
        .map_err(|e| ApiError::internal(format!("{e:?}")))?
        .ok_or_else(|| ApiError::not_found("blob not found"))?;
    let path = state
        .storage
        .blob_path(&blob_id)
        .map_err(|_| ApiError::bad_request("invalid blob id"))?;
    let mut file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::not_found("blob file missing"))?;

    let range_header = headers
        .get(axum::http::header::RANGE)
        .and_then(|v| v.to_str().ok());
    let content_type = if blob.encrypted {
        "application/octet-stream"
    } else {
        blob.plain_mime
            .as_deref()
            .unwrap_or("application/octet-stream")
    };

    match parse_byte_range(range_header, blob.size_bytes) {
        Ok(Some((start, end))) => {
            let len = end - start + 1;
            file.seek(SeekFrom::Start(start))
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
            let stream = ReaderStream::new(file.take(len));
            let mut resp = Response::new(axum::body::Body::from_stream(stream));
            *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
            resp.headers_mut()
                .insert(CONTENT_LENGTH, HeaderValue::from(len));
            if let Ok(cr) =
                HeaderValue::from_str(&format!("bytes {start}-{end}/{}", blob.size_bytes))
            {
                resp.headers_mut().insert(CONTENT_RANGE, cr);
            }
            if let Ok(ct) = HeaderValue::from_str(content_type) {
                resp.headers_mut().insert(CONTENT_TYPE, ct);
            }
            Ok(resp)
        }
        Ok(None) => {
            let stream = ReaderStream::new(file);
            let mut resp = Response::new(axum::body::Body::from_stream(stream));
            resp.headers_mut()
                .insert(CONTENT_LENGTH, HeaderValue::from(blob.size_bytes));
            if let Ok(ct) = HeaderValue::from_str(content_type) {
                resp.headers_mut().insert(CONTENT_TYPE, ct);
            }
            Ok(resp)
        }
        Err(_) => Err(ApiError::range_not_satisfiable("invalid Range header")),
    }
}

async fn delete_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Path(blob_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let pq = path_and_query(&uri);
    let _actor = require_actor(
        &state.db,
        &state.auth,
        &headers,
        "DELETE",
        &pq,
        &body_blake3_hex(&[]),
    )?;
    let deleted = state
        .db
        .delete_blob(&blob_id)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;
    if !deleted {
        return Err(ApiError::not_found("blob not found"));
    }
    state.storage.remove_blob(&blob_id);
    Ok(StatusCode::NO_CONTENT)
}

async fn issue_session_response(
    state: &AppState,
    owner: OwnerAccount,
) -> Result<Response, ApiError> {
    let (token, token_hash) = generate_token()?;
    let now = now_unix();
    let expires_at = now.saturating_add(state.config.session_ttl_secs);
    state
        .db
        .create_session(&token_hash, expires_at, now)
        .map_err(|e| ApiError::internal(format!("{e:?}")))?;

    let cookie = build_session_cookie(
        &token,
        state.config.session_ttl_secs,
        state.config.is_secure_origin(),
    );
    let body = AuthSessionResponse {
        token,
        username: owner.username,
        e2e_enabled: owner.e2e_enabled,
        wrapped_vault_key: owner.wrapped_vault_key,
        kdf_params: owner.kdf_params,
    };
    let mut resp = (StatusCode::OK, Json(body)).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(SET_COOKIE, val);
    }
    Ok(resp)
}

fn path_and_query(uri: &Uri) -> String {
    uri.path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| uri.path().to_owned())
}

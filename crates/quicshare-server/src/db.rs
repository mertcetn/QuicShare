use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Persistent SQLite metadata store for `quicshare-server`.
#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerAccount {
    pub username: String,
    pub password_hash: String,
    pub e2e_enabled: bool,
    pub wrapped_vault_key: Option<String>,
    pub kdf_params: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasskeyRecord {
    pub cred_id: String,
    pub label: String,
    pub passkey_json: String,
    pub prf_salt: Option<String>,
    pub wrapped_vault_key: Option<String>,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: String,
    pub device_name: String,
    pub enrolled_at: u64,
    pub last_seen_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadRecord {
    pub upload_id: String,
    pub owner_kind: String,
    pub owner_id: String,
    pub total_size: u64,
    pub received_offset: u64,
    pub encrypted: bool,
    pub encrypted_meta: Option<String>,
    pub plain_name: Option<String>,
    pub plain_mime: Option<String>,
    pub expected_blake3: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobRecord {
    pub blob_id: String,
    pub uploader_kind: String,
    pub uploader_id: String,
    pub size_bytes: u64,
    pub blake3_hash: String,
    pub encrypted: bool,
    pub encrypted_meta: Option<String>,
    pub plain_name: Option<String>,
    pub plain_mime: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone)]
pub enum DbError {
    AlreadyExists,
    QuotaExceeded,
    NotFound,
    Other(String),
}

impl From<rusqlite::Error> for DbError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Other(err.to_string())
    }
}

impl SqliteStore {
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("create db dir: {e}"))?;
        }
        let conn = Connection::open(db_path).map_err(|e| format!("open sqlite: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| format!("sqlite pragma: {e}"))?;
        init_schema(&conn).map_err(|e| format!("sqlite schema: {e}"))?;
        set_owner_only_file(db_path);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open sqlite mem: {e}"))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|e| format!("sqlite pragma: {e}"))?;
        init_schema(&conn).map_err(|e| format!("sqlite schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| DbError::Other("db lock poisoned".into()))?;
        f(&guard)
    }

    pub fn get_owner(&self) -> Result<Option<OwnerAccount>, DbError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT username, password_hash, e2e_enabled, wrapped_vault_key, kdf_params, created_at
                     FROM owner_account WHERE id = 1",
                    [],
                    |r| {
                        Ok(OwnerAccount {
                            username: r.get(0)?,
                            password_hash: r.get(1)?,
                            e2e_enabled: r.get::<_, i64>(2)? != 0,
                            wrapped_vault_key: r.get(3)?,
                            kdf_params: r.get(4)?,
                            created_at: r.get::<_, i64>(5)? as u64,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    pub fn create_owner(&self, owner: &OwnerAccount) -> Result<(), DbError> {
        self.with_conn(|conn| {
            let inserted = conn.execute(
                "INSERT OR IGNORE INTO owner_account
                 (id, username, password_hash, e2e_enabled, wrapped_vault_key, kdf_params, created_at)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    owner.username,
                    owner.password_hash,
                    i64::from(owner.e2e_enabled),
                    owner.wrapped_vault_key,
                    owner.kdf_params,
                    owner.created_at as i64
                ],
            )?;
            if inserted == 0 {
                return Err(DbError::AlreadyExists);
            }
            Ok(())
        })
    }

    pub fn enable_e2e(&self, wrapped_vault_key: &str, kdf_params: &str) -> Result<(), DbError> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE owner_account
                 SET e2e_enabled = 1, wrapped_vault_key = ?1, kdf_params = ?2
                 WHERE id = 1",
                params![wrapped_vault_key, kdf_params],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound);
            }
            Ok(())
        })
    }

    pub fn create_session(
        &self,
        token_hash: &str,
        expires_at: u64,
        now: u64,
    ) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO web_sessions (token_hash, created_at, expires_at) VALUES (?1, ?2, ?3)",
                params![token_hash, now as i64, expires_at as i64],
            )?;
            Ok(())
        })
    }

    pub fn verify_session(&self, token_hash: &str, now: u64) -> Result<bool, DbError> {
        self.with_conn(|conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT expires_at FROM web_sessions WHERE token_hash = ?1",
                    params![token_hash],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(found.is_some_and(|exp| exp as u64 > now))
        })
    }

    pub fn delete_session(&self, token_hash: &str) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM web_sessions WHERE token_hash = ?1",
                params![token_hash],
            )?;
            Ok(())
        })
    }

    pub fn insert_passkey(&self, record: &PasskeyRecord) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO passkeys
                 (cred_id, label, passkey_json, prf_salt, wrapped_vault_key, created_at, last_used_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record.cred_id,
                    record.label,
                    record.passkey_json,
                    record.prf_salt,
                    record.wrapped_vault_key,
                    record.created_at as i64,
                    record.last_used_at.map(|v| v as i64),
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_passkeys(&self) -> Result<Vec<PasskeyRecord>, DbError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT cred_id, label, passkey_json, prf_salt, wrapped_vault_key, created_at, last_used_at
                 FROM passkeys ORDER BY created_at ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(PasskeyRecord {
                        cred_id: r.get(0)?,
                        label: r.get(1)?,
                        passkey_json: r.get(2)?,
                        prf_salt: r.get(3)?,
                        wrapped_vault_key: r.get(4)?,
                        created_at: r.get::<_, i64>(5)? as u64,
                        last_used_at: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn update_passkey_after_login(
        &self,
        cred_id: &str,
        passkey_json: &str,
        now: u64,
    ) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE passkeys SET passkey_json = ?2, last_used_at = ?3 WHERE cred_id = ?1",
                params![cred_id, passkey_json, now as i64],
            )?;
            Ok(())
        })
    }

    pub fn delete_passkey(&self, cred_id: &str) -> Result<bool, DbError> {
        self.with_conn(|conn| {
            let n = conn.execute("DELETE FROM passkeys WHERE cred_id = ?1", params![cred_id])?;
            Ok(n > 0)
        })
    }

    pub fn create_enrollment_token(
        &self,
        token_hash: &str,
        expires_at: u64,
    ) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO enrollment_tokens (token_hash, expires_at) VALUES (?1, ?2)",
                params![token_hash, expires_at as i64],
            )?;
            Ok(())
        })
    }

    pub fn consume_enrollment_token(&self, token_hash: &str, now: u64) -> Result<bool, DbError> {
        self.with_conn(|conn| {
            let deleted = conn.execute(
                "DELETE FROM enrollment_tokens WHERE token_hash = ?1 AND expires_at > ?2",
                params![token_hash, now as i64],
            )?;
            Ok(deleted == 1)
        })
    }

    pub fn upsert_device(&self, device: &DeviceRecord) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO devices (device_id, device_name, enrolled_at, last_seen_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(device_id) DO UPDATE SET
                   device_name = excluded.device_name,
                   last_seen_at = excluded.last_seen_at",
                params![
                    device.device_id,
                    device.device_name,
                    device.enrolled_at as i64,
                    device.last_seen_at.map(|v| v as i64)
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_device(&self, device_id: &str) -> Result<Option<DeviceRecord>, DbError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT device_id, device_name, enrolled_at, last_seen_at
                     FROM devices WHERE device_id = ?1",
                    params![device_id],
                    |r| {
                        Ok(DeviceRecord {
                            device_id: r.get(0)?,
                            device_name: r.get(1)?,
                            enrolled_at: r.get::<_, i64>(2)? as u64,
                            last_seen_at: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    pub fn touch_device(&self, device_id: &str, now: u64) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE devices SET last_seen_at = ?2 WHERE device_id = ?1",
                params![device_id, now as i64],
            )?;
            Ok(())
        })
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceRecord>, DbError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT device_id, device_name, enrolled_at, last_seen_at
                 FROM devices ORDER BY enrolled_at ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(DeviceRecord {
                        device_id: r.get(0)?,
                        device_name: r.get(1)?,
                        enrolled_at: r.get::<_, i64>(2)? as u64,
                        last_seen_at: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn delete_device(&self, device_id: &str) -> Result<bool, DbError> {
        self.with_conn(|conn| {
            let n = conn.execute(
                "DELETE FROM devices WHERE device_id = ?1",
                params![device_id],
            )?;
            Ok(n > 0)
        })
    }

    /// Creates a resumable upload record atomically after verifying total storage quota.
    pub fn create_upload(
        &self,
        record: &UploadRecord,
        max_storage_bytes: u64,
    ) -> Result<(), DbError> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let used_blobs: i64 =
                tx.query_row("SELECT COALESCE(SUM(size_bytes), 0) FROM blobs", [], |r| {
                    r.get(0)
                })?;
            let used_uploads: i64 = tx.query_row(
                "SELECT COALESCE(SUM(total_size), 0) FROM uploads",
                [],
                |r| r.get(0),
            )?;
            let projected = (used_blobs as u64)
                .saturating_add(used_uploads as u64)
                .saturating_add(record.total_size);
            if projected > max_storage_bytes {
                return Err(DbError::QuotaExceeded);
            }
            tx.execute(
                "INSERT INTO uploads
                 (upload_id, owner_kind, owner_id, total_size, received_offset, encrypted,
                  encrypted_meta, plain_name, plain_mime, expected_blake3, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    record.upload_id,
                    record.owner_kind,
                    record.owner_id,
                    record.total_size as i64,
                    record.received_offset as i64,
                    i64::from(record.encrypted),
                    record.encrypted_meta,
                    record.plain_name,
                    record.plain_mime,
                    record.expected_blake3,
                    record.created_at as i64,
                    record.expires_at as i64,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn get_upload(&self, upload_id: &str) -> Result<Option<UploadRecord>, DbError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT upload_id, owner_kind, owner_id, total_size, received_offset, encrypted,
                            encrypted_meta, plain_name, plain_mime, expected_blake3, created_at, expires_at
                     FROM uploads WHERE upload_id = ?1",
                    params![upload_id],
                    |r| {
                        Ok(UploadRecord {
                            upload_id: r.get(0)?,
                            owner_kind: r.get(1)?,
                            owner_id: r.get(2)?,
                            total_size: r.get::<_, i64>(3)? as u64,
                            received_offset: r.get::<_, i64>(4)? as u64,
                            encrypted: r.get::<_, i64>(5)? != 0,
                            encrypted_meta: r.get(6)?,
                            plain_name: r.get(7)?,
                            plain_mime: r.get(8)?,
                            expected_blake3: r.get(9)?,
                            created_at: r.get::<_, i64>(10)? as u64,
                            expires_at: r.get::<_, i64>(11)? as u64,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    pub fn set_upload_offset(&self, upload_id: &str, offset: u64) -> Result<(), DbError> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE uploads SET received_offset = ?2 WHERE upload_id = ?1",
                params![upload_id, offset as i64],
            )?;
            Ok(())
        })
    }

    pub fn commit_upload_to_blob(&self, upload_id: &str, blob: &BlobRecord) -> Result<(), DbError> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "INSERT INTO blobs
                 (blob_id, uploader_kind, uploader_id, size_bytes, blake3_hash, encrypted,
                  encrypted_meta, plain_name, plain_mime, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    blob.blob_id,
                    blob.uploader_kind,
                    blob.uploader_id,
                    blob.size_bytes as i64,
                    blob.blake3_hash,
                    i64::from(blob.encrypted),
                    blob.encrypted_meta,
                    blob.plain_name,
                    blob.plain_mime,
                    blob.created_at as i64,
                    blob.expires_at as i64,
                ],
            )?;
            tx.execute(
                "DELETE FROM uploads WHERE upload_id = ?1",
                params![upload_id],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn get_blob(&self, blob_id: &str, now: u64) -> Result<Option<BlobRecord>, DbError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT blob_id, uploader_kind, uploader_id, size_bytes, blake3_hash, encrypted,
                            encrypted_meta, plain_name, plain_mime, created_at, expires_at
                     FROM blobs WHERE blob_id = ?1 AND expires_at > ?2",
                    params![blob_id, now as i64],
                    |r| {
                        Ok(BlobRecord {
                            blob_id: r.get(0)?,
                            uploader_kind: r.get(1)?,
                            uploader_id: r.get(2)?,
                            size_bytes: r.get::<_, i64>(3)? as u64,
                            blake3_hash: r.get(4)?,
                            encrypted: r.get::<_, i64>(5)? != 0,
                            encrypted_meta: r.get(6)?,
                            plain_name: r.get(7)?,
                            plain_mime: r.get(8)?,
                            created_at: r.get::<_, i64>(9)? as u64,
                            expires_at: r.get::<_, i64>(10)? as u64,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    pub fn list_blobs(&self, now: u64) -> Result<Vec<BlobRecord>, DbError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT blob_id, uploader_kind, uploader_id, size_bytes, blake3_hash, encrypted,
                        encrypted_meta, plain_name, plain_mime, created_at, expires_at
                 FROM blobs WHERE expires_at > ?1 ORDER BY created_at DESC",
            )?;
            let rows = stmt
                .query_map(params![now as i64], |r| {
                    Ok(BlobRecord {
                        blob_id: r.get(0)?,
                        uploader_kind: r.get(1)?,
                        uploader_id: r.get(2)?,
                        size_bytes: r.get::<_, i64>(3)? as u64,
                        blake3_hash: r.get(4)?,
                        encrypted: r.get::<_, i64>(5)? != 0,
                        encrypted_meta: r.get(6)?,
                        plain_name: r.get(7)?,
                        plain_mime: r.get(8)?,
                        created_at: r.get::<_, i64>(9)? as u64,
                        expires_at: r.get::<_, i64>(10)? as u64,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn delete_blob(&self, blob_id: &str) -> Result<bool, DbError> {
        self.with_conn(|conn| {
            let n = conn.execute("DELETE FROM blobs WHERE blob_id = ?1", params![blob_id])?;
            Ok(n > 0)
        })
    }

    pub fn storage_usage_bytes(&self) -> Result<u64, DbError> {
        self.with_conn(|conn| {
            let used_blobs: i64 =
                conn.query_row("SELECT COALESCE(SUM(size_bytes), 0) FROM blobs", [], |r| {
                    r.get(0)
                })?;
            let used_uploads: i64 = conn.query_row(
                "SELECT COALESCE(SUM(total_size), 0) FROM uploads",
                [],
                |r| r.get(0),
            )?;
            Ok((used_blobs as u64).saturating_add(used_uploads as u64))
        })
    }

    /// Deletes expired sessions, enrollment tokens, uploads, and blobs, returning file IDs to unlink.
    pub fn sweep_expired(&self, now: u64) -> Result<(Vec<String>, Vec<String>), DbError> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM web_sessions WHERE expires_at <= ?1",
                params![now as i64],
            )?;
            tx.execute(
                "DELETE FROM enrollment_tokens WHERE expires_at <= ?1",
                params![now as i64],
            )?;

            let expired_uploads = {
                let mut stmt =
                    tx.prepare("SELECT upload_id FROM uploads WHERE expires_at <= ?1")?;
                stmt.query_map(params![now as i64], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            let expired_blobs = {
                let mut stmt = tx.prepare("SELECT blob_id FROM blobs WHERE expires_at <= ?1")?;
                stmt.query_map(params![now as i64], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };

            tx.execute(
                "DELETE FROM uploads WHERE expires_at <= ?1",
                params![now as i64],
            )?;
            tx.execute(
                "DELETE FROM blobs WHERE expires_at <= ?1",
                params![now as i64],
            )?;
            tx.commit()?;
            Ok((expired_uploads, expired_blobs))
        })
    }
}

fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS owner_account (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            username TEXT NOT NULL,
            password_hash TEXT NOT NULL,
            e2e_enabled INTEGER NOT NULL,
            wrapped_vault_key TEXT,
            kdf_params TEXT,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS web_sessions (
            token_hash TEXT PRIMARY KEY,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS passkeys (
            cred_id TEXT PRIMARY KEY,
            label TEXT NOT NULL,
            passkey_json TEXT NOT NULL,
            prf_salt TEXT,
            wrapped_vault_key TEXT,
            created_at INTEGER NOT NULL,
            last_used_at INTEGER
        );

        CREATE TABLE IF NOT EXISTS devices (
            device_id TEXT PRIMARY KEY,
            device_name TEXT NOT NULL,
            enrolled_at INTEGER NOT NULL,
            last_seen_at INTEGER
        );

        CREATE TABLE IF NOT EXISTS enrollment_tokens (
            token_hash TEXT PRIMARY KEY,
            expires_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS uploads (
            upload_id TEXT PRIMARY KEY,
            owner_kind TEXT NOT NULL,
            owner_id TEXT NOT NULL,
            total_size INTEGER NOT NULL,
            received_offset INTEGER NOT NULL,
            encrypted INTEGER NOT NULL,
            encrypted_meta TEXT,
            plain_name TEXT,
            plain_mime TEXT,
            expected_blake3 TEXT,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS blobs (
            blob_id TEXT PRIMARY KEY,
            uploader_kind TEXT NOT NULL,
            uploader_id TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            blake3_hash TEXT NOT NULL,
            encrypted INTEGER NOT NULL,
            encrypted_meta TEXT,
            plain_name TEXT,
            plain_mime TEXT,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );",
    )
}

#[cfg(unix)]
fn set_owner_only_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_owner_only_file(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_setup_uniqueness_quota_and_expiry_work() {
        let db = SqliteStore::open_in_memory().expect("db");
        assert!(db.get_owner().expect("get").is_none());

        let owner = OwnerAccount {
            username: "owner".into(),
            password_hash: "hash".into(),
            e2e_enabled: true,
            wrapped_vault_key: Some("wrapped".into()),
            kdf_params: Some("argon2id".into()),
            created_at: 100,
        };
        db.create_owner(&owner).expect("create");
        assert!(matches!(
            db.create_owner(&owner),
            Err(DbError::AlreadyExists)
        ));

        let upload = UploadRecord {
            upload_id: "u1".into(),
            owner_kind: "owner".into(),
            owner_id: "owner".into(),
            total_size: 600,
            received_offset: 0,
            encrypted: true,
            encrypted_meta: Some("meta".into()),
            plain_name: None,
            plain_mime: None,
            expected_blake3: None,
            created_at: 100,
            expires_at: 200,
        };
        db.create_upload(&upload, 1000).expect("within quota");
        let over = UploadRecord {
            upload_id: "u2".into(),
            total_size: 500,
            ..upload.clone()
        };
        assert!(matches!(
            db.create_upload(&over, 1000),
            Err(DbError::QuotaExceeded)
        ));

        let (exp_u, exp_b) = db.sweep_expired(201).expect("sweep");
        assert_eq!(exp_u, vec!["u1".to_owned()]);
        assert!(exp_b.is_empty());
        assert_eq!(db.storage_usage_bytes().expect("usage"), 0);
    }
}

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use quicshare_core::bytes_to_hex;
use uuid::Uuid;

const HASH_BUF_SIZE: usize = 256 * 1024;

/// Disk storage for in-progress chunked uploads and committed cloud drop-box blobs.
#[derive(Debug, Clone)]
pub struct BlobStorage {
    uploads_dir: PathBuf,
    blobs_dir: PathBuf,
}

impl BlobStorage {
    pub fn new(data_dir: &Path) -> Result<Self, String> {
        let uploads_dir = data_dir.join("uploads");
        let blobs_dir = data_dir.join("blobs");
        fs::create_dir_all(&uploads_dir).map_err(|e| format!("create uploads dir: {e}"))?;
        fs::create_dir_all(&blobs_dir).map_err(|e| format!("create blobs dir: {e}"))?;
        set_owner_only_dir(&uploads_dir);
        set_owner_only_dir(&blobs_dir);
        Ok(Self {
            uploads_dir,
            blobs_dir,
        })
    }

    pub fn upload_path(&self, upload_id: &str) -> Result<PathBuf, String> {
        let id = parse_uuid(upload_id)?;
        Ok(self.uploads_dir.join(format!("{id}.part")))
    }

    pub fn blob_path(&self, blob_id: &str) -> Result<PathBuf, String> {
        let id = parse_uuid(blob_id)?;
        Ok(self.blobs_dir.join(format!("{id}.blob")))
    }

    /// Creates an empty `.part` file for a new upload session.
    pub fn create_upload(&self, upload_id: &str) -> Result<(), String> {
        let path = self.upload_path(upload_id)?;
        let file = File::create(&path).map_err(|e| format!("create upload file: {e}"))?;
        set_owner_only_file(&file);
        Ok(())
    }

    /// Appends `chunk` at `expected_offset` after verifying current disk offset matches exactly.
    pub fn append_chunk(
        &self,
        upload_id: &str,
        expected_offset: u64,
        total_size: u64,
        chunk: &[u8],
    ) -> Result<u64, ChunkWriteError> {
        let path = self.upload_path(upload_id).map_err(ChunkWriteError::Io)?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| ChunkWriteError::Io(e.to_string()))?;
        let current_len = file
            .metadata()
            .map_err(|e| ChunkWriteError::Io(e.to_string()))?
            .len();
        if current_len != expected_offset {
            return Err(ChunkWriteError::OffsetMismatch {
                actual: current_len,
            });
        }
        let new_offset = current_len
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| ChunkWriteError::Io("upload size overflow".into()))?;
        if new_offset > total_size {
            return Err(ChunkWriteError::ExceedsDeclaredSize);
        }
        file.seek(SeekFrom::Start(current_len))
            .map_err(|e| ChunkWriteError::Io(e.to_string()))?;
        file.write_all(chunk)
            .map_err(|e| ChunkWriteError::Io(e.to_string()))?;
        file.flush()
            .map_err(|e| ChunkWriteError::Io(e.to_string()))?;
        Ok(new_offset)
    }

    /// Streams `.part` to verify exact byte size and optional BLAKE3 digest, syncs, and renames atomically.
    pub fn finalize_upload(
        &self,
        upload_id: &str,
        blob_id: &str,
        expected_size: u64,
        expected_blake3: Option<&str>,
    ) -> Result<String, FinalizeError> {
        let part_path = self.upload_path(upload_id).map_err(FinalizeError::Io)?;
        let final_path = self.blob_path(blob_id).map_err(FinalizeError::Io)?;

        let (actual_size, actual_hash) = hash_file_streaming(&part_path)?;
        if actual_size != expected_size {
            return Err(FinalizeError::SizeMismatch {
                expected: expected_size,
                actual: actual_size,
            });
        }
        if let Some(expected) = expected_blake3
            && !expected.eq_ignore_ascii_case(&actual_hash)
        {
            return Err(FinalizeError::HashMismatch);
        }

        // Open with write access because Windows FlushFileBuffers (sync_all) requires GENERIC_WRITE.
        let file = OpenOptions::new()
            .write(true)
            .open(&part_path)
            .map_err(|e| FinalizeError::Io(e.to_string()))?;
        file.sync_all()
            .map_err(|e| FinalizeError::Io(e.to_string()))?;
        drop(file);

        fs::rename(&part_path, &final_path).map_err(|e| FinalizeError::Io(e.to_string()))?;
        Ok(actual_hash)
    }

    pub fn remove_upload(&self, upload_id: &str) {
        if let Ok(path) = self.upload_path(upload_id) {
            let _ = fs::remove_file(path);
        }
    }

    pub fn remove_blob(&self, blob_id: &str) {
        if let Ok(path) = self.blob_path(blob_id) {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Debug)]
pub enum ChunkWriteError {
    OffsetMismatch { actual: u64 },
    ExceedsDeclaredSize,
    Io(String),
}

#[derive(Debug)]
pub enum FinalizeError {
    SizeMismatch { expected: u64, actual: u64 },
    HashMismatch,
    Io(String),
}

/// Parses a single HTTP `Range: bytes=start-end` header against `total_size`.
/// Returns `Ok(None)` when no range is requested, or `Ok(Some((start, end_inclusive)))`.
pub fn parse_byte_range(
    header: Option<&str>,
    total_size: u64,
) -> Result<Option<(u64, u64)>, &'static str> {
    let Some(raw) = header else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    let Some(spec) = trimmed.strip_prefix("bytes=") else {
        return Err("unsupported range unit");
    };
    if spec.contains(',') {
        return Err("multiple ranges unsupported");
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return Err("malformed range");
    };
    if total_size == 0 {
        return Err("empty resource");
    }

    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().map_err(|_| "invalid suffix length")?;
        if suffix == 0 {
            return Err("zero suffix length");
        }
        let start = total_size.saturating_sub(suffix);
        return Ok(Some((start, total_size - 1)));
    }

    let start: u64 = start_s.parse().map_err(|_| "invalid range start")?;
    if start >= total_size {
        return Err("range start out of bounds");
    }
    let end = if end_s.is_empty() {
        total_size - 1
    } else {
        let parsed: u64 = end_s.parse().map_err(|_| "invalid range end")?;
        parsed.min(total_size - 1)
    };
    if end < start {
        return Err("range end before start");
    }
    Ok(Some((start, end)))
}

fn parse_uuid(raw: &str) -> Result<Uuid, String> {
    Uuid::parse_str(raw.trim()).map_err(|_| "invalid identifier".to_owned())
}

fn hash_file_streaming(path: &Path) -> Result<(u64, String), FinalizeError> {
    use std::io::Read;
    let mut file = File::open(path).map_err(|e| FinalizeError::Io(e.to_string()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_BUF_SIZE];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| FinalizeError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((total, bytes_to_hex(hasher.finalize().as_bytes())))
}

#[cfg(unix)]
fn set_owner_only_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_owner_only_dir(_path: &Path) {}

#[cfg(unix)]
fn set_owner_only_file(file: &File) {
    use std::os::unix::fs::PermissionsExt;
    let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_owner_only_file(_file: &File) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_range_parsing_handles_valid_and_invalid_inputs() {
        assert_eq!(parse_byte_range(None, 100), Ok(None));
        assert_eq!(parse_byte_range(Some("bytes=0-9"), 100), Ok(Some((0, 9))));
        assert_eq!(parse_byte_range(Some("bytes=50-"), 100), Ok(Some((50, 99))));
        assert_eq!(parse_byte_range(Some("bytes=-20"), 100), Ok(Some((80, 99))));
        assert_eq!(
            parse_byte_range(Some("bytes=90-500"), 100),
            Ok(Some((90, 99)))
        );
        assert!(parse_byte_range(Some("bytes=100-110"), 100).is_err());
        assert!(parse_byte_range(Some("bytes=20-10"), 100).is_err());
        assert!(parse_byte_range(Some("bytes=0-1,2-3"), 100).is_err());
        assert!(parse_byte_range(Some("items=0-1"), 100).is_err());
    }

    #[test]
    fn storage_rejects_path_traversal_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = BlobStorage::new(dir.path()).expect("storage");
        assert!(storage.upload_path("../evil").is_err());
        assert!(storage.blob_path("not-a-uuid").is_err());
    }
}

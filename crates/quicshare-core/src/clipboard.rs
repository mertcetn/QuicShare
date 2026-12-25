use std::fmt;
use std::fs::{self, File};
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::sync::mpsc;

use crate::error::ClipboardError;

/// Canonical MIME type for UTF-8 plain-text clipboard items.
pub const MIME_TEXT_PLAIN: &str = "text/plain;charset=utf-8";

/// Canonical MIME type for PNG image clipboard items.
pub const MIME_IMAGE_PNG: &str = "image/png";

/// Default maximum payload size sent inline inside a `ClipboardUpdate` control frame (192 KiB).
/// Larger clipboard items are offered as file transfers instead.
pub const DEFAULT_MAX_INLINE_CLIPBOARD_BYTES: usize = 192 * 1024;

/// Maximum permitted PNG width or height to guard against decompression bombs.
pub const MAX_PNG_DIMENSION: u32 = 16_384;

/// Maximum permitted decoded RGBA8 buffer size (64 MiB).
pub const MAX_DECODED_RGBA_BYTES: usize = 64 * 1024 * 1024;

const MAX_SETTINGS_FILE_BYTES: u64 = 64 * 1024;
const SETTINGS_FILE_VERSION: u32 = 1;

fn default_max_inline_bytes() -> usize {
    DEFAULT_MAX_INLINE_CLIPBOARD_BYTES
}

/// Supported clipboard payload types (text and PNG images).
#[derive(Clone, PartialEq, Eq)]
pub enum ClipboardContent {
    Text(String),
    Png(Vec<u8>),
}

/// Redacts clipboard contents in `Debug` output so secrets are never logged.
impl fmt::Debug for ClipboardContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(s) => f
                .debug_struct("ClipboardContent::Text")
                .field("byte_len", &s.len())
                .finish(),
            Self::Png(bytes) => f
                .debug_struct("ClipboardContent::Png")
                .field("byte_len", &bytes.len())
                .finish(),
        }
    }
}

impl ClipboardContent {
    pub fn mime(&self) -> &'static str {
        match self {
            Self::Text(_) => MIME_TEXT_PLAIN,
            Self::Png(_) => MIME_IMAGE_PNG,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Text(s) => s.as_bytes(),
            Self::Png(b) => b.as_slice(),
        }
    }

    pub fn byte_len(&self) -> usize {
        self.as_bytes().len()
    }

    /// Computes a domain-separated BLAKE3 content hash for loop prevention.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(self.mime().as_bytes());
        hasher.update(&[0u8]);
        hasher.update(self.as_bytes());
        *hasher.finalize().as_bytes()
    }

    /// Generates a safe fallback filename when offering oversized clipboard items as file transfers.
    pub fn suggested_filename(&self, seq: u64) -> String {
        match self {
            Self::Text(_) => format!("clipboard-{seq}.txt"),
            Self::Png(_) => format!("clipboard-{seq}.png"),
        }
    }

    /// Constructs a validated `ClipboardContent` from a wire MIME type and raw bytes.
    pub fn from_mime_and_bytes(mime: &str, bytes: Vec<u8>) -> Result<Self, ClipboardError> {
        let normalized = mime.split(';').next().unwrap_or("").trim();
        if normalized.eq_ignore_ascii_case("text/plain") {
            let text = String::from_utf8(bytes).map_err(|_| {
                ClipboardError::InvalidMime("text/plain payload is not UTF-8".into())
            })?;
            Ok(Self::Text(text))
        } else if normalized.eq_ignore_ascii_case(MIME_IMAGE_PNG) {
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(ClipboardError::ImageCodec(
                    "payload is missing PNG signature".into(),
                ));
            }
            Ok(Self::Png(bytes))
        } else {
            Err(ClipboardError::InvalidMime(mime.to_owned()))
        }
    }
}

/// Outcome of reading the OS clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardRead {
    Content(ClipboardContent),
    Empty,
    Concealed,
}

/// Encodes raw RGBA8 pixel bytes into a PNG byte buffer.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, ClipboardError> {
    if width == 0 || height == 0 || width > MAX_PNG_DIMENSION || height > MAX_PNG_DIMENSION {
        return Err(ClipboardError::ImageCodec(format!(
            "invalid image dimensions {width}x{height}"
        )));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ClipboardError::ImageCodec("image dimensions overflow".into()))?;
    if expected > MAX_DECODED_RGBA_BYTES {
        return Err(ClipboardError::PayloadTooLarge {
            size: expected,
            max: MAX_DECODED_RGBA_BYTES,
        });
    }
    if rgba.len() != expected {
        return Err(ClipboardError::ImageCodec(format!(
            "expected {expected} RGBA bytes, got {}",
            rgba.len()
        )));
    }

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|err| ClipboardError::ImageCodec(err.to_string()))?;
        writer
            .write_image_data(rgba)
            .map_err(|err| ClipboardError::ImageCodec(err.to_string()))?;
    }
    Ok(out)
}

/// Decodes a PNG byte buffer into `(width, height, rgba8_bytes)` with strict dimension limits.
pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ClipboardError> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .map_err(|err| ClipboardError::ImageCodec(err.to_string()))?;
    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > MAX_PNG_DIMENSION
        || info.height > MAX_PNG_DIMENSION
    {
        return Err(ClipboardError::ImageCodec(format!(
            "invalid PNG dimensions {}x{}",
            info.width, info.height
        )));
    }
    let output_size = reader
        .output_buffer_size()
        .ok_or_else(|| ClipboardError::ImageCodec("PNG output size unknown or overflows".into()))?;
    if output_size > MAX_DECODED_RGBA_BYTES {
        return Err(ClipboardError::PayloadTooLarge {
            size: output_size,
            max: MAX_DECODED_RGBA_BYTES,
        });
    }

    let mut buf = vec![0u8; output_size];
    let frame_info = reader
        .next_frame(&mut buf)
        .map_err(|err| ClipboardError::ImageCodec(err.to_string()))?;
    buf.truncate(frame_info.buffer_size());

    if frame_info.color_type != png::ColorType::Rgba || frame_info.bit_depth != png::BitDepth::Eight
    {
        return Err(ClipboardError::ImageCodec(format!(
            "unsupported decoded PNG format {:?}/{:?}",
            frame_info.color_type, frame_info.bit_depth
        )));
    }
    Ok((frame_info.width, frame_info.height, buf))
}

/// Identifies OS/password-manager clipboard format hints indicating sensitive or concealed data.
pub fn is_concealed_format_name(format: &str) -> bool {
    let lower = format.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "excludeclipboardcontentfrommonitorprocessing"
            | "clipboard viewer ignore"
            | "org.nspasteboard.concealedtype"
            | "org.nspasteboard.transienttype"
            | "org.nspasteboard.autogeneratedtype"
            | "com.agilebits.onepassword"
            | "x-kde-passwordmanagerhint"
            | "application/x-password"
    )
}

/// Persisted global clipboard synchronization settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardSettings {
    #[serde(default)]
    pub global_paused: bool,
    #[serde(default = "default_max_inline_bytes")]
    pub max_inline_bytes: usize,
}

impl Default for ClipboardSettings {
    fn default() -> Self {
        Self {
            global_paused: false,
            max_inline_bytes: DEFAULT_MAX_INLINE_CLIPBOARD_BYTES,
        }
    }
}

/// Persistence backend for `ClipboardSettings`.
pub trait ClipboardSettingsStore {
    fn load(&self) -> Result<ClipboardSettings, ClipboardError>;
    fn save(&self, settings: &ClipboardSettings) -> Result<(), ClipboardError>;
}

/// In-memory `ClipboardSettingsStore` implementation for tests.
#[derive(Default)]
pub struct MemoryClipboardSettingsStore {
    settings: Mutex<ClipboardSettings>,
}

impl MemoryClipboardSettingsStore {
    pub fn new(settings: ClipboardSettings) -> Self {
        Self {
            settings: Mutex::new(settings),
        }
    }
}

impl ClipboardSettingsStore for MemoryClipboardSettingsStore {
    fn load(&self) -> Result<ClipboardSettings, ClipboardError> {
        self.settings
            .lock()
            .map(|g| g.clone())
            .map_err(|_| ClipboardError::LockPoisoned)
    }

    fn save(&self, settings: &ClipboardSettings) -> Result<(), ClipboardError> {
        let mut guard = self
            .settings
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        *guard = settings.clone();
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ClipboardSettingsFileV1 {
    version: u32,
    settings: ClipboardSettings,
}

/// File-backed `ClipboardSettingsStore` persisting settings in a versioned CBOR envelope.
pub struct FileClipboardSettingsStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileClipboardSettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ClipboardSettingsStore for FileClipboardSettingsStore {
    fn load(&self) -> Result<ClipboardSettings, ClipboardError> {
        let _guard = self.lock.lock().map_err(|_| ClipboardError::LockPoisoned)?;
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ClipboardSettings::default());
            }
            Err(err) => return Err(ClipboardError::Io(err)),
        };
        let len = file.metadata()?.len();
        if len > MAX_SETTINGS_FILE_BYTES {
            return Err(ClipboardError::PayloadTooLarge {
                size: usize::try_from(len).unwrap_or(usize::MAX),
                max: MAX_SETTINGS_FILE_BYTES as usize,
            });
        }
        let envelope: ClipboardSettingsFileV1 = ciborium::from_reader(file)
            .map_err(|err| ClipboardError::Serialization(err.to_string()))?;
        if envelope.version != SETTINGS_FILE_VERSION {
            return Err(ClipboardError::Serialization(format!(
                "unsupported settings version {}",
                envelope.version
            )));
        }
        Ok(envelope.settings)
    }

    fn save(&self, settings: &ClipboardSettings) -> Result<(), ClipboardError> {
        let _guard = self.lock.lock().map_err(|_| ClipboardError::LockPoisoned)?;
        let envelope = ClipboardSettingsFileV1 {
            version: SETTINGS_FILE_VERSION,
            settings: settings.clone(),
        };
        let mut encoded = Vec::new();
        ciborium::into_writer(&envelope, &mut encoded)
            .map_err(|err| ClipboardError::Serialization(err.to_string()))?;

        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.exists() {
            fs::create_dir_all(parent)?;
            set_owner_only_dir_permissions(parent)?;
        }

        let mut tmp = NamedTempFile::new_in(parent)?;
        set_owner_only_file_permissions(tmp.as_file())?;
        tmp.write_all(&encoded)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)
            .map_err(|err| ClipboardError::Io(err.error))?;
        Ok(())
    }
}

#[cfg(unix)]
fn set_owner_only_file_permissions(file: &File) -> Result<(), ClipboardError> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only_file_permissions(_file: &File) -> Result<(), ClipboardError> {
    Ok(())
}

#[cfg(unix)]
fn set_owner_only_dir_permissions(dir: &Path) -> Result<(), ClipboardError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only_dir_permissions(_dir: &Path) -> Result<(), ClipboardError> {
    Ok(())
}

/// Platform-agnostic clipboard read/write backend.
pub trait ClipboardBackend: Send + Sync {
    fn read(&self) -> Result<ClipboardRead, ClipboardError>;
    fn write(&self, content: &ClipboardContent) -> Result<(), ClipboardError>;
}

/// Guard stopping a running `ClipboardEventSource` when dropped or explicitly stopped.
pub struct ClipboardWatchGuard {
    stop_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl ClipboardWatchGuard {
    pub fn new(stop_fn: impl FnOnce() + Send + 'static) -> Self {
        Self {
            stop_fn: Some(Box::new(stop_fn)),
        }
    }

    pub fn stop(mut self) {
        if let Some(f) = self.stop_fn.take() {
            f();
        }
    }
}

impl Drop for ClipboardWatchGuard {
    fn drop(&mut self) {
        if let Some(f) = self.stop_fn.take() {
            f();
        }
    }
}

/// Event-driven source notifying whenever the clipboard changes.
pub trait ClipboardEventSource: Send + Sync {
    fn start(&self, notify_tx: mpsc::Sender<()>) -> Result<ClipboardWatchGuard, ClipboardError>;
}

/// In-memory mock clipboard simulating OS echo notifications on `write`.
#[derive(Clone, Default)]
pub struct MockClipboard {
    inner: Arc<MockClipboardInner>,
}

struct MockClipboardInner {
    current: Mutex<ClipboardRead>,
    listeners: Mutex<Vec<mpsc::Sender<()>>>,
    remote_writes: AtomicU64,
}

impl Default for MockClipboardInner {
    fn default() -> Self {
        Self {
            current: Mutex::new(ClipboardRead::Empty),
            listeners: Mutex::new(Vec::new()),
            remote_writes: AtomicU64::new(0),
        }
    }
}

impl MockClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Simulates a local user copy and notifies attached watchers.
    pub fn set_user_copy(&self, read: ClipboardRead) {
        if let Ok(mut cur) = self.inner.current.lock() {
            *cur = read;
        }
        self.notify();
    }

    pub fn current(&self) -> ClipboardRead {
        self.inner
            .current
            .lock()
            .map(|c| c.clone())
            .unwrap_or(ClipboardRead::Empty)
    }

    pub fn remote_write_count(&self) -> u64 {
        self.inner.remote_writes.load(Ordering::Acquire)
    }

    fn notify(&self) {
        if let Ok(mut listeners) = self.inner.listeners.lock() {
            listeners.retain(|tx| tx.try_send(()).is_ok() || !tx.is_closed());
        }
    }
}

impl ClipboardBackend for MockClipboard {
    fn read(&self) -> Result<ClipboardRead, ClipboardError> {
        self.inner
            .current
            .lock()
            .map(|c| c.clone())
            .map_err(|_| ClipboardError::LockPoisoned)
    }

    fn write(&self, content: &ClipboardContent) -> Result<(), ClipboardError> {
        {
            let mut cur = self
                .inner
                .current
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            *cur = ClipboardRead::Content(content.clone());
        }
        self.inner.remote_writes.fetch_add(1, Ordering::Release);
        // Simulate real OS clipboard firing a change event after our own write.
        self.notify();
        Ok(())
    }
}

impl ClipboardEventSource for MockClipboard {
    fn start(&self, notify_tx: mpsc::Sender<()>) -> Result<ClipboardWatchGuard, ClipboardError> {
        let mut listeners = self
            .inner
            .listeners
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        listeners.push(notify_tx);
        Ok(ClipboardWatchGuard::new(|| {}))
    }
}

/// Desktop clipboard backend powered by `arboard`.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct DesktopClipboard;

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl DesktopClipboard {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl ClipboardBackend for DesktopClipboard {
    fn read(&self) -> Result<ClipboardRead, ClipboardError> {
        if os_clipboard_is_concealed() {
            return Ok(ClipboardRead::Concealed);
        }

        let mut clipboard = arboard::Clipboard::new()
            .map_err(|err| ClipboardError::Unavailable(err.to_string()))?;

        match clipboard.get_text() {
            Ok(text) if !text.is_empty() => {
                return Ok(ClipboardRead::Content(ClipboardContent::Text(text)));
            }
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
            Err(err) => {
                tracing::debug!(error = %err, "clipboard text read failed; trying image");
            }
        }

        match clipboard.get_image() {
            Ok(img) => {
                let width = u32::try_from(img.width)
                    .map_err(|_| ClipboardError::ImageCodec("image width overflow".into()))?;
                let height = u32::try_from(img.height)
                    .map_err(|_| ClipboardError::ImageCodec("image height overflow".into()))?;
                let png = encode_rgba_to_png(width, height, img.bytes.as_ref())?;
                Ok(ClipboardRead::Content(ClipboardContent::Png(png)))
            }
            Err(arboard::Error::ContentNotAvailable) => Ok(ClipboardRead::Empty),
            Err(err) => Err(ClipboardError::Unavailable(err.to_string())),
        }
    }

    fn write(&self, content: &ClipboardContent) -> Result<(), ClipboardError> {
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|err| ClipboardError::Unavailable(err.to_string()))?;

        match content {
            ClipboardContent::Text(text) => clipboard
                .set_text(text.clone())
                .map_err(|err| ClipboardError::Unavailable(err.to_string())),
            ClipboardContent::Png(png_bytes) => {
                let (width, height, rgba) = decode_png_to_rgba(png_bytes)?;
                clipboard
                    .set_image(arboard::ImageData {
                        width: width as usize,
                        height: height as usize,
                        bytes: std::borrow::Cow::Owned(rgba),
                    })
                    .map_err(|err| ClipboardError::Unavailable(err.to_string()))
            }
        }
    }
}

/// Checks Windows clipboard formats commonly used by password managers to mark concealed content.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn os_clipboard_is_concealed() -> bool {
    use windows_sys::Win32::System::DataExchange::{
        IsClipboardFormatAvailable, RegisterClipboardFormatW,
    };

    const NAMES: [&str; 2] = [
        "ExcludeClipboardContentFromMonitorProcessing",
        "Clipboard Viewer Ignore",
    ];

    for name in NAMES {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a valid, NUL-terminated UTF-16 buffer for the duration of this call.
        // `RegisterClipboardFormatW` and `IsClipboardFormatAvailable` do not retain the pointer.
        let fmt = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
        if fmt != 0 {
            // SAFETY: `IsClipboardFormatAvailable` is a pure query on a registered format ID.
            let present = unsafe { IsClipboardFormatAvailable(fmt) } != 0;
            if present {
                return true;
            }
        }
    }
    false
}

/// Placeholder for macOS/Linux concealed-format inspection (documented in `docs/security.md`).
#[cfg(not(target_os = "windows"))]
fn os_clipboard_is_concealed() -> bool {
    false
}

/// Event-driven desktop clipboard watcher powered by `clipboard-master`.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct DesktopClipboardWatcher;

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl DesktopClipboardWatcher {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl ClipboardEventSource for DesktopClipboardWatcher {
    fn start(&self, notify_tx: mpsc::Sender<()>) -> Result<ClipboardWatchGuard, ClipboardError> {
        struct Handler {
            notify_tx: mpsc::Sender<()>,
        }

        impl clipboard_master::ClipboardHandler for Handler {
            fn on_clipboard_change(&mut self) -> clipboard_master::CallbackResult {
                match self.notify_tx.try_send(()) {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {
                        clipboard_master::CallbackResult::Next
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        clipboard_master::CallbackResult::Stop
                    }
                }
            }

            fn on_clipboard_error(
                &mut self,
                error: std::io::Error,
            ) -> clipboard_master::CallbackResult {
                tracing::debug!(error = %error, "clipboard watcher error");
                clipboard_master::CallbackResult::Next
            }
        }

        let (ready_tx, ready_rx) =
            std::sync::mpsc::sync_channel::<Result<clipboard_master::Shutdown, String>>(1);
        let handle = std::thread::Builder::new()
            .name("quicshare-clipboard-watcher".into())
            .spawn(move || {
                let mut master = match clipboard_master::Master::new(Handler { notify_tx }) {
                    Ok(m) => m,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.to_string()));
                        return;
                    }
                };
                let shutdown = master.shutdown_channel();
                if ready_tx.send(Ok(shutdown)).is_err() {
                    return;
                }
                let _ = master.run();
            })
            .map_err(|err| ClipboardError::Watcher(err.to_string()))?;

        let shutdown = ready_rx
            .recv()
            .map_err(|_| ClipboardError::Watcher("watcher thread exited before ready".into()))?
            .map_err(ClipboardError::Watcher)?;

        let handle = Mutex::new(Some(handle));
        Ok(ClipboardWatchGuard::new(move || {
            shutdown.signal();
            if let Ok(mut guard) = handle.lock()
                && let Some(join) = guard.take()
            {
                let _ = join.join();
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_content_debug_redacts_secret_payload() {
        let content = ClipboardContent::Text("super-secret-password-123".into());
        let dbg = format!("{content:?}");
        assert!(dbg.contains("byte_len"));
        assert!(!dbg.contains("super-secret-password-123"));
    }

    #[test]
    fn png_encode_decode_round_trip_and_limits() {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 128,
        ];
        let encoded = encode_rgba_to_png(2, 2, &rgba).expect("encode");
        let (w, h, decoded) = decode_png_to_rgba(&encoded).expect("decode");
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, rgba);

        assert!(encode_rgba_to_png(0, 2, &[]).is_err());
        assert!(encode_rgba_to_png(MAX_PNG_DIMENSION + 1, 1, &[]).is_err());
        assert!(decode_png_to_rgba(b"not a png").is_err());
    }

    #[test]
    fn concealed_format_classifier_matches_known_hints() {
        assert!(is_concealed_format_name(
            "ExcludeClipboardContentFromMonitorProcessing"
        ));
        assert!(is_concealed_format_name("org.nspasteboard.ConcealedType"));
        assert!(is_concealed_format_name("x-kde-passwordManagerHint"));
        assert!(!is_concealed_format_name("text/plain"));
        assert!(!is_concealed_format_name("image/png"));
    }

    #[test]
    fn file_clipboard_settings_store_persists_across_reloads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state").join("clipboard.cbor");
        let store = FileClipboardSettingsStore::new(&path);

        assert!(!store.load().expect("default load").global_paused);

        let updated = ClipboardSettings {
            global_paused: true,
            max_inline_bytes: 64 * 1024,
        };
        store.save(&updated).expect("save");

        let reloaded = FileClipboardSettingsStore::new(&path);
        assert_eq!(reloaded.load().expect("reload"), updated);
    }
}

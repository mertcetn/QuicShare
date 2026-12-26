use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{BufWriter, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, RecvStream, SendStream};
use tokio::fs;
use tokio::sync::{Semaphore, mpsc, watch};

use crate::error::TransferError;
use crate::identity::DeviceId;
use crate::protocol::{
    ControlMessage, DEFAULT_CHUNK_SIZE, DataStreamHeader, FileMetadata, ProtocolLimits, TransferId,
    extract_safe_filename, read_control_message, read_data_header, validate_transfer_offer,
    write_control_message, write_data_header,
};

const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(100);
const RESUME_KEY_DOMAIN: &[u8] = b"quicshare-resume-v1";
const ERR_CODE_TRANSFER_ABORT: u32 = 0x2001;
const IO_PIPELINE_DEPTH: usize = 4;

/// Policy applied when a received file's sanitized name already exists in the destination directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileCollisionPolicy {
    #[default]
    Rename,
    Overwrite,
    Reject,
}

/// Progress snapshot emitted (rate-limited) by sender and receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgressEvent {
    pub transfer_id: TransferId,
    pub file_index: u32,
    pub file_bytes: u64,
    pub file_total_bytes: u64,
    pub total_bytes_transferred: u64,
    pub total_bytes: u64,
}

/// Metadata returned for each successfully received and verified file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFile {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub blake3_hash: [u8; 32],
    pub resumed_from: u64,
}

/// Summary returned after receiving and verifying a complete transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSummary {
    pub transfer_id: TransferId,
    pub files: Vec<ReceivedFile>,
    pub total_bytes_transferred: u64,
}

/// Summary returned after sending a complete transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendSummary {
    pub transfer_id: TransferId,
    pub files_sent: usize,
    pub total_bytes_sent: u64,
    pub resumed_bytes_skipped: u64,
}

/// Incoming offer details presented to the receiver's confirmation callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferOfferInfo {
    pub transfer_id: TransferId,
    pub peer_id: DeviceId,
    pub files: Vec<FileMetadata>,
}

/// Handle used to cancel an active send or receive operation.
#[derive(Clone)]
pub struct TransferCancelHandle {
    tx: watch::Sender<bool>,
}

impl TransferCancelHandle {
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }
}

/// Creates a `(TransferCancelHandle, cancel_rx)` pair for cooperative cancellation.
pub fn cancel_channel() -> (TransferCancelHandle, watch::Receiver<bool>) {
    let (tx, rx) = watch::channel(false);
    (TransferCancelHandle { tx }, rx)
}

/// Computes a file's byte length and BLAKE3 hash using constant-memory streaming I/O.
pub async fn hash_file_streaming(path: &Path) -> Result<(u64, [u8; 32]), TransferError> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::File::open(&owned)?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; DEFAULT_CHUNK_SIZE];
        let mut total = 0u64;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total = total.saturating_add(n as u64);
        }
        Ok((total, *hasher.finalize().as_bytes()))
    })
    .await
    .map_err(|err| TransferError::StreamIo(err.to_string()))?
}

/// Computes a deterministic temporary `.part` path for resuming an interrupted file transfer.
pub fn resume_part_path(
    dest_dir: &Path,
    peer_id: &DeviceId,
    name: &str,
    size: u64,
    expected_hash: Option<&[u8; 32]>,
) -> PathBuf {
    let mut hasher = blake3::Hasher::new();
    hasher.update(RESUME_KEY_DOMAIN);
    hasher.update(peer_id.as_bytes());
    hasher.update(&(name.len() as u32).to_be_bytes());
    hasher.update(name.as_bytes());
    hasher.update(&size.to_be_bytes());
    if let Some(h) = expected_hash {
        hasher.update(&[1]);
        hasher.update(h);
    } else {
        hasher.update(&[0]);
    }
    let digest = hasher.finalize();
    let mut key_hex = String::with_capacity(32);
    for byte in &digest.as_bytes()[..16] {
        let _ = write!(&mut key_hex, "{byte:02x}");
    }
    dest_dir.join(format!(".quicshare-{key_hex}.part"))
}

/// Sends one or more local files over an authenticated `iroh` connection with
/// pipelined constant-memory streaming I/O, BLAKE3 verification, cancellation, and resume support.
pub async fn send_files(
    conn: &Connection,
    paths: &[PathBuf],
    limits: ProtocolLimits,
    progress_tx: Option<mpsc::Sender<TransferProgressEvent>>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<SendSummary, TransferError> {
    if paths.is_empty() {
        return Err(TransferError::EmptyOffer);
    }
    if paths.len() > limits.max_files_per_offer {
        return Err(TransferError::TooManyFiles {
            count: paths.len(),
            max: limits.max_files_per_offer,
        });
    }

    let mut files = Vec::with_capacity(paths.len());
    let mut seen_names = HashSet::with_capacity(paths.len());
    for path in paths {
        if *cancel_rx.borrow() {
            return Err(TransferError::Cancelled);
        }
        let name = extract_safe_filename(path, limits.max_filename_bytes)?;
        if !seen_names.insert(name.to_ascii_lowercase()) {
            return Err(TransferError::DuplicateFilename);
        }
        let (size, digest) = hash_file_streaming(path).await?;
        files.push(FileMetadata {
            name,
            size,
            blake3_hash: Some(digest),
        });
    }

    validate_transfer_offer(&files, &limits)?;
    let transfer_id = TransferId::generate()?;
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();

    let (mut ctrl_send, mut ctrl_recv) = conn
        .open_bi()
        .await
        .map_err(|err| TransferError::StreamIo(err.to_string()))?;

    write_control_message(
        &mut ctrl_send,
        &ControlMessage::TransferOffer {
            transfer_id,
            files: files.clone(),
        },
        limits.max_control_message_bytes,
    )
    .await?;

    let resume_offsets =
        match read_control_message(&mut ctrl_recv, limits.max_control_message_bytes).await? {
            Some(ControlMessage::OfferResponse {
                transfer_id: resp_id,
                accept,
                reason,
                resume_offsets,
            }) if resp_id == transfer_id => {
                if !accept {
                    return Err(TransferError::Rejected { reason });
                }
                if resume_offsets.is_empty() {
                    vec![0u64; files.len()]
                } else if resume_offsets.len() != files.len() {
                    return Err(TransferError::InvalidFrame(
                        "resume_offsets length mismatch".into(),
                    ));
                } else {
                    for (idx, (&offset, meta)) in resume_offsets.iter().zip(&files).enumerate() {
                        if offset > meta.size {
                            return Err(TransferError::InvalidResumeOffset {
                                file_index: idx,
                                offset,
                                size: meta.size,
                            });
                        }
                    }
                    resume_offsets
                }
            }
            Some(ControlMessage::TransferAbort {
                transfer_id: abort_id,
                reason,
            }) if abort_id == transfer_id => return Err(TransferError::Aborted { reason }),
            Some(_) => return Err(TransferError::UnexpectedMessage),
            None => return Err(TransferError::StreamClosed),
        };

    let chunk_size = limits.chunk_size.max(4096);
    let mut total_bytes_sent = 0u64;
    let mut resumed_bytes_skipped = 0u64;
    let mut last_progress = Instant::now() - PROGRESS_MIN_INTERVAL;

    for (idx, (path, meta)) in paths.iter().zip(&files).enumerate() {
        let offset = resume_offsets[idx];
        resumed_bytes_skipped = resumed_bytes_skipped.saturating_add(offset);
        if offset == meta.size {
            continue;
        }

        if *cancel_rx.borrow() {
            let _ = send_abort(
                &mut ctrl_send,
                transfer_id,
                "cancelled by sender",
                limits.max_control_message_bytes,
            )
            .await;
            return Err(TransferError::Cancelled);
        }

        let mut uni = conn
            .open_uni()
            .await
            .map_err(|err| TransferError::StreamIo(err.to_string()))?;
        write_data_header(
            &mut uni,
            &DataStreamHeader {
                transfer_id,
                file_index: u32::try_from(idx)
                    .map_err(|_| TransferError::InvalidHeader("file index overflow".into()))?,
                offset,
            },
        )
        .await?;

        let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(IO_PIPELINE_DEPTH);
        let reader_path = path.clone();
        let reader_task = tokio::task::spawn_blocking(move || -> Result<(), TransferError> {
            let mut file = std::fs::File::open(&reader_path)?;
            if offset > 0 {
                file.seek(SeekFrom::Start(offset))?;
            }
            loop {
                let mut chunk = vec![0u8; chunk_size];
                let n = file.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                chunk.truncate(n);
                if chunk_tx.blocking_send(chunk).is_err() {
                    break;
                }
            }
            Ok(())
        });

        let mut file_bytes = offset;
        while let Some(chunk) = chunk_rx.recv().await {
            if *cancel_rx.borrow() {
                drop(chunk_rx);
                let _ = reader_task.await;
                let _ = uni.reset(ERR_CODE_TRANSFER_ABORT.into());
                let _ = send_abort(
                    &mut ctrl_send,
                    transfer_id,
                    "cancelled by sender",
                    limits.max_control_message_bytes,
                )
                .await;
                return Err(TransferError::Cancelled);
            }

            let chunk_len = chunk.len() as u64;
            uni.write_all(&chunk)
                .await
                .map_err(|err| TransferError::StreamIo(err.to_string()))?;

            file_bytes = file_bytes.saturating_add(chunk_len);
            total_bytes_sent = total_bytes_sent.saturating_add(chunk_len);

            emit_progress(
                &progress_tx,
                &mut last_progress,
                file_bytes == meta.size,
                TransferProgressEvent {
                    transfer_id,
                    file_index: idx as u32,
                    file_bytes,
                    file_total_bytes: meta.size,
                    total_bytes_transferred: resumed_bytes_skipped.saturating_add(total_bytes_sent),
                    total_bytes,
                },
            );
        }

        reader_task
            .await
            .map_err(|err| TransferError::StreamIo(err.to_string()))??;

        uni.finish()
            .map_err(|err| TransferError::StreamIo(err.to_string()))?;
        tracing::debug!(
            transfer = %transfer_id,
            file_index = idx,
            bytes = file_bytes,
            "finished sending file stream"
        );
    }

    match read_control_message(&mut ctrl_recv, limits.max_control_message_bytes).await? {
        Some(ControlMessage::TransferDone {
            transfer_id: done_id,
        }) if done_id == transfer_id => {
            let _ = ctrl_send.finish();
            tracing::info!(
                transfer = %transfer_id,
                files = files.len(),
                sent = total_bytes_sent,
                resumed_skipped = resumed_bytes_skipped,
                "transfer sent successfully"
            );
            Ok(SendSummary {
                transfer_id,
                files_sent: files.len(),
                total_bytes_sent,
                resumed_bytes_skipped,
            })
        }
        Some(ControlMessage::TransferAbort {
            transfer_id: abort_id,
            reason,
        }) if abort_id == transfer_id => Err(TransferError::Aborted { reason }),
        Some(_) => Err(TransferError::UnexpectedMessage),
        None => Err(TransferError::StreamClosed),
    }
}

/// Abstract streaming file source allowing non-filesystem inputs (such as Android
/// `content://` URIs) to send files with constant bounded memory usage.
pub trait StreamFileSource: Send + Sync {
    /// Unsanitized display name (validated and sanitized by the sender).
    fn name(&self) -> &str;

    /// Total byte length declared for this source.
    fn size(&self) -> u64;

    /// Reads up to `max_bytes` from the current stream position, returning an empty `Vec` on EOF.
    fn read_chunk(&self, max_bytes: usize) -> std::io::Result<Vec<u8>>;

    /// Rewinds the stream to byte offset `0`.
    fn reset(&self) -> std::io::Result<()>;
}

/// Sends one or more streaming sources (e.g. Android `content://` URIs) over an authenticated
/// `iroh` connection with constant bounded memory, BLAKE3 verification, cancellation, and resume.
pub async fn send_stream_sources(
    conn: &Connection,
    sources: Vec<Arc<dyn StreamFileSource>>,
    limits: ProtocolLimits,
    progress_tx: Option<mpsc::Sender<TransferProgressEvent>>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<SendSummary, TransferError> {
    if sources.is_empty() {
        return Err(TransferError::EmptyOffer);
    }
    if sources.len() > limits.max_files_per_offer {
        return Err(TransferError::TooManyFiles {
            count: sources.len(),
            max: limits.max_files_per_offer,
        });
    }

    let chunk_size = limits.chunk_size.max(4096);
    let mut files = Vec::with_capacity(sources.len());
    let mut seen_names = HashSet::with_capacity(sources.len());

    for source in &sources {
        if *cancel_rx.borrow() {
            return Err(TransferError::Cancelled);
        }
        let name = extract_safe_filename(Path::new(source.name()), limits.max_filename_bytes)?;
        if !seen_names.insert(name.to_ascii_lowercase()) {
            return Err(TransferError::DuplicateFilename);
        }
        let declared_size = source.size();
        let src_clone = Arc::clone(source);
        let (actual_size, digest) =
            tokio::task::spawn_blocking(move || -> Result<(u64, [u8; 32]), TransferError> {
                src_clone.reset()?;
                let mut hasher = blake3::Hasher::new();
                let mut total = 0u64;
                loop {
                    let chunk = src_clone.read_chunk(chunk_size)?;
                    if chunk.is_empty() {
                        break;
                    }
                    hasher.update(&chunk);
                    total = total.saturating_add(chunk.len() as u64);
                }
                Ok((total, *hasher.finalize().as_bytes()))
            })
            .await
            .map_err(|err| TransferError::StreamIo(err.to_string()))??;
        if actual_size != declared_size {
            return Err(TransferError::UnexpectedFileSize {
                expected: declared_size,
                actual: actual_size,
            });
        }
        files.push(FileMetadata {
            name,
            size: actual_size,
            blake3_hash: Some(digest),
        });
    }

    validate_transfer_offer(&files, &limits)?;
    let transfer_id = TransferId::generate()?;
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();

    let (mut ctrl_send, mut ctrl_recv) = conn
        .open_bi()
        .await
        .map_err(|err| TransferError::StreamIo(err.to_string()))?;

    write_control_message(
        &mut ctrl_send,
        &ControlMessage::TransferOffer {
            transfer_id,
            files: files.clone(),
        },
        limits.max_control_message_bytes,
    )
    .await?;

    let resume_offsets =
        match read_control_message(&mut ctrl_recv, limits.max_control_message_bytes).await? {
            Some(ControlMessage::OfferResponse {
                transfer_id: resp_id,
                accept,
                reason,
                resume_offsets,
            }) if resp_id == transfer_id => {
                if !accept {
                    return Err(TransferError::Rejected { reason });
                }
                if resume_offsets.is_empty() {
                    vec![0u64; files.len()]
                } else if resume_offsets.len() != files.len() {
                    return Err(TransferError::InvalidFrame(
                        "resume_offsets length mismatch".into(),
                    ));
                } else {
                    for (idx, (&offset, meta)) in resume_offsets.iter().zip(&files).enumerate() {
                        if offset > meta.size {
                            return Err(TransferError::InvalidResumeOffset {
                                file_index: idx,
                                offset,
                                size: meta.size,
                            });
                        }
                    }
                    resume_offsets
                }
            }
            Some(ControlMessage::TransferAbort {
                transfer_id: abort_id,
                reason,
            }) if abort_id == transfer_id => return Err(TransferError::Aborted { reason }),
            Some(_) => return Err(TransferError::UnexpectedMessage),
            None => return Err(TransferError::StreamClosed),
        };

    let mut total_bytes_sent = 0u64;
    let mut resumed_bytes_skipped = 0u64;
    let mut last_progress = Instant::now() - PROGRESS_MIN_INTERVAL;

    for (idx, (source, meta)) in sources.iter().zip(&files).enumerate() {
        let offset = resume_offsets[idx];
        resumed_bytes_skipped = resumed_bytes_skipped.saturating_add(offset);
        if offset == meta.size {
            continue;
        }
        if *cancel_rx.borrow() {
            let _ = send_abort(
                &mut ctrl_send,
                transfer_id,
                "cancelled by sender",
                limits.max_control_message_bytes,
            )
            .await;
            return Err(TransferError::Cancelled);
        }

        let mut uni = conn
            .open_uni()
            .await
            .map_err(|err| TransferError::StreamIo(err.to_string()))?;
        write_data_header(
            &mut uni,
            &DataStreamHeader {
                transfer_id,
                file_index: u32::try_from(idx)
                    .map_err(|_| TransferError::InvalidHeader("file index overflow".into()))?,
                offset,
            },
        )
        .await?;

        let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(IO_PIPELINE_DEPTH);
        let src_clone = Arc::clone(source);
        let reader_task = tokio::task::spawn_blocking(move || -> Result<(), TransferError> {
            src_clone.reset()?;
            let mut remaining_skip = offset;
            while remaining_skip > 0 {
                let to_read = (remaining_skip as usize).min(chunk_size);
                let skipped = src_clone.read_chunk(to_read)?;
                if skipped.is_empty() {
                    return Err(TransferError::UnexpectedFileSize {
                        expected: offset,
                        actual: offset - remaining_skip,
                    });
                }
                remaining_skip -= skipped.len() as u64;
            }
            loop {
                let chunk = src_clone.read_chunk(chunk_size)?;
                if chunk.is_empty() {
                    break;
                }
                if chunk_tx.blocking_send(chunk).is_err() {
                    break;
                }
            }
            Ok(())
        });

        let mut file_bytes = offset;
        while let Some(chunk) = chunk_rx.recv().await {
            if *cancel_rx.borrow() {
                drop(chunk_rx);
                let _ = reader_task.await;
                let _ = uni.reset(ERR_CODE_TRANSFER_ABORT.into());
                let _ = send_abort(
                    &mut ctrl_send,
                    transfer_id,
                    "cancelled by sender",
                    limits.max_control_message_bytes,
                )
                .await;
                return Err(TransferError::Cancelled);
            }
            let chunk_len = chunk.len() as u64;
            uni.write_all(&chunk)
                .await
                .map_err(|err| TransferError::StreamIo(err.to_string()))?;
            file_bytes = file_bytes.saturating_add(chunk_len);
            total_bytes_sent = total_bytes_sent.saturating_add(chunk_len);
            emit_progress(
                &progress_tx,
                &mut last_progress,
                file_bytes == meta.size,
                TransferProgressEvent {
                    transfer_id,
                    file_index: idx as u32,
                    file_bytes,
                    file_total_bytes: meta.size,
                    total_bytes_transferred: resumed_bytes_skipped.saturating_add(total_bytes_sent),
                    total_bytes,
                },
            );
        }

        reader_task
            .await
            .map_err(|err| TransferError::StreamIo(err.to_string()))??;
        uni.finish()
            .map_err(|err| TransferError::StreamIo(err.to_string()))?;
    }

    match read_control_message(&mut ctrl_recv, limits.max_control_message_bytes).await? {
        Some(ControlMessage::TransferDone {
            transfer_id: done_id,
        }) if done_id == transfer_id => {
            let _ = ctrl_send.finish();
            Ok(SendSummary {
                transfer_id,
                files_sent: files.len(),
                total_bytes_sent,
                resumed_bytes_skipped,
            })
        }
        Some(ControlMessage::TransferAbort {
            transfer_id: abort_id,
            reason,
        }) if abort_id == transfer_id => Err(TransferError::Aborted { reason }),
        Some(_) => Err(TransferError::UnexpectedMessage),
        None => Err(TransferError::StreamClosed),
    }
}

/// Receives incoming file transfers with limit enforcement, confirmation callback,
/// pipelined streaming BLAKE3 verification, resume support, and atomic temp-file rename.
pub struct TransferReceiver {
    dest_dir: PathBuf,
    limits: ProtocolLimits,
    collision_policy: FileCollisionPolicy,
    concurrency: Arc<Semaphore>,
}

impl TransferReceiver {
    pub fn new(
        dest_dir: impl Into<PathBuf>,
        limits: ProtocolLimits,
        collision_policy: FileCollisionPolicy,
    ) -> Self {
        Self {
            dest_dir: dest_dir.into(),
            limits,
            collision_policy,
            concurrency: Arc::new(Semaphore::new(limits.max_concurrent_transfers)),
        }
    }

    /// Accepts and handles a single incoming transfer offer on `conn`.
    pub async fn receive_one<F>(
        &self,
        conn: &Connection,
        peer_id: DeviceId,
        accept_fn: F,
        progress_tx: Option<mpsc::Sender<TransferProgressEvent>>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<TransferSummary, TransferError>
    where
        F: FnOnce(&TransferOfferInfo) -> bool,
    {
        let (ctrl_send, mut ctrl_recv) = conn
            .accept_bi()
            .await
            .map_err(|err| TransferError::StreamIo(err.to_string()))?;

        let (transfer_id, files) =
            match read_control_message(&mut ctrl_recv, self.limits.max_control_message_bytes)
                .await?
            {
                Some(ControlMessage::TransferOffer { transfer_id, files }) => (transfer_id, files),
                Some(_) => return Err(TransferError::UnexpectedMessage),
                None => return Err(TransferError::StreamClosed),
            };

        self.receive_from_offer(
            conn,
            ctrl_send,
            ctrl_recv,
            peer_id,
            transfer_id,
            files,
            accept_fn,
            progress_tx,
            cancel_rx,
        )
        .await
    }

    /// Handles an incoming transfer offer whose initial `TransferOffer` frame has already been read.
    #[allow(clippy::too_many_arguments)]
    pub async fn receive_from_offer<F>(
        &self,
        conn: &Connection,
        ctrl_send: SendStream,
        ctrl_recv: RecvStream,
        peer_id: DeviceId,
        transfer_id: TransferId,
        files: Vec<FileMetadata>,
        accept_fn: F,
        progress_tx: Option<mpsc::Sender<TransferProgressEvent>>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<TransferSummary, TransferError>
    where
        F: FnOnce(&TransferOfferInfo) -> bool,
    {
        self.receive_from_offer_async(
            conn,
            ctrl_send,
            ctrl_recv,
            peer_id,
            transfer_id,
            files,
            move |info| {
                let accepted = accept_fn(info);
                async move { accepted }
            },
            progress_tx,
            cancel_rx,
        )
        .await
    }

    /// Handles an incoming transfer offer whose initial `TransferOffer` frame has already been
    /// read, allowing the confirmation callback to await an async decision (e.g. UI or tray prompt).
    #[allow(clippy::too_many_arguments)]
    pub async fn receive_from_offer_async<F, Fut>(
        &self,
        conn: &Connection,
        mut ctrl_send: SendStream,
        _ctrl_recv: RecvStream,
        peer_id: DeviceId,
        transfer_id: TransferId,
        files: Vec<FileMetadata>,
        accept_fn: F,
        progress_tx: Option<mpsc::Sender<TransferProgressEvent>>,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<TransferSummary, TransferError>
    where
        F: FnOnce(&TransferOfferInfo) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let _permit = match self.concurrency.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let reason = format!(
                    "too many concurrent transfers (max {})",
                    self.limits.max_concurrent_transfers
                );
                let _ = write_control_message(
                    &mut ctrl_send,
                    &ControlMessage::OfferResponse {
                        transfer_id,
                        accept: false,
                        reason: Some(reason),
                        resume_offsets: Vec::new(),
                    },
                    self.limits.max_control_message_bytes,
                )
                .await;
                let _ = ctrl_send.finish();
                return Err(TransferError::TooManyConcurrentTransfers {
                    max: self.limits.max_concurrent_transfers,
                });
            }
        };

        if let Err(err) = validate_transfer_offer(&files, &self.limits) {
            let _ = write_control_message(
                &mut ctrl_send,
                &ControlMessage::OfferResponse {
                    transfer_id,
                    accept: false,
                    reason: Some(err.to_string()),
                    resume_offsets: Vec::new(),
                },
                self.limits.max_control_message_bytes,
            )
            .await;
            let _ = ctrl_send.finish();
            return Err(err);
        }

        let offer_info = TransferOfferInfo {
            transfer_id,
            peer_id,
            files: files.clone(),
        };
        if !accept_fn(&offer_info).await {
            let _ = write_control_message(
                &mut ctrl_send,
                &ControlMessage::OfferResponse {
                    transfer_id,
                    accept: false,
                    reason: Some("rejected by receiver".into()),
                    resume_offsets: Vec::new(),
                },
                self.limits.max_control_message_bytes,
            )
            .await;
            let _ = ctrl_send.finish();
            return Err(TransferError::Rejected {
                reason: Some("rejected by receiver".into()),
            });
        }

        fs::create_dir_all(&self.dest_dir).await?;

        let mut part_paths = Vec::with_capacity(files.len());
        let mut resume_offsets = Vec::with_capacity(files.len());
        for meta in &files {
            let part = resume_part_path(
                &self.dest_dir,
                &peer_id,
                &meta.name,
                meta.size,
                meta.blake3_hash.as_ref(),
            );
            let offset = compute_resume_offset(&part, meta).await?;
            part_paths.push(part);
            resume_offsets.push(offset);
        }

        write_control_message(
            &mut ctrl_send,
            &ControlMessage::OfferResponse {
                transfer_id,
                accept: true,
                reason: None,
                resume_offsets: resume_offsets.clone(),
            },
            self.limits.max_control_message_bytes,
        )
        .await?;

        let total_bytes: u64 = files.iter().map(|f| f.size).sum();
        let chunk_size = self.limits.chunk_size.max(4096);
        let mut total_bytes_transferred: u64 = resume_offsets.iter().sum();
        let mut received_files = Vec::with_capacity(files.len());
        let mut last_progress = Instant::now() - PROGRESS_MIN_INTERVAL;

        for (idx, (meta, (part_path, &offset))) in files
            .iter()
            .zip(part_paths.iter().zip(&resume_offsets))
            .enumerate()
        {
            let actual_hash = if offset == meta.size {
                if offset == 0 {
                    // Create an empty part file so atomic rename works identically.
                    let f = fs::File::create(part_path).await?;
                    f.sync_all().await?;
                }
                let (_, hash) = hash_file_streaming(part_path).await?;
                hash
            } else {
                let mut uni = match accept_uni_cancellable(conn, &mut cancel_rx).await {
                    Ok(stream) => stream,
                    Err(TransferError::Cancelled) => {
                        let _ = send_abort(
                            &mut ctrl_send,
                            transfer_id,
                            "cancelled by receiver",
                            self.limits.max_control_message_bytes,
                        )
                        .await;
                        return Err(TransferError::Cancelled);
                    }
                    Err(err) => return Err(err),
                };

                let header = read_data_header(&mut uni).await?;
                if header.transfer_id != transfer_id {
                    let _ = uni.stop(ERR_CODE_TRANSFER_ABORT.into());
                    let _ = send_abort(
                        &mut ctrl_send,
                        transfer_id,
                        "transfer id mismatch",
                        self.limits.max_control_message_bytes,
                    )
                    .await;
                    return Err(TransferError::InvalidHeader("transfer id mismatch".into()));
                }
                if header.file_index != idx as u32 {
                    let _ = uni.stop(ERR_CODE_TRANSFER_ABORT.into());
                    let _ = send_abort(
                        &mut ctrl_send,
                        transfer_id,
                        "file index mismatch",
                        self.limits.max_control_message_bytes,
                    )
                    .await;
                    return Err(TransferError::InvalidHeader("file index mismatch".into()));
                }
                if header.offset != offset {
                    let _ = uni.stop(ERR_CODE_TRANSFER_ABORT.into());
                    let _ = send_abort(
                        &mut ctrl_send,
                        transfer_id,
                        "resume offset mismatch",
                        self.limits.max_control_message_bytes,
                    )
                    .await;
                    return Err(TransferError::InvalidResumeOffset {
                        file_index: idx,
                        offset: header.offset,
                        size: meta.size,
                    });
                }

                receive_file_stream(
                    &mut uni,
                    part_path,
                    meta,
                    idx,
                    transfer_id,
                    offset,
                    chunk_size,
                    total_bytes,
                    &mut total_bytes_transferred,
                    &progress_tx,
                    &mut last_progress,
                    &mut cancel_rx,
                    &mut ctrl_send,
                    self.limits.max_control_message_bytes,
                )
                .await?
            };

            if let Some(expected) = meta.blake3_hash
                && actual_hash != expected
            {
                let _ = fs::remove_file(part_path).await;
                let _ = send_abort(
                    &mut ctrl_send,
                    transfer_id,
                    "hash mismatch",
                    self.limits.max_control_message_bytes,
                )
                .await;
                return Err(TransferError::HashMismatch { file_index: idx });
            }

            let final_path =
                resolve_destination_path(&self.dest_dir, &meta.name, self.collision_policy)?;
            fs::rename(part_path, &final_path).await?;

            received_files.push(ReceivedFile {
                name: meta.name.clone(),
                path: final_path,
                size: meta.size,
                blake3_hash: actual_hash,
                resumed_from: offset,
            });
        }

        write_control_message(
            &mut ctrl_send,
            &ControlMessage::TransferDone { transfer_id },
            self.limits.max_control_message_bytes,
        )
        .await?;
        let _ = ctrl_send.finish();

        tracing::info!(
            transfer = %transfer_id,
            files = received_files.len(),
            total_bytes = total_bytes_transferred,
            "transfer received and verified"
        );
        Ok(TransferSummary {
            transfer_id,
            files: received_files,
            total_bytes_transferred,
        })
    }
}

async fn compute_resume_offset(
    part_path: &Path,
    meta: &FileMetadata,
) -> Result<u64, TransferError> {
    let metadata = match fs::metadata(part_path).await {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(TransferError::Io(err)),
    };
    let len = metadata.len();
    if len == 0 {
        return Ok(0);
    }
    if len > meta.size {
        let _ = fs::remove_file(part_path).await;
        return Ok(0);
    }
    if len == meta.size {
        if let Some(expected) = meta.blake3_hash {
            let (_, actual) = hash_file_streaming(part_path).await?;
            if actual == expected {
                return Ok(len);
            }
            let _ = fs::remove_file(part_path).await;
            return Ok(0);
        }
        return Ok(0);
    }
    Ok(len)
}

async fn accept_uni_cancellable(
    conn: &Connection,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<RecvStream, TransferError> {
    tokio::select! {
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                return Err(TransferError::Cancelled);
            }
            conn.accept_uni().await.map_err(|err| TransferError::StreamIo(err.to_string()))
        }
        res = conn.accept_uni() => {
            res.map_err(|err| TransferError::StreamIo(err.to_string()))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn receive_file_stream(
    uni: &mut RecvStream,
    part_path: &Path,
    meta: &FileMetadata,
    file_index: usize,
    transfer_id: TransferId,
    offset: u64,
    chunk_size: usize,
    total_bytes: u64,
    total_bytes_transferred: &mut u64,
    progress_tx: &Option<mpsc::Sender<TransferProgressEvent>>,
    last_progress: &mut Instant,
    cancel_rx: &mut watch::Receiver<bool>,
    ctrl_send: &mut SendStream,
    max_ctrl_bytes: usize,
) -> Result<[u8; 32], TransferError> {
    let (writer_tx, mut writer_rx) = mpsc::channel::<Vec<u8>>(IO_PIPELINE_DEPTH);
    let should_sync = Arc::new(AtomicBool::new(false));
    let writer_sync = Arc::clone(&should_sync);
    let writer_path = part_path.to_path_buf();
    let expected_size = meta.size;

    let writer_task = tokio::task::spawn_blocking(move || -> Result<[u8; 32], TransferError> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&writer_path)?;

        let mut hasher = blake3::Hasher::new();
        if offset > 0 {
            file.seek(SeekFrom::Start(0))?;
            let mut prefix_buf = vec![0u8; chunk_size];
            let mut remaining = offset;
            while remaining > 0 {
                let to_read = prefix_buf.len().min(remaining as usize);
                let n = file.read(&mut prefix_buf[..to_read])?;
                if n == 0 {
                    return Err(TransferError::InvalidResumeOffset {
                        file_index,
                        offset,
                        size: expected_size,
                    });
                }
                hasher.update(&prefix_buf[..n]);
                remaining -= n as u64;
            }
            file.set_len(offset)?;
            file.seek(SeekFrom::Start(offset))?;
        } else {
            file.set_len(0)?;
        }

        let mut writer = BufWriter::with_capacity(chunk_size, file);
        while let Some(chunk) = writer_rx.blocking_recv() {
            hasher.update(&chunk);
            writer.write_all(&chunk)?;
        }
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|err| TransferError::Io(err.into_error()))?;
        if writer_sync.load(Ordering::Acquire) {
            file.sync_all()?;
        }
        // Explicitly close handle before caller renames the `.part` file (required on Windows).
        drop(file);
        Ok(*hasher.finalize().as_bytes())
    });

    let mut read_buf = vec![0u8; chunk_size];
    let mut staging = Vec::with_capacity(chunk_size);
    let mut written = offset;

    let stream_err: Option<TransferError> = loop {
        if *cancel_rx.borrow() {
            let _ = uni.stop(ERR_CODE_TRANSFER_ABORT.into());
            break Some(TransferError::Cancelled);
        }

        let maybe_n = tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_ok() && *cancel_rx.borrow() {
                    let _ = uni.stop(ERR_CODE_TRANSFER_ABORT.into());
                    break Some(TransferError::Cancelled);
                }
                continue;
            }
            res = uni.read(&mut read_buf) => match res {
                Ok(n) => n,
                Err(err) => break Some(TransferError::StreamIo(err.to_string())),
            },
        };

        let Some(n) = maybe_n else {
            break None;
        };

        let next_written = written.saturating_add(n as u64);
        if next_written > meta.size {
            let _ = uni.stop(ERR_CODE_TRANSFER_ABORT.into());
            break Some(TransferError::UnexpectedFileSize {
                expected: meta.size,
                actual: next_written,
            });
        }

        staging.extend_from_slice(&read_buf[..n]);
        written = next_written;
        *total_bytes_transferred = total_bytes_transferred.saturating_add(n as u64);

        if staging.len() >= chunk_size {
            let full_chunk = std::mem::replace(&mut staging, Vec::with_capacity(chunk_size));
            if writer_tx.send(full_chunk).await.is_err() {
                break Some(TransferError::StreamClosed);
            }
        }

        emit_progress(
            progress_tx,
            last_progress,
            written == meta.size,
            TransferProgressEvent {
                transfer_id,
                file_index: file_index as u32,
                file_bytes: written,
                file_total_bytes: meta.size,
                total_bytes_transferred: *total_bytes_transferred,
                total_bytes,
            },
        );
    };

    if !staging.is_empty() {
        let _ = writer_tx.send(staging).await;
    }

    if let Some(err) = stream_err {
        drop(writer_tx);
        let _ = writer_task.await;
        let reason = match &err {
            TransferError::Cancelled => "cancelled by receiver",
            TransferError::UnexpectedFileSize { .. } => "file exceeded offered size",
            _ => "receive stream error",
        };
        let _ = send_abort(ctrl_send, transfer_id, reason, max_ctrl_bytes).await;
        return Err(err);
    }

    if written != meta.size {
        drop(writer_tx);
        let _ = writer_task.await;
        let _ = send_abort(
            ctrl_send,
            transfer_id,
            "stream ended before offered size",
            max_ctrl_bytes,
        )
        .await;
        return Err(TransferError::UnexpectedFileSize {
            expected: meta.size,
            actual: written,
        });
    }

    should_sync.store(true, Ordering::Release);
    drop(writer_tx);
    writer_task
        .await
        .map_err(|err| TransferError::StreamIo(err.to_string()))?
}

fn resolve_destination_path(
    dest_dir: &Path,
    name: &str,
    policy: FileCollisionPolicy,
) -> Result<PathBuf, TransferError> {
    let candidate = dest_dir.join(name);
    if !candidate.exists() || policy == FileCollisionPolicy::Overwrite {
        return Ok(candidate);
    }
    if policy == FileCollisionPolicy::Reject {
        return Err(TransferError::Rejected {
            reason: Some("destination file already exists".into()),
        });
    }

    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    for counter in 1..=10_000u32 {
        let renamed = match ext {
            Some(e) => format!("{stem} ({counter}).{e}"),
            None => format!("{stem} ({counter})"),
        };
        let next = dest_dir.join(renamed);
        if !next.exists() {
            return Ok(next);
        }
    }
    Err(TransferError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate non-colliding filename",
    )))
}

fn emit_progress(
    progress_tx: &Option<mpsc::Sender<TransferProgressEvent>>,
    last_progress: &mut Instant,
    force: bool,
    event: TransferProgressEvent,
) {
    let Some(tx) = progress_tx else {
        return;
    };
    let now = Instant::now();
    if force || now.duration_since(*last_progress) >= PROGRESS_MIN_INTERVAL {
        *last_progress = now;
        let _ = tx.try_send(event);
    }
}

async fn send_abort(
    ctrl_send: &mut SendStream,
    transfer_id: TransferId,
    reason: &str,
    max_bytes: usize,
) -> Result<(), TransferError> {
    let res = write_control_message(
        ctrl_send,
        &ControlMessage::TransferAbort {
            transfer_id,
            reason: reason.to_owned(),
        },
        max_bytes,
    )
    .await;
    let _ = ctrl_send.finish();
    res
}

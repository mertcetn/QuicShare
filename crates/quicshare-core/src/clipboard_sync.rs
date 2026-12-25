use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use iroh::endpoint::Connection;
use tokio::sync::broadcast;

use crate::clipboard::{
    ClipboardBackend, ClipboardContent, ClipboardRead, ClipboardSettings, ClipboardSettingsStore,
};
use crate::error::ClipboardError;
use crate::identity::DeviceId;
use crate::protocol::{ClipboardPayload, ControlMessage, ProtocolLimits, write_control_message};
use crate::store::PairedDeviceStore;
use crate::transfer::{cancel_channel, send_files};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Lifecycle events emitted by `ClipboardSyncEngine` (never containing clipboard contents).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardSyncEvent {
    Broadcasted {
        seq: u64,
        mime: String,
        byte_len: usize,
        peer_count: usize,
    },
    AppliedRemote {
        from_peer: DeviceId,
        origin_device_id: DeviceId,
        seq: u64,
        mime: String,
        byte_len: usize,
    },
    SkippedConcealed,
    OversizedOfferedAsTransfer {
        seq: u64,
        mime: String,
        byte_len: usize,
        peer_count: usize,
    },
    Ignored {
        reason: &'static str,
    },
}

#[derive(Default)]
struct SyncLoopState {
    next_seq: u64,
    last_applied_hash: Option<[u8; 32]>,
    seen_origins: HashMap<DeviceId, u64>,
}

/// Sends a single `ControlMessage::ClipboardUpdate` frame on a new bidirectional QUIC stream.
pub async fn send_clipboard_update(
    conn: &Connection,
    msg: &ControlMessage,
    max_ctrl_bytes: usize,
) -> Result<(), ClipboardError> {
    let (mut send, _recv) = conn
        .open_bi()
        .await
        .map_err(|err| ClipboardError::Unavailable(err.to_string()))?;
    write_control_message(&mut send, msg, max_ctrl_bytes).await?;
    send.finish()
        .map_err(|err| ClipboardError::Unavailable(err.to_string()))?;
    Ok(())
}

/// Coordinates privacy-respecting, loop-free clipboard synchronization across paired devices.
pub struct ClipboardSyncEngine<B, S, P> {
    local_device_id: DeviceId,
    backend: Arc<B>,
    device_store: Arc<S>,
    settings_store: Arc<P>,
    limits: ProtocolLimits,
    state: Mutex<SyncLoopState>,
    events_tx: broadcast::Sender<ClipboardSyncEvent>,
}

impl<B, S, P> ClipboardSyncEngine<B, S, P>
where
    B: ClipboardBackend + 'static,
    S: PairedDeviceStore + Send + Sync + 'static,
    P: ClipboardSettingsStore + Send + Sync + 'static,
{
    pub fn new(
        local_device_id: DeviceId,
        backend: Arc<B>,
        device_store: Arc<S>,
        settings_store: Arc<P>,
        limits: ProtocolLimits,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            local_device_id,
            backend,
            device_store,
            settings_store,
            limits,
            state: Mutex::new(SyncLoopState {
                next_seq: 1,
                last_applied_hash: None,
                seen_origins: HashMap::new(),
            }),
            events_tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ClipboardSyncEvent> {
        self.events_tx.subscribe()
    }

    pub fn settings(&self) -> Result<ClipboardSettings, ClipboardError> {
        self.settings_store.load()
    }

    pub fn set_global_paused(&self, paused: bool) -> Result<(), ClipboardError> {
        let mut settings = self.settings_store.load()?;
        settings.global_paused = paused;
        self.settings_store.save(&settings)
    }

    pub fn set_device_enabled(
        &self,
        peer_id: &DeviceId,
        enabled: bool,
    ) -> Result<bool, ClipboardError> {
        Ok(self.device_store.set_clipboard_sync(peer_id, enabled)?)
    }

    /// Reads the local clipboard after a change notification and broadcasts it to
    /// clipboard-enabled paired peers (or offers it as a file transfer if oversized).
    pub async fn on_local_change(
        &self,
        peers: &[(DeviceId, Connection)],
    ) -> Result<(), ClipboardError> {
        let settings = self.settings_store.load()?;
        if settings.global_paused {
            let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                reason: "global_paused",
            });
            return Ok(());
        }

        let content = match self.backend.read()? {
            ClipboardRead::Empty => return Ok(()),
            ClipboardRead::Concealed => {
                tracing::debug!("skipping concealed/sensitive clipboard content");
                let _ = self.events_tx.send(ClipboardSyncEvent::SkippedConcealed);
                return Ok(());
            }
            ClipboardRead::Content(c) => c,
        };

        let hash = content.content_hash();
        let seq = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if state.last_applied_hash == Some(hash) {
                let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                    reason: "self_write_echo",
                });
                return Ok(());
            }
            let seq = state.next_seq;
            state.next_seq = state.next_seq.saturating_add(1);
            state.last_applied_hash = Some(hash);
            seq
        };

        let mut targets = Vec::new();
        for (peer_id, conn) in peers {
            if self
                .device_store
                .get(peer_id)?
                .is_some_and(|d| d.clipboard_sync)
            {
                targets.push((*peer_id, conn.clone()));
            }
        }
        if targets.is_empty() {
            return Ok(());
        }

        let byte_len = content.byte_len();
        let mime = content.mime().to_owned();

        if byte_len <= settings.max_inline_bytes {
            let msg = ControlMessage::ClipboardUpdate {
                seq,
                origin_device_id: self.local_device_id,
                mime: mime.clone(),
                payload: ClipboardPayload::Inline(content.as_bytes().to_vec()),
            };
            let mut sent_count = 0usize;
            for (peer_id, conn) in &targets {
                match send_clipboard_update(conn, &msg, self.limits.max_control_message_bytes).await
                {
                    Ok(()) => sent_count += 1,
                    Err(err) => {
                        tracing::debug!(peer = %peer_id.short_id(), error = %err, "clipboard send failed");
                    }
                }
            }
            tracing::debug!(seq, mime = %mime, byte_len, peer_count = sent_count, "broadcasted clipboard update");
            let _ = self.events_tx.send(ClipboardSyncEvent::Broadcasted {
                seq,
                mime,
                byte_len,
                peer_count: sent_count,
            });
            return Ok(());
        }

        // Oversized content is offered as a normal file transfer instead of inline control frame.
        let temp_dir = tempfile::tempdir()?;
        let filename = content.suggested_filename(seq);
        let temp_path = temp_dir.path().join(&filename);
        tokio::fs::write(&temp_path, content.as_bytes()).await?;

        let mut offered_count = 0usize;
        for (peer_id, conn) in &targets {
            match send_files(
                conn,
                std::slice::from_ref(&temp_path),
                self.limits,
                None,
                cancel_channel().1,
            )
            .await
            {
                Ok(_) => offered_count += 1,
                Err(err) => {
                    tracing::debug!(peer = %peer_id.short_id(), error = %err, "oversized clipboard transfer offer failed");
                }
            }
        }
        tracing::debug!(seq, mime = %mime, byte_len, peer_count = offered_count, "offered oversized clipboard content as transfer");
        let _ = self
            .events_tx
            .send(ClipboardSyncEvent::OversizedOfferedAsTransfer {
                seq,
                mime,
                byte_len,
                peer_count: offered_count,
            });
        Ok(())
    }

    /// Validates and applies an incoming `ClipboardUpdate` while preventing echo loops.
    /// Returns `Ok(true)` if the update was written to the local clipboard.
    pub fn handle_incoming_update(
        &self,
        from_peer: DeviceId,
        seq: u64,
        origin_device_id: DeviceId,
        mime: &str,
        payload: ClipboardPayload,
    ) -> Result<bool, ClipboardError> {
        let settings = self.settings_store.load()?;
        if settings.global_paused {
            let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                reason: "global_paused",
            });
            return Ok(false);
        }

        if !self
            .device_store
            .get(&from_peer)?
            .is_some_and(|d| d.clipboard_sync)
        {
            let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                reason: "device_disabled",
            });
            return Ok(false);
        }

        if origin_device_id == self.local_device_id {
            let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                reason: "own_origin",
            });
            return Ok(false);
        }

        let bytes = match payload {
            ClipboardPayload::Inline(b) => b,
            ClipboardPayload::BlobRef(_) => {
                let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                    reason: "blob_ref_unsupported",
                });
                return Ok(false);
            }
        };

        if bytes.len() > settings.max_inline_bytes {
            return Err(ClipboardError::PayloadTooLarge {
                size: bytes.len(),
                max: settings.max_inline_bytes,
            });
        }

        let content = ClipboardContent::from_mime_and_bytes(mime, bytes)?;
        let hash = content.content_hash();
        let byte_len = content.byte_len();
        let canonical_mime = content.mime().to_owned();

        // Record origin sequence and hash BEFORE writing to the OS clipboard so any
        // synchronous echo event fired by `backend.write` is suppressed cleanly.
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if state
                .seen_origins
                .get(&origin_device_id)
                .is_some_and(|&prev| seq <= prev)
            {
                let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                    reason: "stale_seq",
                });
                return Ok(false);
            }
            state.seen_origins.insert(origin_device_id, seq);
            if state.last_applied_hash == Some(hash) {
                let _ = self.events_tx.send(ClipboardSyncEvent::Ignored {
                    reason: "duplicate_hash",
                });
                return Ok(false);
            }
            state.last_applied_hash = Some(hash);
        }

        self.backend.write(&content)?;
        tracing::debug!(
            peer = %from_peer.short_id(),
            origin = %origin_device_id.short_id(),
            seq,
            mime = %canonical_mime,
            byte_len,
            "applied remote clipboard update"
        );
        let _ = self.events_tx.send(ClipboardSyncEvent::AppliedRemote {
            from_peer,
            origin_device_id,
            seq,
            mime: canonical_mime,
            byte_len,
        });
        Ok(true)
    }
}

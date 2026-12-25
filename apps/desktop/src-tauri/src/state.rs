use std::net::{IpAddr, UdpSocket};

use serde::{Deserialize, Serialize};

/// Maximum number of completed/failed transfer entries kept in memory.
pub const MAX_TRANSFER_HISTORY: usize = 100;

/// View model representing a paired peer device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceView {
    pub device_id: String,
    pub short_id: String,
    pub device_name: String,
    pub paired_at_unix: u64,
    pub auto_accept: bool,
    pub clipboard_sync: bool,
    pub connected: bool,
    pub discovered: bool,
}

/// View model representing a single file inside a transfer offer or record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntryView {
    pub name: String,
    pub size: u64,
}

/// View model representing an incoming transfer offer awaiting user approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingOfferView {
    pub transfer_id: String,
    pub peer_id: String,
    pub peer_short_id: String,
    pub peer_name: String,
    pub files: Vec<FileEntryView>,
    pub total_bytes: u64,
}

/// View model representing an active or finished file transfer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferView {
    pub transfer_id: String,
    pub direction: String,
    pub peer_id: String,
    pub peer_name: String,
    pub files: Vec<FileEntryView>,
    pub total_bytes: u64,
    pub bytes_transferred: u64,
    pub status: String,
    pub error: Option<String>,
    pub saved_paths: Vec<String>,
}

/// View model describing an active SPAKE2 pairing offer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingOfferView {
    pub active: bool,
    pub code: String,
    pub addresses: Vec<String>,
    pub port: u16,
    pub expires_in_secs: u64,
}

/// Complete snapshot pushed to UI windows and tray menu rebuilds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub app_version: String,
    pub core_version: String,
    pub local_device_id: String,
    pub local_short_id: String,
    pub device_name: String,
    pub listen_addr: String,
    pub data_dir: String,
    pub download_dir: String,
    pub global_clipboard_paused: bool,
    pub autostart_enabled: bool,
    pub last_drop_target: Option<String>,
    pub devices: Vec<DeviceView>,
    pub pending_offers: Vec<PendingOfferView>,
    pub transfers: Vec<TransferView>,
    pub active_pairing: Option<PairingOfferView>,
}

/// Event payload emitted when drag state changes over the drop box window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DragStatePayload {
    pub hovering: bool,
    pub file_count: usize,
}

/// Event payload emitted with feedback after files are dropped on the drop box window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropStatusPayload {
    pub kind: String,
    pub message: String,
}

/// Inserts or updates a transfer entry and enforces `MAX_TRANSFER_HISTORY`.
pub fn upsert_transfer(list: &mut Vec<TransferView>, entry: TransferView) {
    if let Some(existing) = list.iter_mut().find(|t| t.transfer_id == entry.transfer_id) {
        *existing = entry;
    } else {
        list.insert(0, entry);
        if list.len() > MAX_TRANSFER_HISTORY {
            list.truncate(MAX_TRANSFER_HISTORY);
        }
    }
}

/// Formats a byte count using binary IEC units.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Detects the primary outbound LAN IPv4 address without sending any network packets.
pub fn detect_lan_ipv4_addrs(port: u16) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("192.0.2.1:80").is_ok()
        && let Ok(local) = sock.local_addr()
        && let IpAddr::V4(ip) = local.ip()
        && !ip.is_unspecified()
        && !ip.is_loopback()
    {
        out.push(format!("{ip}:{port}"));
    }
    if out.is_empty() {
        out.push(format!("127.0.0.1:{port}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bytes_scales_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");
    }

    #[test]
    fn upsert_transfer_updates_in_place_and_caps_history() {
        let mut list = Vec::new();
        for i in 0..(MAX_TRANSFER_HISTORY + 5) {
            upsert_transfer(
                &mut list,
                TransferView {
                    transfer_id: format!("tx-{i}"),
                    direction: "send".into(),
                    peer_id: "peer".into(),
                    peer_name: "Peer".into(),
                    files: Vec::new(),
                    total_bytes: 10,
                    bytes_transferred: 0,
                    status: "active".into(),
                    error: None,
                    saved_paths: Vec::new(),
                },
            );
        }
        assert_eq!(list.len(), MAX_TRANSFER_HISTORY);
        assert_eq!(
            list[0].transfer_id,
            format!("tx-{}", MAX_TRANSFER_HISTORY + 4)
        );

        let mut updated = list[5].clone();
        updated.status = "completed".into();
        updated.bytes_transferred = 10;
        let id = updated.transfer_id.clone();
        upsert_transfer(&mut list, updated);
        assert_eq!(list.len(), MAX_TRANSFER_HISTORY);
        assert_eq!(
            list.iter()
                .find(|t| t.transfer_id == id)
                .expect("found")
                .status,
            "completed"
        );
    }
}

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;

use crate::error::{DiscoveryError, StoreError};
use crate::identity::DeviceId;
use crate::store::{PairedDevice, PairedDeviceStore};

/// mDNS service type advertised and browsed by QuicShare peers on the LAN.
pub const MDNS_SERVICE_TYPE: &str = "_quicshare._udp.local.";

/// Protocol version advertised in the mDNS TXT record (`v`).
pub const MDNS_PROTOCOL_VERSION: &str = "1";

const MDNS_ID_HASH_DOMAIN: &[u8] = b"quicshare-mdns-v1-device-id-hash";
const MDNS_ID_HASH_BYTES: usize = 16;
const MDNS_ID_HASH_HEX_LEN: usize = MDNS_ID_HASH_BYTES * 2;
const DISCOVERY_CHANNEL_CAPACITY: usize = 64;

/// Computes the privacy-preserving, domain-separated BLAKE3 device ID hash
/// placed in the mDNS TXT record (`id`). Never exposes the device name or raw public key.
pub fn device_id_hash(device_id: &DeviceId) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(MDNS_ID_HASH_DOMAIN);
    hasher.update(device_id.as_bytes());
    let digest = hasher.finalize();

    let mut hex = String::with_capacity(MDNS_ID_HASH_HEX_LEN);
    for byte in &digest.as_bytes()[..MDNS_ID_HASH_BYTES] {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Validates that `candidate` is a 32-character ASCII hex device ID hash.
pub fn is_valid_device_id_hash(candidate: &str) -> bool {
    candidate.len() == MDNS_ID_HASH_HEX_LEN && candidate.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Looks up a paired device whose `device_id_hash` matches `discovered_hash`.
pub fn resolve_paired_peer(
    store: &impl PairedDeviceStore,
    discovered_hash: &str,
) -> Result<Option<PairedDevice>, StoreError> {
    if !is_valid_device_id_hash(discovered_hash) {
        return Ok(None);
    }
    let normalized = discovered_hash.to_ascii_lowercase();
    for device in store.list()? {
        if device_id_hash(&device.device_id) == normalized {
            return Ok(Some(device));
        }
    }
    Ok(None)
}

/// A discovered peer reported by mDNS before matching against the local paired-device store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub device_id_hash: String,
    pub addresses: Vec<SocketAddr>,
    pub instance_fullname: String,
}

/// Events produced by `MdnsDiscovery::browse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryEvent {
    PeerDiscovered(DiscoveredPeer),
    PeerRemoved { instance_fullname: String },
}

/// Pure parser validating TXT records and filtering unusable addresses or self-advertisements.
pub fn parse_discovered_service(
    instance_fullname: &str,
    version: Option<&str>,
    id_hash: Option<&str>,
    ips: &[IpAddr],
    port: u16,
    self_hash: &str,
) -> Option<DiscoveredPeer> {
    if port == 0 || version != Some(MDNS_PROTOCOL_VERSION) {
        return None;
    }
    let raw_hash = id_hash?;
    if !is_valid_device_id_hash(raw_hash) {
        return None;
    }
    let normalized = raw_hash.to_ascii_lowercase();
    if normalized == self_hash.to_ascii_lowercase() {
        return None;
    }

    let mut addrs = BTreeSet::new();
    for ip in ips {
        if !ip.is_unspecified() {
            addrs.insert(SocketAddr::new(*ip, port));
        }
    }
    if addrs.is_empty() {
        return None;
    }

    Some(DiscoveredPeer {
        device_id_hash: normalized,
        addresses: addrs.into_iter().collect(),
        instance_fullname: instance_fullname.to_owned(),
    })
}

/// Event-driven mDNS advertiser and browser for local-network peer discovery.
pub struct MdnsDiscovery {
    daemon: ServiceDaemon,
}

impl MdnsDiscovery {
    /// Creates an mDNS discovery daemon bound to the standard mDNS port (`5353`).
    pub fn new() -> Result<Self, DiscoveryError> {
        let daemon = ServiceDaemon::new().map_err(|err| DiscoveryError::Mdns(err.to_string()))?;
        Ok(Self { daemon })
    }

    /// Creates an mDNS discovery daemon bound to a custom port (useful for isolated tests).
    pub fn new_with_port(port: u16) -> Result<Self, DiscoveryError> {
        let daemon = ServiceDaemon::new_with_port(port)
            .map_err(|err| DiscoveryError::Mdns(err.to_string()))?;
        Ok(Self { daemon })
    }

    /// Advertises this device on the LAN using an opaque device ID hash in TXT records.
    /// When `ips` is empty, `mdns-sd` automatically tracks host interface addresses.
    pub fn advertise(
        &self,
        device_id: &DeviceId,
        port: u16,
        ips: &[IpAddr],
    ) -> Result<String, DiscoveryError> {
        let hash = device_id_hash(device_id);
        let short_hash = &hash[..16];
        let instance_name = format!("qs-{short_hash}");
        let host_name = format!("qs-{short_hash}.local.");
        let props = [("v", MDNS_PROTOCOL_VERSION), ("id", hash.as_str())];

        let info = if ips.is_empty() {
            ServiceInfo::new(
                MDNS_SERVICE_TYPE,
                &instance_name,
                &host_name,
                "",
                port,
                &props[..],
            )
            .map_err(|err| DiscoveryError::InvalidServiceInfo(err.to_string()))?
            .enable_addr_auto()
        } else {
            ServiceInfo::new(
                MDNS_SERVICE_TYPE,
                &instance_name,
                &host_name,
                ips,
                port,
                &props[..],
            )
            .map_err(|err| DiscoveryError::InvalidServiceInfo(err.to_string()))?
        };

        let fullname = info.get_fullname().to_owned();
        self.daemon
            .register(info)
            .map_err(|err| DiscoveryError::Mdns(err.to_string()))?;
        tracing::info!(port, "advertising QuicShare mDNS service");
        Ok(fullname)
    }

    /// Starts browsing for QuicShare peers using an event-driven async receiver (no polling).
    pub fn browse(
        &self,
        self_device_id: &DeviceId,
    ) -> Result<mpsc::Receiver<DiscoveryEvent>, DiscoveryError> {
        let mdns_rx = self
            .daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|err| DiscoveryError::Mdns(err.to_string()))?;
        let self_hash = device_id_hash(self_device_id);
        let (tx, rx) = mpsc::channel(DISCOVERY_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            while let Ok(event) = mdns_rx.recv_async().await {
                let discovery_event = match event {
                    ServiceEvent::ServiceResolved(resolved) => {
                        let ips: Vec<IpAddr> =
                            resolved.addresses.iter().map(|s| s.to_ip_addr()).collect();
                        let version = resolved.txt_properties.get_property_val_str("v");
                        let id_hash = resolved.txt_properties.get_property_val_str("id");
                        parse_discovered_service(
                            &resolved.fullname,
                            version,
                            id_hash,
                            &ips,
                            resolved.port,
                            &self_hash,
                        )
                        .map(DiscoveryEvent::PeerDiscovered)
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        Some(DiscoveryEvent::PeerRemoved {
                            instance_fullname: fullname,
                        })
                    }
                    _ => None,
                };

                if let Some(ev) = discovery_event
                    && tx.send(ev).await.is_err()
                {
                    break;
                }
            }
        });

        Ok(rx)
    }

    /// Unregisters a previously advertised service instance.
    pub fn unregister(&self, fullname: &str) -> Result<(), DiscoveryError> {
        let receiver = self
            .daemon
            .unregister(fullname)
            .map_err(|err| DiscoveryError::Mdns(err.to_string()))?;
        let _ = receiver.recv();
        Ok(())
    }

    /// Stops browsing/advertising and shuts down the underlying mDNS daemon thread.
    pub fn shutdown(self) -> Result<(), DiscoveryError> {
        let receiver = self
            .daemon
            .shutdown()
            .map_err(|err| DiscoveryError::Mdns(err.to_string()))?;
        let _ = receiver.recv();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::identity::DeviceIdentity;
    use crate::store::MemoryPairedDeviceStore;

    #[test]
    fn device_id_hash_is_deterministic_opaque_and_unique() {
        let a = DeviceIdentity::generate().expect("a").device_id();
        let b = DeviceIdentity::generate().expect("b").device_id();

        let ha1 = device_id_hash(&a);
        let ha2 = device_id_hash(&a);
        let hb = device_id_hash(&b);

        assert_eq!(ha1, ha2);
        assert_ne!(ha1, hb);
        assert!(is_valid_device_id_hash(&ha1));
        assert!(!a.to_hex().contains(&ha1));
        assert!(!ha1.contains(&a.short_id()));
    }

    #[test]
    fn resolve_paired_peer_matches_only_paired_hash() {
        let store = MemoryPairedDeviceStore::new();
        let paired = DeviceIdentity::generate().expect("paired").device_id();
        let stranger = DeviceIdentity::generate().expect("stranger").device_id();

        store
            .add(PairedDevice::new(paired, "Peer", 1).expect("device"))
            .expect("add");

        let hash_paired = device_id_hash(&paired);
        let hash_stranger = device_id_hash(&stranger);

        assert_eq!(
            resolve_paired_peer(&store, &hash_paired.to_uppercase())
                .expect("lookup")
                .expect("found")
                .device_id,
            paired
        );
        assert!(
            resolve_paired_peer(&store, &hash_stranger)
                .expect("lookup")
                .is_none()
        );
        assert!(
            resolve_paired_peer(&store, "not-a-valid-hash")
                .expect("lookup")
                .is_none()
        );
    }

    #[test]
    fn parse_discovered_service_validates_txt_and_filters_self_and_unspecified() {
        let self_id = DeviceIdentity::generate().expect("self").device_id();
        let peer_id = DeviceIdentity::generate().expect("peer").device_id();
        let self_hash = device_id_hash(&self_id);
        let peer_hash = device_id_hash(&peer_id);
        let ips = [
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        ];

        // Wrong version, missing id, malformed id, port 0, self-hash -> ignored.
        assert!(
            parse_discovered_service("x", Some("2"), Some(&peer_hash), &ips, 5000, &self_hash)
                .is_none()
        );
        assert!(parse_discovered_service("x", Some("1"), None, &ips, 5000, &self_hash).is_none());
        assert!(
            parse_discovered_service("x", Some("1"), Some("bad"), &ips, 5000, &self_hash).is_none()
        );
        assert!(
            parse_discovered_service("x", Some("1"), Some(&peer_hash), &ips, 0, &self_hash)
                .is_none()
        );
        assert!(
            parse_discovered_service("x", Some("1"), Some(&self_hash), &ips, 5000, &self_hash)
                .is_none()
        );

        let parsed = parse_discovered_service(
            "qs-test",
            Some("1"),
            Some(&peer_hash),
            &ips,
            5000,
            &self_hash,
        )
        .expect("valid peer");
        assert_eq!(parsed.device_id_hash, peer_hash);
        assert_eq!(
            parsed.addresses,
            vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
                5000
            )]
        );
    }
}

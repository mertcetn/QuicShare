use std::fmt;
use std::net::{SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;

use iroh::endpoint::{
    AfterHandshakeOutcome, BeforeConnectOutcome, Connection, EndpointHooks, QuicTransportConfig,
    VarInt, presets,
};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, PublicKey, RelayMap, RelayMode, RelayUrl, SecretKey,
    TransportAddr,
};

use crate::error::{IdentityError, TransportError};
use crate::identity::{DeviceId, DeviceIdentity};
use crate::store::PairedDeviceStore;

/// ALPN protocol identifier for QuicShare connections.
pub const QUICSHARE_ALPN: &[u8] = b"quicshare/1";

/// Application error code sent when closing a connection from an unpaired peer.
pub const ERR_CODE_UNPAIRED_PEER: u32 = 0x1001;

/// Configuration for binding a local `QuicShareEndpoint`.
///
/// Per ADR 0002, public `iroh` relays and public DNS/Pkarr discovery remain disabled
/// by default. When `relay_url` is set, only that explicit self-hosted `iroh-relay`
/// URL is configured (never public n0 relays).
#[derive(Debug, Clone, Default)]
pub struct TransportConfig {
    pub bind_addr_v4: Option<SocketAddrV4>,
    pub bind_addr_v6: Option<SocketAddrV6>,
    pub relay_url: Option<String>,
}

/// Converts an `iroh::EndpointId` into a validated QuicShare `DeviceId`.
pub fn device_id_from_endpoint_id(id: EndpointId) -> Result<DeviceId, IdentityError> {
    DeviceId::from_bytes(*id.as_bytes())
}

struct PairedPeerHook<S> {
    store: Arc<S>,
}

impl<S> fmt::Debug for PairedPeerHook<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedPeerHook").finish_non_exhaustive()
    }
}

impl<S: PairedDeviceStore + Send + Sync + 'static> EndpointHooks for PairedPeerHook<S> {
    async fn before_connect(
        &self,
        remote_addr: &EndpointAddr,
        _alpn: &[u8],
    ) -> BeforeConnectOutcome {
        let Ok(peer_id) = device_id_from_endpoint_id(remote_addr.id) else {
            return BeforeConnectOutcome::Reject;
        };
        match self.store.contains(&peer_id) {
            Ok(true) => BeforeConnectOutcome::Accept,
            Ok(false) => {
                tracing::warn!(peer = %peer_id.short_id(), "blocked outgoing connect to unpaired peer");
                BeforeConnectOutcome::Reject
            }
            Err(err) => {
                tracing::warn!(error = %err, "store error checking peer allowlist before connect");
                BeforeConnectOutcome::Reject
            }
        }
    }

    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        let Ok(peer_id) = device_id_from_endpoint_id(conn.remote_id()) else {
            return AfterHandshakeOutcome::Reject {
                error_code: ERR_CODE_UNPAIRED_PEER.into(),
                reason: b"invalid peer id".to_vec(),
            };
        };
        match self.store.contains(&peer_id) {
            Ok(true) => AfterHandshakeOutcome::Accept,
            Ok(false) => {
                tracing::warn!(peer = %peer_id.short_id(), "rejected unpaired peer at handshake");
                AfterHandshakeOutcome::Reject {
                    error_code: ERR_CODE_UNPAIRED_PEER.into(),
                    reason: b"unpaired device".to_vec(),
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "store error checking peer allowlist after handshake");
                AfterHandshakeOutcome::Reject {
                    error_code: ERR_CODE_UNPAIRED_PEER.into(),
                    reason: b"allowlist unavailable".to_vec(),
                }
            }
        }
    }
}

/// Authenticated QUIC endpoint built on `iroh` with public relays/discovery disabled
/// and paired-peer allowlist enforcement at handshake time.
pub struct QuicShareEndpoint {
    endpoint: Endpoint,
    device_id: DeviceId,
}

impl QuicShareEndpoint {
    /// Binds an `iroh` endpoint configured with `RelayMode::Disabled`, no public lookup
    /// services, ALPN `quicshare/1`, and the paired-peer handshake allowlist hook.
    pub async fn bind<S: PairedDeviceStore + Send + Sync + 'static>(
        identity: &DeviceIdentity,
        store: Arc<S>,
        config: TransportConfig,
    ) -> Result<Self, TransportError> {
        let secret_bytes = identity.secret_bytes();
        let secret_key = SecretKey::from_bytes(&secret_bytes);

        let quic_config = QuicTransportConfig::builder()
            .stream_receive_window(VarInt::from_u32(16 * 1024 * 1024))
            .receive_window(VarInt::from_u32(32 * 1024 * 1024))
            .send_window(32 * 1024 * 1024)
            .build();

        let mut builder = Endpoint::builder(presets::Minimal)
            .secret_key(secret_key)
            .alpns(vec![QUICSHARE_ALPN.to_vec()])
            .transport_config(quic_config)
            .hooks(PairedPeerHook { store });

        let has_custom_relay = if let Some(raw_relay) = config.relay_url.as_deref() {
            let parsed: RelayUrl = raw_relay
                .trim()
                .parse()
                .map_err(|err| TransportError::Bind(format!("invalid relay URL: {err}")))?;
            builder = builder.relay_mode(RelayMode::Custom(RelayMap::from(parsed)));
            true
        } else {
            false
        };

        if let Some(addr_v4) = config.bind_addr_v4 {
            builder = builder
                .bind_addr(addr_v4)
                .map_err(|err| TransportError::Bind(err.to_string()))?;
        }
        if let Some(addr_v6) = config.bind_addr_v6 {
            builder = builder
                .bind_addr(addr_v6)
                .map_err(|err| TransportError::Bind(err.to_string()))?;
        }

        let endpoint = builder
            .bind()
            .await
            .map_err(|err| TransportError::Bind(err.to_string()))?;
        let device_id = identity.device_id();
        tracing::info!(
            device = %device_id.short_id(),
            sockets = endpoint.bound_sockets().len(),
            custom_relay = has_custom_relay,
            "bound QuicShare transport endpoint"
        );

        Ok(Self {
            endpoint,
            device_id,
        })
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub fn bound_sockets(&self) -> Vec<SocketAddr> {
        self.endpoint.bound_sockets()
    }

    /// Returns a bound UDP port (preferring IPv4 if present).
    pub fn local_port(&self) -> Option<u16> {
        let sockets = self.endpoint.bound_sockets();
        sockets
            .iter()
            .find(|s| s.is_ipv4())
            .or_else(|| sockets.first())
            .map(SocketAddr::port)
    }

    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Builds an `iroh::EndpointAddr` from a `DeviceId` and direct IP socket addresses.
    pub fn peer_endpoint_addr(
        peer_id: &DeviceId,
        addrs: &[SocketAddr],
    ) -> Result<EndpointAddr, TransportError> {
        let pub_key = PublicKey::from_bytes(peer_id.as_bytes())
            .map_err(|_| TransportError::InvalidEndpointKey)?;
        Ok(EndpointAddr::from_parts(
            pub_key,
            addrs.iter().copied().map(TransportAddr::Ip),
        ))
    }

    /// Connects to a paired peer over direct IP addresses using ALPN `quicshare/1`.
    pub async fn connect(
        &self,
        peer_id: &DeviceId,
        addrs: &[SocketAddr],
    ) -> Result<Connection, TransportError> {
        self.connect_with_relay(peer_id, addrs, None).await
    }

    /// Connects to a paired peer using direct IP addresses and/or an explicit self-hosted relay URL.
    pub async fn connect_with_relay(
        &self,
        peer_id: &DeviceId,
        addrs: &[SocketAddr],
        relay_url: Option<&str>,
    ) -> Result<Connection, TransportError> {
        if addrs.is_empty() && relay_url.is_none() {
            return Err(TransportError::NoAddresses);
        }
        let pub_key = PublicKey::from_bytes(peer_id.as_bytes())
            .map_err(|_| TransportError::InvalidEndpointKey)?;
        let mut transport_addrs: Vec<TransportAddr> =
            addrs.iter().copied().map(TransportAddr::Ip).collect();
        if let Some(raw_relay) = relay_url {
            let parsed: RelayUrl = raw_relay
                .trim()
                .parse()
                .map_err(|err| TransportError::Connect(format!("invalid relay URL: {err}")))?;
            transport_addrs.push(TransportAddr::Relay(parsed));
        }
        let addr = EndpointAddr::from_parts(pub_key, transport_addrs);
        self.endpoint
            .connect(addr, QUICSHARE_ALPN)
            .await
            .map_err(|err| TransportError::Connect(err.to_string()))
    }

    /// Waits until the endpoint has established a home relay connection (when relay mode is enabled).
    pub async fn online(&self) {
        self.endpoint.online().await;
    }

    /// Waits for the next incoming connection accepted by the handshake allowlist hook.
    /// Handshake rejections (including unpaired peers) are logged and skipped internally.
    pub async fn accept_connection(&self) -> Result<Option<Connection>, TransportError> {
        loop {
            let Some(incoming) = self.endpoint.accept().await else {
                return Ok(None);
            };
            match incoming.await {
                Ok(conn) => return Ok(Some(conn)),
                Err(err) => {
                    tracing::debug!(error = %err, "incoming connection failed or was rejected");
                }
            }
        }
    }

    /// Closes the endpoint gracefully.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

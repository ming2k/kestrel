// SPDX-License-Identifier: LGPL-2.1-or-later

//! Wireless link (L2) port.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use kestrel_model::{
    Bss, EnterpriseConfig, InterfaceName, MacAddress, ProfileSecrets, ProfileSecurity, Ssid,
};

use crate::ap::ApProvider;
use crate::p2p::P2pProvider;
use crate::{PortError, PortResult, Subscription};

/// What a wireless device can do through this backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub station: bool,
    pub p2p: bool,
    pub access_point: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WlanDevice {
    pub name: InterfaceName,
    pub address: Option<MacAddress>,
    pub capabilities: Capabilities,
    /// Profile security modes this device and backend can enforce without
    /// downgrade.
    pub supported_security: Vec<ProfileSecurity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkStatus {
    Disconnected,
    /// Scanning, authenticating, associating, or handshaking.
    Connecting,
    Connected {
        ssid: Ssid,
        bssid: Option<MacAddress>,
    },
}

/// Resolved 802.1X parameters and PEM certificates handed to the L2 adapter.
#[derive(Clone, PartialEq, Eq)]
pub struct EnterpriseConnect {
    pub config: EnterpriseConfig,
    pub ca_cert_pem: Option<Vec<u8>>,
    pub client_cert_pem: Option<Vec<u8>>,
}

impl fmt::Debug for EnterpriseConnect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnterpriseConnect")
            .field("config", &self.config)
            .field(
                "ca_cert_pem_bytes",
                &self.ca_cert_pem.as_ref().map(Vec::len),
            )
            .field(
                "client_cert_pem_bytes",
                &self.client_cert_pem.as_ref().map(Vec::len),
            )
            .finish()
    }
}

/// A controller-issued token for one association, including its roams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AssociationId(pub u64);

/// One association request. Secrets are redacted in `Debug`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectRequest {
    pub id: AssociationId,
    pub ssid: Ssid,
    pub security: ProfileSecurity,
    pub secrets: ProfileSecrets,
    pub enterprise: Option<EnterpriseConnect>,
    pub hidden: bool,
    pub bssid: Option<MacAddress>,
}

/// A controller-issued token for exactly one full scan or frequency probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScanId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WlanEvent {
    DeviceAdded(WlanDevice),
    DeviceRemoved(InterfaceName),
    Link {
        device: InterfaceName,
        /// Unowned link observations have no ID.
        id: Option<AssociationId>,
        status: LinkStatus,
    },
    /// The backend determined the credentials are wrong.
    AuthFailed {
        device: InterfaceName,
        id: AssociationId,
    },
    /// The backend gave up on an association for another reason. Backends
    /// that retry internally (`wpa_supplicant`) never send this; the
    /// caller's association timeout covers them.
    ConnectFailed {
        device: InterfaceName,
        id: AssociationId,
        error: PortError,
    },
    ScanFinished {
        device: InterfaceName,
        /// Unsolicited results can refresh measurements but cannot complete
        /// a controller request.
        id: Option<ScanId>,
        result: Result<Vec<Bss>, PortError>,
    },
    /// Hardware rfkill state changed (`false` when hard-blocked).
    HardwareEnabled(bool),
}

#[async_trait]
pub trait WlanProvider: Send + Sync + fmt::Debug {
    fn name(&self) -> &'static str;

    fn subscribe(&self) -> Subscription<WlanEvent>;

    async fn devices(&self) -> PortResult<Vec<WlanDevice>>;

    /// Whether wireless hardware is unblocked (no hard rfkill).
    async fn hardware_enabled(&self) -> PortResult<bool> {
        Ok(true)
    }

    /// Starts an active scan of all channels or one frequency (MHz).
    /// Report the supplied ID in [`WlanEvent::ScanFinished`].
    async fn start_scan(
        &self,
        device: &InterfaceName,
        id: ScanId,
        frequency: Option<u32>,
    ) -> PortResult<()>;

    /// Starts associating. The outcome arrives as [`WlanEvent::Link`] or
    /// [`WlanEvent::AuthFailed`]. Any previous Kestrel association on the
    /// device is replaced. Echo the ID in every event for this association,
    /// including link changes after initial success.
    async fn connect(&self, device: &InterfaceName, request: ConnectRequest) -> PortResult<()>;

    /// Leaves the network and removes every backend object Kestrel created
    /// for the device. Idempotent.
    async fn disconnect(&self, device: &InterfaceName) -> PortResult<()>;

    /// Removes everything Kestrel owns on every device: crash recovery at
    /// startup and the last step of shutdown.
    async fn sweep(&self) -> PortResult<()>;

    /// The P2P sub-port, if this backend supports Wi-Fi Direct.
    fn p2p(&self) -> Option<Arc<dyn P2pProvider>> {
        None
    }

    /// The SoftAP sub-port, if this backend supports access-point mode.
    fn ap(&self) -> Option<Arc<dyn ApProvider>> {
        None
    }
}

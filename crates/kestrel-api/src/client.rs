// SPDX-License-Identifier: LGPL-2.1-or-later

//! Typed client for `com.hihusky.Kestrel`.

#![allow(missing_docs)]

use std::collections::{HashMap, HashSet};
use std::fmt;

use zbus::{OwnedObjectPath, OwnedVariant};

use crate::{API_VERSION, BUS_NAME, HotspotSettings, ProfileSettings, ROOT_PATH, SecretBundle};

/// `(ssid, bssid, frequency MHz, signal dBm, security, matching profile path or "/")`.
pub type ScanResult = (String, String, u32, i16, String, OwnedObjectPath);
/// `(address, name, device type, WFD subelements)`.
pub type PeerInfo = (String, String, String, Vec<u8>);

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.Manager",
    default_service = "com.hihusky.Kestrel",
    default_path = "/com/hihusky/Kestrel"
)]
pub trait Manager {
    #[zbus(property)]
    fn version(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn wireless_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn wireless_hardware_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn online_state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn default_device(&self) -> zbus::Result<String>;
    fn list_devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    fn set_wireless_enabled(&self, enabled: bool) -> zbus::Result<()>;
    fn add_profile(
        &self,
        settings: ProfileSettings,
        secrets: SecretBundle,
    ) -> zbus::Result<OwnedObjectPath>;
    fn import_certificate(&self, name: &str, pem: &str) -> zbus::Result<OwnedObjectPath>;
    fn register_agent(&self, path: &zbus::ObjectPath<'_>) -> zbus::Result<()>;
    fn unregister_agent(&self, path: &zbus::ObjectPath<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.Device",
    default_service = "com.hihusky.Kestrel"
)]
pub trait Device {
    #[zbus(property)]
    fn interface(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn hardware_address(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn capabilities(&self) -> zbus::Result<Vec<String>>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn active_profile(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn bssid(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn frequency(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn security(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn scanning(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn scan_generation(&self) -> zbus::Result<u64>;
    #[zbus(property)]
    fn last_scan_time(&self) -> zbus::Result<u64>;
    #[zbus(property)]
    fn scan_failure(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn scan_failure_detail(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn attempt(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn retry_at_ms(&self) -> zbus::Result<u64>;
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn addresses(&self) -> zbus::Result<Vec<String>>;
    #[zbus(property)]
    fn gateways(&self) -> zbus::Result<Vec<String>>;
    #[zbus(property)]
    fn dns(&self) -> zbus::Result<Vec<String>>;
    #[zbus(property)]
    fn l3_phase(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn online_state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn signal(&self) -> zbus::Result<i16>;
    #[zbus(property)]
    fn last_failure(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn last_failure_detail(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn autoconnect_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn profiles_needing_secrets(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    #[zbus(property)]
    fn supported_security(&self) -> zbus::Result<Vec<String>>;
    fn scan(&self) -> zbus::Result<()>;
    fn request_scan(&self) -> zbus::Result<u64>;
    fn get_connection_status(
        &self,
        profile: &zbus::ObjectPath<'_>,
    ) -> zbus::Result<(String, OwnedObjectPath, String, String, bool)>;
    fn connect(&self, profile: &zbus::ObjectPath<'_>) -> zbus::Result<()>;
    fn disconnect(&self) -> zbus::Result<()>;
    fn set_autoconnect(&self, enabled: bool) -> zbus::Result<()>;
    fn get_scan_results(&self) -> zbus::Result<Vec<ScanResult>>;
    #[zbus(signal)]
    fn scan_results_changed(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.P2P",
    default_service = "com.hihusky.Kestrel"
)]
pub trait P2p {
    #[zbus(property)]
    fn finding(&self) -> zbus::Result<bool>;
    fn find(&self, timeout_seconds: u32) -> zbus::Result<()>;
    fn stop_find(&self) -> zbus::Result<()>;
    fn set_wfd_subelements(&self, subelements: &[u8]) -> zbus::Result<()>;
    fn get_peers(&self) -> zbus::Result<Vec<PeerInfo>>;
    fn connect(
        &self,
        peer: &str,
        method: &str,
        pin: &str,
        go_intent: u8,
        persistent: bool,
    ) -> zbus::Result<OwnedObjectPath>;
    /// Starts a group as owner without GO negotiation. `frequency` is in
    /// MHz; 0 lets the backend choose.
    fn start_group(&self, frequency: u32, persistent: bool) -> zbus::Result<OwnedObjectPath>;
    fn connect_persistent(
        &self,
        group: &zbus::ObjectPath<'_>,
        peer: &str,
        frequency: u32,
    ) -> zbus::Result<OwnedObjectPath>;
    fn start_persistent_group(
        &self,
        group: &zbus::ObjectPath<'_>,
        frequency: u32,
    ) -> zbus::Result<OwnedObjectPath>;
    #[zbus(signal)]
    fn peer_found(
        &self,
        address: String,
        name: String,
        device_type: String,
        wfd_subelements: Vec<u8>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    fn peer_lost(&self, address: String) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.Hotspot",
    default_service = "com.hihusky.Kestrel"
)]
pub trait Hotspot {
    #[zbus(property)]
    fn state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn security(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn frequency(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn gateway(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn leases(&self) -> zbus::Result<Vec<(String, String)>>;
    #[zbus(property)]
    fn connected_clients(&self) -> zbus::Result<Vec<String>>;
    #[zbus(property)]
    fn failure(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn failure_detail(&self) -> zbus::Result<String>;
    fn start(&self, settings: HotspotSettings, secret: &str) -> zbus::Result<()>;
    fn stop(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.Certificate",
    default_service = "com.hihusky.Kestrel"
)]
pub trait Certificate {
    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn name(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn fingerprint_sha256(&self) -> zbus::Result<String>;
    fn delete(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.P2pGroup",
    default_service = "com.hihusky.Kestrel"
)]
pub trait P2pGroup {
    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn name(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn role(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn go_address(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn peer(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn last_connected(&self) -> zbus::Result<u64>;
    fn delete(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.Profile",
    default_service = "com.hihusky.Kestrel"
)]
pub trait Profile {
    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn settings(&self) -> zbus::Result<ProfileSettings>;
    #[zbus(property)]
    fn has_secret(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn last_connected(&self) -> zbus::Result<u64>;
    fn update(
        &self,
        settings: ProfileSettings,
        secret_action: &str,
        secrets: SecretBundle,
    ) -> zbus::Result<()>;
    fn delete(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.hihusky.Kestrel.Session",
    default_service = "com.hihusky.Kestrel"
)]
pub trait Session {
    #[zbus(property)]
    fn device(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn peer(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn incoming(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn autonomous(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn role(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn group_interface(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn peer_ip(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn failure(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn failure_detail(&self) -> zbus::Result<String>;
    fn close(&self) -> zbus::Result<()>;
}

type Objects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;

/// Failure to unambiguously resolve a wireless device for an explicit or
/// interactive command.
#[derive(Debug)]
pub enum DeviceResolutionError {
    /// No wireless device (optionally advertising `capability`) is present.
    NoDevices { capability: Option<String> },
    /// Multiple capable devices are present and none was selected explicitly
    /// or via `[wireless].default_device`.
    Ambiguous {
        capability: Option<String>,
        candidates: Vec<String>,
    },
    /// Underlying D-Bus transport or method failure.
    Dbus(zbus::Error),
}

impl fmt::Display for DeviceResolutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDevices {
                capability: Some(cap),
            } => write!(f, "no {cap}-capable wireless devices found"),
            Self::NoDevices { capability: None } => write!(f, "no wireless devices found"),
            Self::Ambiguous {
                capability: Some(cap),
                candidates,
            } => write!(
                f,
                "multiple {cap}-capable wireless devices found ({}); specify one with -d/--device, KESTREL_DEVICE, or [wireless].default_device",
                candidates.join(", ")
            ),
            Self::Ambiguous {
                capability: None,
                candidates,
            } => write!(
                f,
                "multiple wireless devices found ({}); specify one with -d/--device, KESTREL_DEVICE, or [wireless].default_device",
                candidates.join(", ")
            ),
            Self::Dbus(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for DeviceResolutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dbus(error) => Some(error),
            Self::NoDevices { .. } | Self::Ambiguous { .. } => None,
        }
    }
}

impl From<zbus::Error> for DeviceResolutionError {
    fn from(error: zbus::Error) -> Self {
        Self::Dbus(error)
    }
}

fn device_state_rank(
    state: &str,
    online_state: &str,
    hotspot_active: bool,
    has_active_session: bool,
    station_capable: bool,
) -> (u8, u8, bool) {
    let online = match online_state {
        "online" => 3,
        "partial" => 2,
        "unknown" => 1,
        _ => 0,
    };
    let (activity, effective_online) = match state {
        "connected" => (4, online),
        "reconnecting" | "configuring-l3" | "associating" => (3, 0),
        _ if hotspot_active || has_active_session => (2, 0),
        "waiting" => (1, 0),
        _ => (0, 0),
    };
    (activity, effective_online, station_capable)
}

#[derive(Debug)]
struct ManagedDevice {
    interface: String,
    capabilities: Vec<String>,
    state: String,
    online_state: String,
    hotspot_active: bool,
    has_active_session: bool,
}

fn variant_string(props: &HashMap<String, OwnedVariant>, key: &str) -> String {
    props
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| String::try_from(value).ok())
        .unwrap_or_default()
}

fn variant_strings(props: &HashMap<String, OwnedVariant>, key: &str) -> Vec<String> {
    props
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| Vec::<String>::try_from(value).ok())
        .unwrap_or_default()
}

fn variant_path(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| OwnedObjectPath::try_from(value).ok())
        .map(|path| path.as_str().to_owned())
}

fn extract_managed_devices(objects: &Objects) -> Vec<ManagedDevice> {
    let active_session_devices: HashSet<String> = objects
        .values()
        .filter_map(|interfaces| interfaces.get("com.hihusky.Kestrel.Session"))
        .filter(|props| !matches!(variant_string(props, "State").as_str(), "closed" | "failed"))
        .filter_map(|props| variant_path(props, "Device"))
        .collect();

    let mut devices = Vec::new();
    for (path, interfaces) in objects {
        let Some(dev) = interfaces.get("com.hihusky.Kestrel.Device") else {
            continue;
        };
        let interface = variant_string(dev, "Interface");
        if interface.is_empty() {
            continue;
        }
        let hotspot_active = interfaces
            .get("com.hihusky.Kestrel.Hotspot")
            .is_some_and(|hs| {
                matches!(
                    variant_string(hs, "State").as_str(),
                    "starting" | "configuring-l3" | "active"
                )
            });
        let has_active_session = active_session_devices.contains(path.as_str());
        devices.push(ManagedDevice {
            interface,
            capabilities: variant_strings(dev, "Capabilities"),
            state: variant_string(dev, "State"),
            online_state: variant_string(dev, "OnlineState"),
            hotspot_active,
            has_active_session,
        });
    }
    devices.sort_by(|a, b| a.interface.cmp(&b.interface));
    devices
}

impl ManagedDevice {
    fn has_capability(&self, required: Option<&str>) -> bool {
        required.is_none_or(|cap| self.capabilities.iter().any(|item| item == cap))
    }

    fn rank(&self) -> (u8, u8, bool) {
        let station_capable = self.capabilities.iter().any(|item| item == "station");
        device_state_rank(
            &self.state,
            &self.online_state,
            self.hotspot_active,
            self.has_active_session,
            station_capable,
        )
    }
}

/// One saved network in an `ObjectManager` snapshot. Contains no credentials.
#[derive(Debug)]
pub struct ProfileSnapshot {
    pub path: OwnedObjectPath,
    pub id: String,
    pub settings: ProfileSettings,
    pub has_secret: bool,
    pub last_connected: u64,
}

impl ProfileSnapshot {
    fn decode(
        path: OwnedObjectPath,
        mut properties: HashMap<String, OwnedVariant>,
    ) -> zbus::Result<Self> {
        // A malformed entry must never turn a saved network into a new SSID.
        let mut take = |key: &str| {
            properties
                .remove(key)
                .ok_or_else(|| zbus::Error::Failure(format!("profile {path} is missing {key}")))
        };
        Ok(Self {
            id: take("Id")?.try_into()?,
            settings: take("Settings")?.try_into()?,
            has_secret: take("HasSecret")?.try_into()?,
            last_connected: take("LastConnected")?.try_into()?,
            path,
        })
    }
}

/// A connection to the Kestrel service.
#[derive(Debug, Clone)]
pub struct Client {
    connection: zbus::Connection,
}

impl Client {
    /// Connects and verifies the API version.
    pub async fn new(connection: zbus::Connection) -> zbus::Result<Self> {
        let client = Self { connection };
        let version = client.manager().await?.version().await?;
        if version != API_VERSION {
            return Err(zbus::Error::Failure(format!(
                "unsupported Kestrel API version {version} (expected {API_VERSION})"
            )));
        }
        Ok(client)
    }

    pub const fn connection(&self) -> &zbus::Connection {
        &self.connection
    }

    pub async fn manager(&self) -> zbus::Result<ManagerProxy<'static>> {
        ManagerProxy::new(&self.connection).await
    }

    async fn manager_uncached(&self) -> zbus::Result<ManagerProxy<'static>> {
        ManagerProxy::builder(&self.connection)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
    }

    async fn objects(&self) -> zbus::Result<Objects> {
        let proxy = zbus::fdo::ObjectManagerProxy::builder(&self.connection)
            .destination(BUS_NAME)
            .path(ROOT_PATH)
            .build()
            .await?;
        let objects = proxy.get_managed_objects().await?;
        Ok(objects
            .into_iter()
            .map(|(path, interfaces)| {
                (
                    path,
                    interfaces
                        .into_iter()
                        .map(|(name, props)| (name.to_string(), props))
                        .collect(),
                )
            })
            .collect())
    }

    async fn paths_with(&self, interface: &str) -> zbus::Result<Vec<OwnedObjectPath>> {
        let mut paths: Vec<OwnedObjectPath> = self
            .objects()
            .await?
            .into_iter()
            .filter(|(_, interfaces)| interfaces.contains_key(interface))
            .map(|(path, _)| path)
            .collect();
        paths.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        Ok(paths)
    }

    pub async fn devices(&self) -> zbus::Result<Vec<DeviceProxy<'static>>> {
        let mut proxies = Vec::new();
        for path in self.manager_uncached().await?.list_devices().await? {
            let proxy = DeviceProxy::builder(&self.connection)
                .path(path)
                .cache_properties(zbus::proxy::CacheProperties::Yes)
                .build()
                .await;
            // Hotplug can remove one radio between ListDevices and
            // GetAll. Keep the other devices and propagate real bus errors.
            match proxy {
                Err(zbus::Error::FDO(error))
                    if matches!(
                        *error,
                        zbus::fdo::Error::UnknownObject(_) | zbus::fdo::Error::UnknownInterface(_)
                    ) => {}
                result => proxies.push(result?),
            }
        }
        Ok(proxies)
    }

    pub async fn device(&self, name: &str) -> zbus::Result<DeviceProxy<'static>> {
        let name = kestrel_model::InterfaceName::new(name)
            .map_err(|e| zbus::Error::Failure(e.to_string()))?;
        DeviceProxy::builder(&self.connection)
            .path(crate::device_path(&name))
            .build()
            .await
    }

    /// Resolves a wireless device unambiguously for CLI or scripted callers.
    ///
    /// Precedence:
    /// 1. `explicit` interface name, when supplied.
    /// 2. The unique device advertising `required_capability` (or any device when `None`).
    /// 3. On multi-radio hosts, the administrator-configured `[wireless].default_device`
    ///    (`Manager.DefaultDevice`) when it is present and satisfies `required_capability`.
    /// 4. Otherwise returns [`DeviceResolutionError::Ambiguous`] without guessing.
    pub async fn resolve_device(
        &self,
        explicit: Option<&str>,
        required_capability: Option<&str>,
    ) -> Result<(String, DeviceProxy<'static>), DeviceResolutionError> {
        if let Some(name) = explicit {
            let proxy = self.device(name).await?;
            return Ok((name.to_owned(), proxy));
        }

        let mut candidates = Vec::new();
        for device in self.devices().await? {
            if let Some(required) = required_capability
                && !device
                    .capabilities()
                    .await?
                    .iter()
                    .any(|name| name == required)
            {
                continue;
            }
            candidates.push((device.interface().await?, device));
        }

        match candidates.len() {
            1 => Ok(candidates.remove(0)),
            0 => Err(DeviceResolutionError::NoDevices {
                capability: required_capability.map(str::to_owned),
            }),
            _ => {
                let configured = self.manager_uncached().await?.default_device().await?;
                if let Some(index) = candidates.iter().position(|(name, _)| name == &configured) {
                    return Ok(candidates.remove(index));
                }
                Err(DeviceResolutionError::Ambiguous {
                    capability: required_capability.map(str::to_owned),
                    candidates: candidates.into_iter().map(|(name, _)| name).collect(),
                })
            }
        }
    }

    /// Best-effort automatic device selection for desktop shells and non-interactive
    /// consumers that always want a preferred capable radio when at least one exists.
    ///
    /// Prefers the administrator-configured `Manager.DefaultDevice` when present and
    /// capable, and otherwise picks the highest-activity capable device (breaking ties
    /// lexicographically by interface name).
    pub async fn select_device(
        &self,
        required_capability: Option<&str>,
    ) -> zbus::Result<Option<(String, DeviceProxy<'static>)>> {
        let configured = self.manager_uncached().await?.default_device().await?;
        let objects = self.objects().await?;
        let devices = extract_managed_devices(&objects);

        if !configured.is_empty()
            && let Some(preferred) = devices
                .iter()
                .find(|dev| dev.interface == configured && dev.has_capability(required_capability))
        {
            let proxy = self.device(&preferred.interface).await?;
            return Ok(Some((preferred.interface.clone(), proxy)));
        }

        let best = devices
            .iter()
            .filter(|dev| dev.has_capability(required_capability))
            .max_by(|a, b| {
                a.rank()
                    .cmp(&b.rank())
                    // Prefer lexicographically smaller interface name on ties.
                    .then_with(|| b.interface.cmp(&a.interface))
            });

        match best {
            Some(dev) => {
                let proxy = self.device(&dev.interface).await?;
                Ok(Some((dev.interface.clone(), proxy)))
            }
            None => Ok(None),
        }
    }

    pub async fn p2p(&self, name: &str) -> zbus::Result<P2pProxy<'static>> {
        let name = kestrel_model::InterfaceName::new(name)
            .map_err(|e| zbus::Error::Failure(e.to_string()))?;
        P2pProxy::builder(&self.connection)
            .path(crate::device_path(&name))
            .build()
            .await
    }

    pub async fn hotspot(&self, name: &str) -> zbus::Result<HotspotProxy<'static>> {
        let name = kestrel_model::InterfaceName::new(name)
            .map_err(|e| zbus::Error::Failure(e.to_string()))?;
        HotspotProxy::builder(&self.connection)
            .path(crate::device_path(&name))
            .build()
            .await
    }

    pub async fn certificates(&self) -> zbus::Result<Vec<CertificateProxy<'static>>> {
        let mut proxies = Vec::new();
        for path in self.paths_with("com.hihusky.Kestrel.Certificate").await? {
            proxies.push(
                CertificateProxy::builder(&self.connection)
                    .path(path)
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
                    .await?,
            );
        }
        Ok(proxies)
    }

    pub async fn certificate(
        &self,
        path: OwnedObjectPath,
    ) -> zbus::Result<CertificateProxy<'static>> {
        CertificateProxy::builder(&self.connection)
            .path(path)
            .build()
            .await
    }

    pub async fn p2p_groups(&self) -> zbus::Result<Vec<P2pGroupProxy<'static>>> {
        let mut proxies = Vec::new();
        for path in self.paths_with("com.hihusky.Kestrel.P2pGroup").await? {
            proxies.push(
                P2pGroupProxy::builder(&self.connection)
                    .path(path)
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
                    .await?,
            );
        }
        Ok(proxies)
    }

    pub async fn p2p_group(&self, path: OwnedObjectPath) -> zbus::Result<P2pGroupProxy<'static>> {
        P2pGroupProxy::builder(&self.connection)
            .path(path)
            .build()
            .await
    }

    /// Read the catalogue in a single round trip. Create a proxy only for a
    /// selected profile when an operation requires live state or mutation.
    pub async fn profile_snapshots(&self) -> zbus::Result<Vec<ProfileSnapshot>> {
        let mut profiles = Vec::new();
        for (path, mut interfaces) in self.objects().await? {
            if let Some(props) = interfaces.remove("com.hihusky.Kestrel.Profile") {
                profiles.push(ProfileSnapshot::decode(path, props)?);
            }
        }
        profiles.sort_by(|a, b| a.path.as_str().cmp(b.path.as_str()));
        Ok(profiles)
    }

    pub async fn profiles(&self) -> zbus::Result<Vec<ProfileProxy<'static>>> {
        let mut proxies = Vec::new();
        for path in self.paths_with("com.hihusky.Kestrel.Profile").await? {
            proxies.push(
                ProfileProxy::builder(&self.connection)
                    .path(path)
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
                    .await?,
            );
        }
        Ok(proxies)
    }

    pub async fn profile(&self, path: OwnedObjectPath) -> zbus::Result<ProfileProxy<'static>> {
        ProfileProxy::builder(&self.connection)
            .path(path)
            .build()
            .await
    }

    pub async fn sessions(&self) -> zbus::Result<Vec<SessionProxy<'static>>> {
        let mut proxies = Vec::new();
        for path in self.paths_with("com.hihusky.Kestrel.Session").await? {
            proxies.push(
                SessionProxy::builder(&self.connection)
                    .path(path)
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
                    .await?,
            );
        }
        Ok(proxies)
    }

    pub async fn session(&self, path: OwnedObjectPath) -> zbus::Result<SessionProxy<'static>> {
        SessionProxy::builder(&self.connection)
            .path(path)
            .build()
            .await
    }
}

// SPDX-License-Identifier: LGPL-2.1-or-later

//! Radio coordinator: owns all live state machines, enforces cross-radio
//! mutual exclusion, routes southbound and catalog events, and runs the
//! startup/shutdown ownership sweep.

use crate::config::ControllerConfig;
use crate::control::ControllerHandle;
use crate::error::ControllerError;
use crate::executor::Executor;
use crate::hotspot::{self, HotspotExecContext, HotspotJob};
use crate::l3;
use crate::p2p::{self, SessionExecContext, SessionJob};
use crate::snapshot::{ControllerEvent, DeviceSnapshot, RadioSnapshot, SessionSnapshot};
use crate::station::{self, MarkConnectedJob, StationExecContext, StationJob};
use crate::subnet::SubnetAllocator;
use kestrel_catalog::{Catalog, CatalogEvent};
use kestrel_machines::TimerToken;
use kestrel_machines::hotspot::{
    Hotspot, HotspotCommandKind, HotspotHeld, HotspotInput, HotspotTimer,
};
use kestrel_machines::p2p::{P2pSession, SessionInput, SessionTimer};
use kestrel_machines::station::{
    Held, Station, StationCommandKind, StationInput, StationState, StationTimer,
};
use kestrel_model::{
    FailureReason, GoIntent, HotspotConfig as ModelHotspotConfig, InterfaceName, Ipv4Net,
    MacAddress, OnlineState, P2pGroupId, P2pPeer, ProfileId, Secret, SessionId, WpsMethod, WpsPin,
};
use kestrel_ports::Subscription;
use kestrel_ports::agent::Agent;
use kestrel_ports::ap::{ApEvent, ApId, ApProvider};
use kestrel_ports::l3::{L3Event, L3Provider, L3Status};
use kestrel_ports::p2p::{P2pDeviceConfig, P2pEvent, P2pProvider};
use kestrel_ports::store::StateStore;
use kestrel_ports::wlan::{AssociationId, ScanId, WlanDevice, WlanEvent, WlanProvider};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

mod devices;
mod discovery;
mod progress;
mod requests;
mod sessions;
use discovery::{Command as DiscoveryCommand, Discovery};

type Reply<T> = oneshot::Sender<Result<T, ControllerError>>;

pub(crate) enum Request {
    Devices(oneshot::Sender<Vec<DeviceSnapshot>>),
    Device(InterfaceName, oneshot::Sender<Option<DeviceSnapshot>>),
    ConnectionStatus(InterfaceName, ProfileId, Reply<crate::ConnectionStatus>),
    Scan(InterfaceName, Reply<u64>),
    Connect(InterfaceName, ProfileId, Reply<()>),
    Disconnect(InterfaceName, Reply<()>),
    SetAutoconnect(InterfaceName, bool, Reply<()>),
    StartHotspot {
        device: InterfaceName,
        config: ModelHotspotConfig,
        secret: Option<Secret>,
        reply: Reply<()>,
    },
    StopHotspot(InterfaceName, Reply<()>),
    RadioSnapshot(oneshot::Sender<RadioSnapshot>),
    WirelessEnabled(oneshot::Sender<bool>),
    SetWirelessEnabled(bool, Reply<()>),
    WirelessHardwareEnabled(oneshot::Sender<bool>),
    SetHardwareEnabled(bool, oneshot::Sender<()>),
    SetSuspended(bool, oneshot::Sender<()>),
    OnlineState(oneshot::Sender<OnlineState>),
    DefaultDevice(oneshot::Sender<Option<InterfaceName>>),
    P2pFind(InterfaceName, Duration, Reply<()>),
    P2pStopFind(InterfaceName, Reply<()>),
    P2pSetWfdSubelements(InterfaceName, Option<Vec<u8>>, Reply<()>),
    Peers(InterfaceName, Reply<Vec<P2pPeer>>),
    P2pConnect {
        device: InterfaceName,
        peer: MacAddress,
        method: WpsMethod,
        go_intent: Option<GoIntent>,
        persistent: bool,
        reply: Reply<SessionId>,
    },
    P2pStartGroup {
        device: InterfaceName,
        frequency: Option<u32>,
        persistent: bool,
        reply: Reply<SessionId>,
    },
    P2pConnectPersistent {
        device: InterfaceName,
        group: P2pGroupId,
        peer: Option<MacAddress>,
        frequency: Option<u32>,
        reply: Reply<SessionId>,
    },
    P2pStartPersistentGroup {
        device: InterfaceName,
        group: P2pGroupId,
        frequency: Option<u32>,
        reply: Reply<SessionId>,
    },
    Sessions(oneshot::Sender<Vec<SessionSnapshot>>),
    Session(SessionId, oneshot::Sender<Option<SessionSnapshot>>),
    CloseSession(SessionId, Reply<()>),
    SetAgent(Option<Arc<dyn Agent>>, oneshot::Sender<()>),
}

pub(crate) enum Msg {
    Request(Box<Request>),
    StationTimer {
        scope: Weak<()>,
        device: InterfaceName,
        kind: StationTimer,
        token: TimerToken,
    },
    HotspotTimer {
        scope: ApId,
        device: InterfaceName,
        kind: HotspotTimer,
        token: TimerToken,
    },
    SessionTimer {
        id: SessionId,
        kind: SessionTimer,
        token: TimerToken,
    },
    StationFailed {
        scope: Weak<()>,
        device: InterfaceName,
        command: StationCommandKind,
        reason: FailureReason,
    },
    HotspotFailed {
        scope: ApId,
        device: InterfaceName,
        command: HotspotCommandKind,
        reason: FailureReason,
    },
    HotspotGateway {
        scope: ApId,
        device: InterfaceName,
        gateway: Ipv4Net,
    },
    SessionResult {
        id: SessionId,
        input: SessionInput,
    },
    SessionConnectAccepted {
        id: SessionId,
        pin: Option<WpsPin>,
    },
    SecretPromptFinished(ProfileId, Weak<()>),
    IncomingAuthorized {
        scope: Weak<()>,
        device: InterfaceName,
        peer: MacAddress,
        method: Option<WpsMethod>,
    },
    IncomingInvitationAuthorized {
        scope: Weak<()>,
        device: InterfaceName,
        peer: MacAddress,
        group_id: P2pGroupId,
        accepted: bool,
    },
    DiscoveryFinished(InterfaceName, DiscoveryCommand, Result<(), ControllerError>),
    Shutdown(oneshot::Sender<()>),
}

/// Southbound and radio-state ports driven by [`Controller`].
#[derive(Clone)]
pub struct ControllerPorts {
    pub wlan: Arc<dyn WlanProvider>,
    pub l3: Arc<dyn L3Provider>,
    pub state: Arc<dyn StateStore>,
}

impl std::fmt::Debug for ControllerPorts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControllerPorts")
            .field("wlan", &self.wlan.name())
            .field("l3", &self.l3.name())
            .finish_non_exhaustive()
    }
}

async fn sweep_on_start(ports: &ControllerPorts) {
    match ports.l3.sweep().await {
        Ok(swept) if !swept.is_empty() => {
            tracing::warn!(links = ?swept, "removed L3 bindings left by a previous run");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "L3 sweep failed"),
    }
    if let Err(error) = ports.wlan.sweep().await {
        tracing::warn!(%error, "wireless sweep failed");
    }
}

fn build_exec_contexts(
    ports: &ControllerPorts,
    catalog: &Catalog,
    p2p: Option<&Arc<dyn P2pProvider>>,
    ap: Option<&Arc<dyn ApProvider>>,
    allocator: Arc<Mutex<SubnetAllocator>>,
    tx: &mpsc::UnboundedSender<Msg>,
) -> (DeviceExecContext, SessionExecContext) {
    let device_ctx = DeviceExecContext {
        station: StationExecContext {
            wlan: ports.wlan.clone(),
            l3: ports.l3.clone(),
            catalog: catalog.clone(),
            tx: tx.clone(),
        },
        hotspot: HotspotExecContext {
            ap: ap.cloned(),
            l3: ports.l3.clone(),
            allocator: allocator.clone(),
            tx: tx.clone(),
        },
    };
    let session_ctx = SessionExecContext {
        p2p: p2p.cloned(),
        l3: ports.l3.clone(),
        catalog: catalog.clone(),
        allocator,
        tx: tx.clone(),
    };
    (device_ctx, session_ctx)
}

/// Running live radio controller.
#[derive(Debug)]
pub struct Controller {
    handle: ControllerHandle,
    task: JoinHandle<()>,
}

impl Controller {
    /// Sweeps leftovers from a previous process, discovers wireless devices,
    /// and starts coordinating live station, hotspot, and P2P sessions.
    pub async fn start(
        config: ControllerConfig,
        ports: ControllerPorts,
        catalog: Catalog,
    ) -> Result<Self, ControllerError> {
        sweep_on_start(&ports).await;
        let persisted_enabled = match ports.state.wireless_enabled().await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%error, "cannot read persisted wireless state; using config default");
                None
            }
        };
        let wireless_enabled = persisted_enabled.unwrap_or(config.wireless_enabled);

        // Subscribe before listing, so no device added in between is missed.
        let wlan_events = ports.wlan.subscribe();
        let p2p = ports.wlan.p2p();
        let p2p_events = p2p.as_ref().map(|p2p| p2p.subscribe());
        let ap = ports.wlan.ap();
        let ap_events = ap.as_ref().map(|ap| ap.subscribe());
        let l3_events = ports.l3.subscribe();
        let catalog_events = catalog.subscribe();
        let hardware_enabled = match config.hardware_enabled {
            Some(enabled) => enabled,
            None => ports.wlan.hardware_enabled().await.unwrap_or(true),
        };
        let devices = ports.wlan.devices().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot list wireless devices yet");
            Vec::new()
        });

        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(256);
        let allocator = Arc::new(Mutex::new(SubnetAllocator::new(config.subnet_pool.clone())));
        let (device_ctx, session_ctx) =
            build_exec_contexts(&ports, &catalog, p2p.as_ref(), ap.as_ref(), allocator, &tx);
        let state_exec = Executor::spawn(
            (ports.state.clone(), Arc::new(Mutex::new(persisted_enabled))),
            |(state, durable), (enabled, reply): (bool, Reply<()>)| async move {
                // FIFO makes the last successful write authoritative. A retry
                // after an error must still persist an unchanged live toggle.
                let saved = *durable
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let result = if saved == Some(enabled) {
                    Ok(())
                } else {
                    let result = state.set_wireless_enabled(enabled).await;
                    *durable
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        result.is_ok().then_some(enabled);
                    result.map_err(ControllerError::Backend)
                };
                let _ = reply.send(result);
            },
        );
        let connected_exec = Executor::spawn(catalog.clone(), station::execute_mark_connected);

        let mut coordinator = RadioCoordinator {
            config,
            ports,
            catalog: catalog.clone(),
            synced_profile_revision: catalog.profile_revision(),
            p2p,
            ap,
            device_ctx,
            session_ctx,
            state_exec: Some(state_exec),
            connected_exec: Some(connected_exec),
            group_exec: Some(Executor::spawn(catalog.clone(), p2p::save_persistent_group)),
            tx: tx.clone(),
            events: events.clone(),
            devices: BTreeMap::new(),
            sessions: BTreeMap::new(),
            next_session: 1,
            next_find: 1,
            next_ap: 1,
            next_operation: 1,
            wireless_enabled,
            hardware_enabled,
            suspended: false,
            agent: None,
            secret_requests: BTreeMap::new(),
            pending_peer_auth: BTreeSet::new(),
            retired: Vec::new(),
        };
        for device in devices {
            coordinator.device_added(device);
        }
        let task = tokio::spawn(coordinator.run(
            rx,
            wlan_events,
            p2p_events,
            ap_events,
            l3_events,
            catalog_events,
        ));
        Ok(Self {
            handle: ControllerHandle { tx, events },
            task,
        })
    }

    pub fn handle(&self) -> ControllerHandle {
        self.handle.clone()
    }

    /// Releases everything, sweeps the backends, and waits for the controller
    /// to stop.
    pub async fn shutdown(self) {
        let _ = self.handle.shutdown().await;
        let _ = self.task.await;
    }
}

#[derive(Debug)]
enum DeviceJob {
    Station(StationJob, Weak<()>),
    Hotspot(HotspotJob, ApId),
    Discovery {
        p2p: Arc<dyn P2pProvider>,
        device: InterfaceName,
        command: DiscoveryCommand,
        tx: mpsc::UnboundedSender<Msg>,
    },
    ConfigureP2p {
        p2p: Arc<dyn P2pProvider>,
        device: InterfaceName,
        config: P2pDeviceConfig,
        reply: Option<Reply<()>>,
    },
}

#[derive(Clone)]
struct DeviceExecContext {
    station: StationExecContext,
    hotspot: HotspotExecContext,
}

// These RPCs acknowledge a command, independently of its discovery timeout.
// A wedged supplicant must not hold the device executor indefinitely.
async fn bounded_p2p(
    operation: impl Future<Output = kestrel_ports::PortResult<()>>,
) -> Result<(), ControllerError> {
    tokio::time::timeout(Duration::from_secs(5), operation)
        .await
        .unwrap_or_else(|_| Err(kestrel_ports::PortError::Timeout("P2P command".into())))
        .map_err(ControllerError::Backend)
}

async fn run_device_job(ctx: DeviceExecContext, job: DeviceJob) {
    match job {
        DeviceJob::Station(job, scope) => station::execute_job(&ctx.station, job, &scope).await,
        DeviceJob::Hotspot(job, scope) => hotspot::execute_job(&ctx.hotspot, job, scope).await,
        DeviceJob::Discovery {
            p2p,
            device,
            command,
            tx,
        } => {
            let operation = async {
                match command {
                    DiscoveryCommand::Find(id, timeout) => p2p.find(&device, id, timeout).await,
                    DiscoveryCommand::Stop(_) => p2p.stop_find(&device).await,
                }
            };
            let result = bounded_p2p(operation).await;
            if let Err(error) = &result {
                tracing::warn!(%device, ?command, %error, "P2P discovery command failed");
            }
            let _ = tx.send(Msg::DiscoveryFinished(device, command, result));
        }
        DeviceJob::ConfigureP2p {
            p2p,
            device,
            config,
            reply,
        } => {
            let result = bounded_p2p(p2p.configure(&device, &config)).await;
            if let Some(reply) = reply {
                let _ = reply.send(result);
            } else if let Err(error) = result {
                tracing::warn!(%device, %error, "cannot configure P2P device");
            }
        }
    }
}

async fn run_session_job(ctx: SessionExecContext, job: SessionJob) {
    p2p::execute_job(&ctx, job).await;
}

struct ActiveScan {
    id: ScanId,
    started: std::time::Instant,
    frequency: Option<u32>,
    scope: Arc<()>,
}

struct Device {
    info: WlanDevice,
    station: Station,
    progress: progress::StationProgress,
    hotspot: Hotspot,
    hotspot_secret: Option<Secret>,
    hotspot_gateway: Option<Ipv4Net>,
    exec: Executor<DeviceJob>,
    // Session teardown and a subsequent negotiation share this queue.
    sessions: Executor<SessionJob>,
    // Only the coordinator owns strong references. Dropping a scope makes
    // outstanding results harmless, including after same-name hotplug.
    lifetime: Arc<()>,
    scan: Option<ActiveScan>,
    association: Arc<()>,
    association_id: Option<AssociationId>,
    ap_id: Option<ApId>,
    authorization: Arc<()>,
    peers: BTreeMap<MacAddress, P2pPeer>,
    discovery: Discovery,
    session: Option<SessionId>,
    l3: L3Status,
}

struct Session {
    device: InterfaceName,
    incoming: bool,
    machine: P2pSession,
}

struct RadioCoordinator {
    config: ControllerConfig,
    ports: ControllerPorts,
    catalog: Catalog,
    synced_profile_revision: u64,
    p2p: Option<Arc<dyn P2pProvider>>,
    ap: Option<Arc<dyn ApProvider>>,
    device_ctx: DeviceExecContext,
    session_ctx: SessionExecContext,
    state_exec: Option<Executor<(bool, Reply<()>)>>,
    connected_exec: Option<Executor<MarkConnectedJob>>,
    group_exec: Option<Executor<kestrel_catalog::FormedP2pGroup>>,
    tx: mpsc::UnboundedSender<Msg>,
    events: broadcast::Sender<ControllerEvent>,
    devices: BTreeMap<InterfaceName, Device>,
    sessions: BTreeMap<SessionId, Session>,
    next_session: u64,
    next_find: u64,
    next_ap: u64,
    next_operation: u64,
    wireless_enabled: bool,
    hardware_enabled: bool,
    suspended: bool,
    agent: Option<Arc<dyn Agent>>,
    secret_requests: BTreeMap<ProfileId, (InterfaceName, Arc<()>)>,
    pending_peer_auth: BTreeSet<(InterfaceName, MacAddress)>,
    retired: Vec<JoinHandle<()>>,
}

async fn next<T>(subscription: &mut Option<Subscription<T>>) -> Option<T> {
    match subscription {
        Some(receiver) => {
            let item = receiver.recv().await;
            if item.is_none() {
                *subscription = None;
            }
            item
        }
        None => std::future::pending().await,
    }
}

async fn next_catalog(
    receiver: &mut Option<broadcast::Receiver<CatalogEvent>>,
) -> Option<Result<CatalogEvent, broadcast::error::RecvError>> {
    match receiver {
        Some(rx) => match rx.recv().await {
            Err(broadcast::error::RecvError::Closed) => {
                *receiver = None;
                None
            }
            other => Some(other),
        },
        None => std::future::pending().await,
    }
}

fn now() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl RadioCoordinator {
    async fn run(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Msg>,
        wlan: Subscription<WlanEvent>,
        p2p: Option<Subscription<P2pEvent>>,
        ap: Option<Subscription<ApEvent>>,
        l3: Subscription<L3Event>,
        catalog_events: broadcast::Receiver<CatalogEvent>,
    ) {
        let mut wlan = Some(wlan);
        let mut p2p = p2p;
        let mut ap = ap;
        let mut l3 = Some(l3);
        let mut catalog_events = Some(catalog_events);
        loop {
            let deadline = self.next_discovery_deadline();
            tokio::select! {
                () = async {
                    if let Some(at) = deadline {
                        tokio::time::sleep_until(at).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => self.expire_discoveries(),
                message = rx.recv() => match message {
                    Some(Msg::Shutdown(done)) => {
                        self.shutdown().await;
                        let _ = done.send(());
                        return;
                    }
                    Some(message) => {
                        // Updates are acknowledged by the catalog on a different
                        // channel. A later join or live read must see the secret
                        // notifications already queued by that write.
                        if let Msg::Request(request) = &message
                            && matches!(request.as_ref(), Request::Connect(..) | Request::ConnectionStatus(..))
                            && let Some(events) = catalog_events.as_mut()
                        {
                            self.drain_pending_catalog(events);
                        }
                        if let Msg::Request(request) = &message
                            && matches!(request.as_ref(),
                                Request::SetSuspended(false, _)
                                | Request::SetWirelessEnabled(true, _)
                                | Request::SetHardwareEnabled(true, _))
                        {
                            self.drain_pending_p2p(&mut p2p);
                        }
                        self.on_message(message);
                    }
                    None => return,
                },
                Some(event) = next(&mut wlan) => {
                    if matches!(event, WlanEvent::HardwareEnabled(true)) {
                        self.drain_pending_p2p(&mut p2p);
                    }
                    self.on_wlan(event);
                }
                Some(event) = next(&mut p2p) => self.on_p2p(event),
                Some(event) = next(&mut ap) => self.on_ap(event),
                Some(event) = next(&mut l3) => self.on_l3(event),
                Some(result) = next_catalog(&mut catalog_events) => match result {
                    Ok(event) => self.on_catalog(&event),
                    Err(broadcast::error::RecvError::Lagged(_)) => self.sync_profiles_if_stale(),
                    Err(broadcast::error::RecvError::Closed) => {}
                }
            }
        }
    }

    fn drain_pending_catalog(&mut self, events: &mut broadcast::Receiver<CatalogEvent>) {
        use broadcast::error::TryRecvError;
        // Snapshot the backlog so concurrent edits cannot starve the radio.
        for _ in 0..events.len() {
            match events.try_recv() {
                Ok(event) => self.on_catalog(&event),
                Err(TryRecvError::Lagged(_)) => self.sync_profiles_if_stale(),
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
    }

    // ----- notifications and snapshots ---------------------------------

    fn emit(&self, event: ControllerEvent) {
        let _ = self.events.send(event);
    }

    const fn radio_blocked(&self) -> bool {
        !self.hardware_enabled || self.suspended
    }

    const fn radio_usable(&self) -> bool {
        self.wireless_enabled && self.hardware_enabled && !self.suspended
    }

    fn online_state(&self) -> OnlineState {
        if !self.radio_usable() {
            return OnlineState::Offline;
        }
        self.devices
            .values()
            .filter(|d| {
                matches!(
                    d.station.state(),
                    StationState::Connected { .. } | StationState::Reconnecting { .. }
                )
            })
            .map(|d| d.l3.online)
            .max()
            .unwrap_or(OnlineState::Offline)
    }

    fn radio_snapshot(&self) -> RadioSnapshot {
        RadioSnapshot {
            wireless_enabled: self.wireless_enabled,
            wireless_hardware_enabled: self.hardware_enabled,
            online_state: self.online_state(),
            default_device: self.default_device(),
        }
    }

    fn default_device(&self) -> Option<InterfaceName> {
        self.config.default_device.clone()
    }

    // ----- inbound events ------------------------------------------------

    fn invalidate_authorizations(&mut self) {
        self.pending_peer_auth.clear();
        for (profile, _) in std::mem::take(&mut self.secret_requests) {
            self.broadcast_station(&StationInput::SecretsUnavailable(profile));
        }
        for device in self.devices.values_mut() {
            device.authorization = Arc::default();
        }
    }

    fn quiesce_radio(&mut self) {
        self.invalidate_authorizations();
        let ids: Vec<_> = self.sessions.keys().copied().collect();
        for id in ids {
            self.session_input(id, SessionInput::DeviceUnavailable);
        }
        self.stop_all_hotspots(true);

        self.clear_discoveries(&ControllerError::WirelessDisabled);
    }

    fn clear_discoveries(&mut self, reason: &ControllerError) {
        let devices: Vec<_> = self.devices.keys().cloned().collect();
        for name in devices {
            let peers = std::mem::take(&mut self.devices.get_mut(&name).expect("device").peers);
            for address in peers.into_keys() {
                self.emit(ControllerEvent::PeerLost {
                    device: name.clone(),
                    address,
                });
            }
            self.update_discovery(&name, |state| state.clear(&Err(reason.clone())));
        }
    }

    fn update_discovery(
        &mut self,
        name: &InterfaceName,
        update: impl FnOnce(&mut Discovery) -> Option<DiscoveryCommand>,
    ) {
        let Some(entry) = self.devices.get_mut(name) else {
            return;
        };
        let before = entry.discovery.finding();
        if let Some(command) = update(&mut entry.discovery)
            && let Some(p2p) = &self.p2p
        {
            entry.exec.submit(DeviceJob::Discovery {
                p2p: p2p.clone(),
                device: name.clone(),
                command,
                tx: self.tx.clone(),
            });
        }
        if before != entry.discovery.finding() {
            self.emit(ControllerEvent::DeviceChanged(
                self.device_snapshot(&self.devices[name]),
            ));
        }
    }

    fn next_discovery_deadline(&self) -> Option<tokio::time::Instant> {
        self.devices
            .values()
            .filter_map(|device| device.discovery.deadline())
            .min()
    }

    fn expire_discoveries(&mut self) {
        let now = tokio::time::Instant::now();
        let expired: Vec<_> = self
            .devices
            .iter()
            .filter(|(_, d)| d.discovery.deadline().is_some_and(|at| at <= now))
            .map(|(name, _)| name.clone())
            .collect();
        for name in expired {
            self.update_discovery(&name, Discovery::expire);
        }
    }

    fn apply_hardware_enabled(&mut self, enabled: bool) {
        if enabled != self.hardware_enabled {
            tracing::info!(
                hardware_enabled = enabled,
                "wireless hardware rfkill changed"
            );
            self.hardware_enabled = enabled;
            self.emit(ControllerEvent::WirelessHardwareEnabled(enabled));
            self.broadcast_station(&StationInput::SetSuspended(self.radio_blocked()));
            if !enabled {
                self.quiesce_radio();
            }
        }
    }

    fn apply_suspended(&mut self, suspended: bool) {
        if suspended != self.suspended {
            tracing::info!(suspended, "system sleep state changed");
            self.suspended = suspended;
            self.broadcast_station(&StationInput::SetSuspended(self.radio_blocked()));
            if suspended {
                self.quiesce_radio();
            }
        }
    }

    fn on_l3(&mut self, event: L3Event) {
        let L3Event { link, status } = event;
        if let Some(device) = self.devices.get(&link) {
            if !device.station.held().contains(&Held::L3Binding)
                && !device.hotspot.held().contains(&HotspotHeld::L3Binding)
            {
                return;
            }
            if device.l3 != status {
                self.devices.get_mut(&link).expect("device").l3 = status.clone();
                self.emit(ControllerEvent::DeviceChanged(
                    self.device_snapshot(&self.devices[&link]),
                ));
            }
            if self.devices[&link].hotspot.state().is_active_or_starting() {
                match &status.phase {
                    kestrel_ports::l3::L3Phase::Ready => {
                        self.hotspot_input(&link, HotspotInput::L3Ready);
                    }
                    kestrel_ports::l3::L3Phase::Failed(detail) => {
                        self.hotspot_input(&link, HotspotInput::L3Failed(detail.clone()));
                    }
                    kestrel_ports::l3::L3Phase::Pending => {}
                }
            } else {
                match &status.phase {
                    kestrel_ports::l3::L3Phase::Ready => {
                        self.station_input(&link, StationInput::L3Ready);
                    }
                    kestrel_ports::l3::L3Phase::Failed(detail) => {
                        self.station_input(&link, StationInput::L3Failed(detail.clone()));
                    }
                    kestrel_ports::l3::L3Phase::Pending => {}
                }
            }
            return;
        }
        let session_id = self
            .sessions
            .iter()
            .find(|(_, s)| s.machine.state().group_interface() == Some(&link))
            .map(|(id, _)| *id);
        let Some(id) = session_id else {
            return;
        };
        match status.phase {
            kestrel_ports::l3::L3Phase::Ready => {
                let peer_ip = l3::peer_ip(self.sessions[&id].machine.state().role(), &status);
                self.session_input(id, SessionInput::L3Ready { peer_ip });
            }
            kestrel_ports::l3::L3Phase::Failed(detail) => {
                self.session_input(id, SessionInput::L3Failed(detail));
            }
            kestrel_ports::l3::L3Phase::Pending => {}
        }
    }

    // ----- messages & requests ------------------------------------------

    fn on_message(&mut self, message: Msg) {
        match &message {
            Msg::HotspotTimer { scope, device, .. }
            | Msg::HotspotFailed { scope, device, .. }
            | Msg::HotspotGateway { scope, device, .. }
                if self.devices.get(device).and_then(|d| d.ap_id) != Some(*scope) =>
            {
                return;
            }
            Msg::StationTimer { scope, .. }
            | Msg::SecretPromptFinished(_, scope)
            | Msg::StationFailed { scope, .. }
            | Msg::IncomingAuthorized { scope, .. }
            | Msg::IncomingInvitationAuthorized { scope, .. }
                if scope.strong_count() == 0 =>
            {
                return;
            }
            _ => {}
        }
        match message {
            Msg::Request(request) => self.on_request(*request),
            Msg::StationTimer {
                scope: _,
                device,
                kind,
                token,
            } => self.station_input(&device, StationInput::Timer { kind, token }),
            Msg::HotspotTimer {
                scope: _,
                device,
                kind,
                token,
            } => self.hotspot_input(&device, HotspotInput::Timer { kind, token }),
            Msg::SessionTimer { id, kind, token } => {
                self.session_input(id, SessionInput::Timer { kind, token });
            }
            Msg::StationFailed {
                scope: _,
                device,
                command,
                reason,
            } => self.station_input(&device, StationInput::CommandFailed { command, reason }),
            Msg::HotspotFailed {
                scope: _,
                device,
                command,
                reason,
            } => self.hotspot_input(&device, HotspotInput::CommandFailed { command, reason }),
            Msg::HotspotGateway {
                device, gateway, ..
            } => {
                if let Some(entry) = self.devices.get_mut(&device)
                    && entry.hotspot.state().is_active_or_starting()
                    && entry.hotspot_gateway != Some(gateway)
                {
                    entry.hotspot_gateway = Some(gateway);
                    let snap = self.device_snapshot(&self.devices[&device]);
                    self.emit(ControllerEvent::DeviceChanged(snap));
                }
            }
            Msg::SessionResult { id, input } => self.session_input(id, input),
            Msg::SessionConnectAccepted { id, pin } => self.on_session_connect_accepted(id, pin),
            Msg::SecretPromptFinished(profile, _) => {
                self.secret_requests.remove(&profile);
            }
            Msg::IncomingAuthorized {
                scope: _,
                device,
                peer,
                method,
            } => {
                self.pending_peer_auth.remove(&(device.clone(), peer));
                self.on_incoming_authorized(&device, peer, method);
            }
            Msg::IncomingInvitationAuthorized {
                scope: _,
                device,
                peer,
                group_id,
                accepted,
            } => {
                self.pending_peer_auth.remove(&(device.clone(), peer));
                if accepted
                    && let Err(error) =
                        self.create_persistent_session(&device, group_id, Some(peer), None, true)
                {
                    tracing::warn!(%device, %peer, %error, "cannot accept persistent P2P invitation");
                }
            }
            Msg::DiscoveryFinished(device, command, result) => {
                self.update_discovery(&device, |state| {
                    state.completed(tokio::time::Instant::now(), command, &result)
                });
            }
            Msg::Shutdown(_) => unreachable!("handled in run"),
        }
    }

    fn require_enabled_device(&self, device: &InterfaceName) -> Result<(), ControllerError> {
        if !self.devices.contains_key(device) {
            return Err(ControllerError::NoSuchDevice(device.to_string()));
        }
        if !self.radio_usable() {
            return Err(ControllerError::WirelessDisabled);
        }
        Ok(())
    }

    fn require_p2p_device(
        &self,
        device: &InterfaceName,
    ) -> Result<Arc<dyn P2pProvider>, ControllerError> {
        self.require_enabled_device(device)?;
        let capable = self.devices[device].info.capabilities.p2p;
        match (&self.p2p, capable) {
            (Some(p2p), true) => Ok(p2p.clone()),
            _ => Err(ControllerError::NotSupported(format!(
                "{device} does not support Wi-Fi Direct"
            ))),
        }
    }

    async fn shutdown(&mut self) {
        const EXECUTOR_SHUTDOWN_BUDGET: Duration = Duration::from_secs(10);
        const SWEEP_SHUTDOWN_BUDGET: Duration = Duration::from_secs(5);

        tracing::info!("shutting down: releasing all resources");
        self.secret_requests.clear();
        let ids: Vec<SessionId> = self.sessions.keys().copied().collect();
        for id in ids {
            self.session_input(id, SessionInput::Close);
        }
        self.stop_all_hotspots(false);
        self.clear_discoveries(&ControllerError::Stopped);
        self.broadcast_station(&StationInput::SetEnabled(false));
        for (_, device) in std::mem::take(&mut self.devices) {
            self.retired.push(device.exec.retire());
            self.retired.push(device.sessions.retire());
        }
        if let Some(exec) = self.state_exec.take() {
            self.retired.push(exec.retire());
        }
        if let Some(exec) = self.group_exec.take() {
            self.retired.push(exec.retire());
        }
        if let Some(exec) = self.connected_exec.take() {
            self.retired.push(exec.retire());
        }
        let mut tasks = std::mem::take(&mut self.retired);
        let deadline = tokio::time::Instant::now() + EXECUTOR_SHUTDOWN_BUDGET;
        let mut aborts: Vec<tokio::task::AbortHandle> =
            tasks.iter().map(JoinHandle::abort_handle).collect();
        let drain_all = async {
            for task in &mut tasks {
                let _ = task.await;
            }
        };
        if tokio::time::timeout_at(deadline, drain_all).await.is_err() {
            tracing::warn!("shutdown executor drain timed out; aborting wedged tasks");
            for handle in aborts.drain(..) {
                handle.abort();
            }
        }
        match tokio::time::timeout(SWEEP_SHUTDOWN_BUDGET, self.ports.l3.sweep()).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "L3 sweep at shutdown failed"),
            Err(_) => tracing::warn!("L3 sweep at shutdown timed out"),
        }
        match tokio::time::timeout(SWEEP_SHUTDOWN_BUDGET, self.ports.wlan.sweep()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "wireless sweep at shutdown failed"),
            Err(_) => tracing::warn!("wireless sweep at shutdown timed out"),
        }
    }
}

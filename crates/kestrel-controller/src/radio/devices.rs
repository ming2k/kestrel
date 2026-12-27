// SPDX-License-Identifier: LGPL-2.1-or-later

//! Device lifecycle, station and hotspot transitions, and their public snapshots.

use super::discovery::Discovery;
use super::{
    ActiveScan, Device, DeviceJob, RadioCoordinator, now, progress, run_device_job,
    run_session_job, unix_now,
};
use crate::error::ControllerError;
use crate::executor::Executor;
use crate::hotspot;
use crate::snapshot::{
    ControllerEvent, DeviceSnapshot, HotspotStatusSnapshot, ScanEntry, StationStatusSnapshot,
};
use crate::station::{self, MarkConnectedJob, StationJob};
use kestrel_catalog::CatalogEvent;
use kestrel_machines::hotspot::{Hotspot, HotspotCommand, HotspotInput};
use kestrel_machines::p2p::SessionInput;
use kestrel_machines::station::{
    Station, StationCommand, StationCommandKind, StationInput, StationState, policy,
};
use kestrel_model::{
    FailureReason, HotspotConfig as ModelHotspotConfig, InterfaceName, ProfileId, Secret,
};
use kestrel_ports::agent::SecretRequest;
use kestrel_ports::ap::{ApEvent, ApId};
use kestrel_ports::l3::L3Status;
use kestrel_ports::p2p::P2pDeviceConfig;
use kestrel_ports::wlan::{AssociationId, LinkStatus, ScanId, WlanDevice, WlanEvent};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::task::JoinHandle;

impl RadioCoordinator {
    pub(super) fn device_snapshot(&self, device: &Device) -> DeviceSnapshot {
        let profiles = self.catalog.profiles();
        let station = device.station.snapshot();
        let hs = device.hotspot.snapshot();
        let active_profile = station
            .state
            .profile()
            .and_then(|id| profiles.iter().find(|profile| profile.id == id));
        let ssid = active_profile.map(|profile| profile.ssid.clone());
        let current_bss = device.station.connected_bss();
        let frequency = current_bss.map(|bss| bss.frequency).filter(|&f| f > 0);
        let security = if matches!(station.state, StationState::Connected { .. }) {
            current_bss
                .map(|bss| bss.security.as_str().to_owned())
                .or_else(|| active_profile.map(|p| p.security.as_str().to_owned()))
        } else {
            None
        };
        let bssid = match &station.state {
            StationState::Connected { bssid, .. } => *bssid,
            _ => None,
        };
        let signal = current_bss.map(|bss| bss.signal);
        let scan_results = station
            .visible
            .iter()
            .map(|bss| ScanEntry {
                bss: bss.clone(),
                profile: policy::matching_profile(profiles.iter(), bss),
            })
            .collect();
        let station = StationStatusSnapshot {
            state: station.state.as_str(),
            active_profile: station.state.profile(),
            bssid,
            signal,
            scanning: station.scanning,
            scan_generation: station.scan_generation,
            last_scan_time: device.progress.last_scan_time,
            scan_failure: station.last_scan_failure,
            attempt: station.attempt,
            retry_at_ms: device.progress.retry_at_ms,
            last_failure: station.last_failure,
            autoconnect_held: station.autoconnect_held,
            needs_secrets: station.needs_secrets,
        };
        let hotspot_active = hs.state.is_active_or_starting();
        let hotspot = HotspotStatusSnapshot {
            state: hs.state.as_str(),
            ssid: hs.config.as_ref().map(|c| c.ssid.clone()),
            security: hs.config.as_ref().map(|c| c.security),
            frequency: hs.frequency,
            gateway: if hotspot_active {
                device.hotspot_gateway
            } else {
                None
            },
            leases: if hotspot_active {
                device.l3.leases.clone()
            } else {
                Vec::new()
            },
            clients: hs.clients,
            failure: hs.last_failure,
        };
        DeviceSnapshot {
            name: device.info.name.clone(),
            address: device.info.address,
            capabilities: device.info.capabilities,
            supported_security: device.info.supported_security.clone(),
            station,
            hotspot,
            p2p_finding: device.discovery.finding(),
            ssid,
            frequency,
            security,
            scan_results,
            l3: device.l3.clone(),
        }
    }

    // ----- devices, stations, and hotspots ------------------------------

    pub(super) fn device_added(&mut self, info: WlanDevice) {
        if self.devices.contains_key(&info.name) {
            return;
        }
        let name = info.name.clone();
        tracing::info!(device = %name, capabilities = ?info.capabilities, "wireless device added");
        let exec = Executor::spawn(self.device_ctx.clone(), run_device_job);
        self.devices.insert(
            name.clone(),
            Device {
                info,
                station: Station::new(self.config.station.clone()),
                progress: progress::StationProgress::default(),
                hotspot: Hotspot::new(self.config.hotspot.clone()),
                hotspot_secret: None,
                hotspot_gateway: None,
                exec,
                sessions: Executor::spawn(self.session_ctx.clone(), run_session_job),
                lifetime: Arc::default(),
                scan: None,
                association: Arc::default(),
                association_id: None,
                ap_id: None,
                authorization: Arc::default(),
                peers: BTreeMap::new(),
                discovery: Discovery::default(),
                session: None,
                l3: L3Status::pending(),
            },
        );
        self.station_input(
            &name,
            StationInput::ProfilesChanged(self.catalog.profiles()),
        );
        self.station_input(&name, StationInput::SetSuspended(self.radio_blocked()));
        self.station_input(&name, StationInput::SetEnabled(self.wireless_enabled));
        if let Some(device) = self.devices.get(&name) {
            // Give the initial scan or hidden-network join the first slot
            // on the device queue. Subsequent P2P requests remain ordered.
            if device.info.capabilities.p2p
                && let Some(p2p) = self.p2p.clone()
            {
                let config = P2pDeviceConfig {
                    device_name: self.config.p2p_device_name.clone(),
                    wfd_subelements: None,
                };
                device.exec.submit(DeviceJob::ConfigureP2p {
                    p2p,
                    device: name.clone(),
                    config,
                    reply: None,
                });
            }
            self.emit(ControllerEvent::DeviceAdded(self.device_snapshot(device)));
        }
    }

    fn push_retired(&mut self, handle: JoinHandle<()>) {
        self.retired.retain(|h| !h.is_finished());
        self.retired.push(handle);
    }

    fn device_removed(&mut self, name: &InterfaceName) {
        if !self.devices.contains_key(name) {
            return;
        }
        tracing::info!(device = %name, "wireless device removed");
        if let Some(id) = self.devices.get(name).and_then(|d| d.session) {
            self.session_input(id, SessionInput::DeviceUnavailable);
        }
        self.hotspot_input(name, HotspotInput::DeviceUnavailable);
        self.station_input(name, StationInput::SetEnabled(false));
        if let Some(mut device) = self.devices.remove(name) {
            let _ = device
                .discovery
                .clear(&Err(ControllerError::NoSuchDevice(name.to_string())));
            self.push_retired(device.exec.retire());
            self.push_retired(device.sessions.retire());
        }
        self.pending_peer_auth.retain(|(device, _)| device != name);
        self.emit(ControllerEvent::DeviceRemoved(name.clone()));
    }

    pub(super) fn station_input(&mut self, name: &InterfaceName, input: StationInput) {
        let Some(device) = self.devices.get(name) else {
            return;
        };
        let previous_prompt = device.station.awaiting_secrets();
        let before = device.station.snapshot();
        // A catalogue edit can change the saved-network annotations without
        // changing the BSS list or triggering a station state transition.
        // Measurements can also update a probed link outside that list.
        let refresh_snapshot = matches!(
            input,
            StationInput::ProfilesChanged(_) | StationInput::Measurements(_)
        );
        let device = self.devices.get_mut(name).expect("device");
        let at = now();
        let commands = device.station.handle(at, input);
        let after = device.station.snapshot();
        device.progress.observe(name, at, &before, &after);
        if !after.scanning && before.scanning {
            device.scan = None;
        }
        if let Some(id) = previous_prompt
            && self.devices[name].station.awaiting_secrets() != Some(id)
            && self
                .secret_requests
                .get(&id)
                .is_some_and(|(owner, _)| owner == name)
        {
            self.secret_requests.remove(&id);
            // Other radios can share this profile and be waiting on the same agent.
            self.broadcast_station(&StationInput::SecretsUnavailable(id));
        }
        for command in commands {
            self.station_command(name, command);
        }
        if let Some(device) = self.devices.get_mut(name)
            && !device.hotspot.state().is_active_or_starting()
            && !matches!(
                device.station.state(),
                StationState::ConfiguringL3 { .. }
                    | StationState::Connected { .. }
                    | StationState::Reconnecting { .. }
            )
        {
            device.l3 = L3Status::pending();
        }
        station::log_transition(&self.catalog, name, &before, &after);
        if (refresh_snapshot || before != after)
            && let Some(device) = self.devices.get(name)
        {
            self.emit(ControllerEvent::DeviceChanged(self.device_snapshot(device)));
        }
    }

    fn station_command(&mut self, device: &InterfaceName, command: StationCommand) {
        match command {
            StationCommand::Scan | StationCommand::ScanFrequency(_) => {
                let Some(entry) = self.devices.get_mut(device) else {
                    return;
                };
                let frequency = if let StationCommand::ScanFrequency(mhz) = command {
                    Some(mhz)
                } else {
                    None
                };
                let id = ScanId(self.next_operation);
                self.next_operation += 1;
                let scan = ActiveScan {
                    id,
                    frequency,
                    started: now(),
                    scope: Arc::default(),
                };
                tracing::debug!(%device, ?id, ?frequency, "station scan queued");
                let job = StationJob::Scan {
                    device: device.clone(),
                    id,
                    frequency,
                };
                entry
                    .exec
                    .submit(DeviceJob::Station(job, Arc::downgrade(&scan.scope)));
                entry.scan = Some(scan);
            }
            StationCommand::RequestSecrets { profile } => self.request_secrets(device, profile),
            StationCommand::RecordConnected { profile } => {
                station::log_connected(&self.catalog, device, profile);
                if let Some(exec) = &self.connected_exec {
                    exec.submit(MarkConnectedJob {
                        id: profile,
                        at: unix_now(),
                    });
                }
            }
            other => {
                let Some(entry) = self.devices.get_mut(device) else {
                    return;
                };
                let scope = match other {
                    StationCommand::Associate { .. } | StationCommand::Disassociate => {
                        entry.association_id = if matches!(other, StationCommand::Associate { .. })
                        {
                            let id = AssociationId(self.next_operation);
                            self.next_operation += 1;
                            Some(id)
                        } else {
                            None
                        };
                        entry.association = Arc::default();
                        Arc::downgrade(&entry.association)
                    }
                    StationCommand::BindL3 { .. } => Arc::downgrade(&entry.association),
                    _ => Arc::downgrade(&entry.lifetime),
                };
                if let Some(job) = station::plan_job(
                    &self.catalog,
                    &self.tx,
                    device,
                    &other,
                    &scope,
                    entry.association_id,
                ) {
                    entry.exec.submit(DeviceJob::Station(job, scope));
                }
            }
        }
    }

    fn request_secrets(&mut self, device: &InterfaceName, id: ProfileId) {
        let Ok(profile) = self.catalog.profile(id) else {
            return;
        };
        let std::collections::btree_map::Entry::Vacant(slot) = self.secret_requests.entry(id)
        else {
            return;
        };
        let scope = Arc::downgrade(&slot.insert((device.clone(), Arc::default())).1);
        let reason = self
            .devices
            .get(device)
            .and_then(|d| d.station.snapshot().last_failure)
            .unwrap_or(FailureReason::SecretsRequired);
        station::spawn_secret_prompt(
            self.catalog.clone(),
            self.agent.clone(),
            self.tx.clone(),
            self.config.agent_timeout,
            SecretRequest {
                device: device.clone(),
                profile: id,
                ssid: profile.ssid,
                security: profile.security,
                reason,
            },
            scope,
        );
    }

    pub(super) fn hotspot_input(&mut self, name: &InterfaceName, input: HotspotInput) {
        let Some(device) = self.devices.get(name) else {
            return;
        };
        let was_active = device.hotspot.state().is_active_or_starting();
        let before_snap = self.device_snapshot(device);
        let commands = self
            .devices
            .get_mut(name)
            .expect("device")
            .hotspot
            .handle(now(), input);
        for command in commands {
            let secret = if matches!(command, HotspotCommand::StartAp(_)) {
                self.devices
                    .get_mut(name)
                    .and_then(|d| d.hotspot_secret.take())
            } else {
                None
            };
            let entry = self.devices.get_mut(name).expect("device");
            let scope = entry.ap_id.expect("hotspot command has an owner");
            if let Some(job) = hotspot::plan_job(&self.tx, name, secret, command, scope) {
                entry.exec.submit(DeviceJob::Hotspot(job, scope));
            }
        }
        let stopped_now = if let Some(device) = self.devices.get_mut(name) {
            let is_active = device.hotspot.state().is_active_or_starting();
            if was_active && !is_active {
                device.ap_id = None;
                device.hotspot_secret = None;
                device.hotspot_gateway = None;
                device.l3 = L3Status::pending();
                true
            } else {
                false
            }
        } else {
            false
        };
        if let Some(device) = self.devices.get(name) {
            let after_snap = self.device_snapshot(device);
            if after_snap != before_snap {
                self.emit(ControllerEvent::DeviceChanged(after_snap));
            }
        }
        if stopped_now {
            self.station_input(name, StationInput::SetHotspotActive(false));
        }
    }

    pub(super) fn broadcast_station(&mut self, input: &StationInput) {
        let names: Vec<InterfaceName> = self.devices.keys().cloned().collect();
        for name in names {
            self.station_input(&name, input.clone());
        }
    }

    pub(super) fn stop_all_hotspots(&mut self, unavailable: bool) {
        let names: Vec<InterfaceName> = self
            .devices
            .iter()
            .filter(|(_, d)| d.hotspot.state().is_active_or_starting())
            .map(|(n, _)| n.clone())
            .collect();
        let input = if unavailable {
            HotspotInput::DeviceUnavailable
        } else {
            HotspotInput::Stop
        };
        for name in names {
            self.hotspot_input(&name, input.clone());
        }
    }

    pub(super) fn on_catalog(&mut self, event: &CatalogEvent) {
        match event {
            CatalogEvent::ProfileAdded(_)
            | CatalogEvent::ProfileChanged(_)
            | CatalogEvent::ProfileRemoved(_) => self.sync_profiles_if_stale(),
            CatalogEvent::SecretsChanged { profile, available } => {
                self.secret_requests.remove(profile);
                let input = if *available {
                    StationInput::SecretsUpdated(*profile)
                } else {
                    StationInput::SecretsUnavailable(*profile)
                };
                self.broadcast_station(&input);
            }
            CatalogEvent::CertAdded(_)
            | CatalogEvent::CertRemoved(_)
            | CatalogEvent::P2pGroupAdded(_)
            | CatalogEvent::P2pGroupChanged(_)
            | CatalogEvent::P2pGroupRemoved(_) => {}
        }
    }

    pub(super) fn sync_profiles_if_stale(&mut self) {
        let rev = self.catalog.profile_revision();
        if rev != self.synced_profile_revision {
            self.synced_profile_revision = rev;
            let all = self.catalog.profiles();
            self.broadcast_station(&StationInput::ProfilesChanged(all));
        }
    }

    pub(super) fn on_wlan(&mut self, event: WlanEvent) {
        // Device names survive rapid profile switches and can be reused
        // after hotplug. Only the request that owns this link can drive it.
        match &event {
            WlanEvent::Link { id: None, .. } => return,
            WlanEvent::Link {
                device,
                id: Some(id),
                ..
            }
            | WlanEvent::AuthFailed { device, id }
            | WlanEvent::ConnectFailed { device, id, .. }
                if self
                    .devices
                    .get(device)
                    .and_then(|entry| entry.association_id)
                    != Some(*id) =>
            {
                return;
            }
            _ => {}
        }
        match event {
            WlanEvent::DeviceAdded(device) => self.device_added(device),
            WlanEvent::DeviceRemoved(name) => self.device_removed(&name),
            WlanEvent::Link { device, status, .. } => match status {
                LinkStatus::Connected { ssid, bssid } => {
                    self.station_input(&device, StationInput::LinkConnected { ssid, bssid });
                }
                LinkStatus::Disconnected => {
                    self.station_input(&device, StationInput::LinkDisconnected);
                }
                LinkStatus::Connecting => {}
            },
            WlanEvent::AuthFailed { device, .. } => {
                self.station_input(&device, StationInput::AuthFailed);
            }
            WlanEvent::ConnectFailed { device, error, .. } => {
                self.station_input(
                    &device,
                    StationInput::CommandFailed {
                        command: StationCommandKind::Associate,
                        reason: error.into(),
                    },
                );
            }
            WlanEvent::ScanFinished {
                device,
                id: None,
                result,
            } => {
                if let Ok(measurements) = result {
                    self.station_input(&device, StationInput::Measurements(measurements));
                }
            }
            WlanEvent::ScanFinished {
                device,
                id: Some(id),
                result,
            } => {
                let Some(scan) = self.devices.get(&device).and_then(|d| d.scan.as_ref()) else {
                    return;
                };
                if scan.id != id {
                    return;
                }
                tracing::debug!(
                    %device,
                    ?id,
                    frequency = scan.frequency,
                    elapsed_ms = now().duration_since(scan.started).as_millis(),
                    results = result.as_ref().ok().map(Vec::len),
                    "station scan response"
                );
                let result = result.map_err(FailureReason::from);
                let input = if scan.frequency.is_some() {
                    StationInput::FrequencyScanFinished(result)
                } else {
                    StationInput::ScanFinished(result)
                };
                self.station_input(&device, input);
            }
            WlanEvent::HardwareEnabled(enabled) => self.apply_hardware_enabled(enabled),
        }
    }

    pub(super) fn on_ap(&mut self, event: ApEvent) {
        let (device, id, input) = match event {
            ApEvent::Started {
                device,
                id,
                frequency,
            } => (device, id, HotspotInput::ApStarted { frequency }),
            ApEvent::Stopped { device, id } => (device, id, HotspotInput::ApStopped),
            ApEvent::Failed { device, id, error } => {
                (device, id, HotspotInput::ApFailed(error.into()))
            }
            ApEvent::ClientConnected { device, id, mac } => {
                (device, id, HotspotInput::ClientConnected(mac))
            }
            ApEvent::ClientDisconnected { device, id, mac } => {
                (device, id, HotspotInput::ClientDisconnected(mac))
            }
        };
        if self.devices.get(&device).and_then(|entry| entry.ap_id) == Some(id) {
            self.hotspot_input(&device, input);
        }
    }

    pub(super) fn start_hotspot(
        &mut self,
        device: &InterfaceName,
        config: ModelHotspotConfig,
        secret: Option<Secret>,
    ) -> Result<(), ControllerError> {
        self.require_enabled_device(device)?;
        let entry = &self.devices[device];
        if self.ap.is_none() || !entry.info.capabilities.access_point {
            return Err(ControllerError::NotSupported(format!(
                "{device} does not support SoftAP"
            )));
        }
        if let Some(session) = entry.session {
            return Err(ControllerError::Busy(format!(
                "{device} has active P2P session {session}"
            )));
        }
        if entry.hotspot.state().is_active_or_starting() {
            return Err(ControllerError::Busy(format!(
                "{device} already has an active hotspot"
            )));
        }
        if entry.discovery.in_progress() {
            return Err(ControllerError::Busy(format!(
                "{device} is discovering P2P peers"
            )));
        }
        let entry = self.devices.get_mut(device).expect("device");
        entry.hotspot_secret = secret;
        entry.ap_id = Some(ApId(self.next_ap));
        self.next_ap += 1;
        self.station_input(device, StationInput::SetHotspotActive(true));
        self.hotspot_input(device, HotspotInput::Start(config));
        Ok(())
    }
}

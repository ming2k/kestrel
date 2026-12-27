// SPDX-License-Identifier: LGPL-2.1-or-later

//! Wi-Fi Direct sessions, invitations and peer authorization.

use super::{Msg, RadioCoordinator, Session, now, unix_now};
use crate::error::ControllerError;
use crate::p2p;
use crate::snapshot::{ControllerEvent, SessionSnapshot};
use kestrel_machines::p2p::{P2pSession, SessionCommand, SessionInput, SessionState};
use kestrel_model::{
    GoIntent, InterfaceName, MacAddress, P2pGroupId, P2pRole, Secret, SessionId, Ssid, WpsMethod,
    WpsPin,
};
use kestrel_ports::Subscription;
use kestrel_ports::agent::{PeerRequest, PinDisplay};
use kestrel_ports::p2p::{P2pEvent, RequestedMethod};
use std::sync::Arc;

impl RadioCoordinator {
    pub(super) fn session_snapshot(id: SessionId, session: &Session) -> SessionSnapshot {
        let state = session.machine.state();
        SessionSnapshot {
            id,
            device: session.device.clone(),
            peer: session.machine.peer(),
            incoming: session.incoming,
            autonomous: session.machine.is_autonomous(),
            state: state.as_str(),
            role: state.role(),
            group_interface: state.group_interface().cloned(),
            peer_ip: match state {
                SessionState::Ready { peer_ip, .. } => *peer_ip,
                _ => None,
            },
            failure: match state {
                SessionState::Closed { reason } => reason.clone(),
                _ => None,
            },
        }
    }

    // ----- sessions ------------------------------------------------------

    fn check_session_slot(&self, device: &InterfaceName) -> Result<(), ControllerError> {
        if !self.radio_usable() {
            return Err(ControllerError::WirelessDisabled);
        }
        let entry = self
            .devices
            .get(device)
            .ok_or_else(|| ControllerError::NoSuchDevice(device.to_string()))?;
        if self.p2p.is_none() || !entry.info.capabilities.p2p {
            return Err(ControllerError::NotSupported(format!(
                "{device} does not support Wi-Fi Direct"
            )));
        }
        if entry.hotspot.state().is_active_or_starting() {
            return Err(ControllerError::Busy(format!(
                "{device} is running a hotspot"
            )));
        }
        if let Some(active) = entry.session {
            return Err(ControllerError::Busy(format!(
                "{device} already has P2P session {active}"
            )));
        }
        Ok(())
    }

    fn insert_session(
        &mut self,
        device: &InterfaceName,
        incoming: bool,
        machine: P2pSession,
        commands: Vec<SessionCommand>,
    ) -> SessionId {
        let id = SessionId(self.next_session);
        self.next_session += 1;
        let session = Session {
            device: device.clone(),
            incoming,
            machine,
        };
        let snapshot = Self::session_snapshot(id, &session);
        self.sessions.insert(id, session);
        if let Some(entry) = self.devices.get_mut(device) {
            entry.session = Some(id);
        }
        self.emit(ControllerEvent::SessionAdded(snapshot));
        for command in commands {
            self.session_command(id, command);
        }
        id
    }

    pub(super) fn create_session(
        &mut self,
        device: &InterfaceName,
        peer: MacAddress,
        method: WpsMethod,
        go_intent: Option<GoIntent>,
        persistent: bool,
        incoming: bool,
    ) -> Result<SessionId, ControllerError> {
        self.check_session_slot(device)?;
        let frequency = self
            .devices
            .get(device)
            .and_then(|entry| entry.station.connected_bss())
            .map(|bss| bss.frequency);
        let (machine, commands) = P2pSession::start_with_options(
            self.config.session.clone(),
            peer,
            method,
            go_intent.unwrap_or(self.config.default_go_intent),
            persistent,
            p2p::preferred_non_dfs_5ghz(frequency),
        );
        Ok(self.insert_session(device, incoming, machine, commands))
    }

    pub(super) fn create_autonomous_session(
        &mut self,
        device: &InterfaceName,
        frequency: Option<u32>,
        persistent: bool,
    ) -> Result<SessionId, ControllerError> {
        self.check_session_slot(device)?;
        let (machine, commands) = P2pSession::start_autonomous_with_options(
            self.config.session.clone(),
            frequency,
            persistent,
        );
        Ok(self.insert_session(device, false, machine, commands))
    }

    pub(super) fn create_persistent_session(
        &mut self,
        device: &InterfaceName,
        group_id: P2pGroupId,
        peer: Option<MacAddress>,
        frequency: Option<u32>,
        incoming: bool,
    ) -> Result<SessionId, ControllerError> {
        self.check_session_slot(device)?;
        let group = self.catalog.p2p_group(group_id)?;
        let target_peer = peer.or(group.peer).ok_or_else(|| {
            ControllerError::InvalidArgument(
                "peer address is required for this persistent group".to_owned(),
            )
        })?;
        let (machine, commands) = P2pSession::connect_persistent(
            self.config.session.clone(),
            group_id,
            target_peer,
            frequency,
        );
        Ok(self.insert_session(device, incoming, machine, commands))
    }

    pub(super) fn create_persistent_autonomous_session(
        &mut self,
        device: &InterfaceName,
        group_id: P2pGroupId,
        frequency: Option<u32>,
    ) -> Result<SessionId, ControllerError> {
        self.check_session_slot(device)?;
        let group = self.catalog.p2p_group(group_id)?;
        if group.role != P2pRole::GroupOwner {
            return Err(ControllerError::InvalidArgument(
                "only group-owner persistent groups can be started autonomously".to_owned(),
            ));
        }
        let (machine, commands) =
            P2pSession::start_persistent_group(self.config.session.clone(), group_id, frequency);
        Ok(self.insert_session(device, false, machine, commands))
    }

    pub(super) fn session_input(&mut self, id: SessionId, input: SessionInput) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        let before = Self::session_snapshot(id, session);
        let commands = session.machine.handle(now(), input);
        for command in commands {
            self.session_command(id, command);
        }
        let Some(session) = self.sessions.get(&id) else {
            return;
        };
        let after = Self::session_snapshot(id, session);
        if after != before {
            tracing::info!(
                session = %id,
                state = after.state,
                role = ?after.role,
                failure = ?after.failure,
                "P2P session changed"
            );
            self.emit(ControllerEvent::SessionChanged(after));
        }
        if session.machine.is_closed()
            && let Some(session) = self.sessions.remove(&id)
        {
            if let Some(device) = self.devices.get_mut(&session.device)
                && device.session == Some(id)
            {
                device.session = None;
            }

            self.emit(ControllerEvent::SessionRemoved(id));
        }
    }

    fn session_command(&mut self, id: SessionId, command: SessionCommand) {
        if let Some(session) = self.sessions.get(&id)
            && let Some(job) = p2p::plan_job(&self.catalog, &self.tx, id, &session.device, command)
        {
            self.devices[&session.device].sessions.submit(job);
        }
    }

    pub(super) fn on_session_connect_accepted(&mut self, id: SessionId, pin: Option<WpsPin>) {
        if let (Some(pin), Some(agent), Some(session)) =
            (pin.clone(), self.agent.clone(), self.sessions.get(&id))
            && let Some(peer) = session.machine.peer()
        {
            let display = PinDisplay {
                session: id,
                peer,
                pin,
            };
            tokio::spawn(async move { agent.display_pin(display).await });
        }
        self.session_input(id, SessionInput::ConnectAccepted { generated_pin: pin });
    }

    fn session_for_device(&self, device: &InterfaceName) -> Option<SessionId> {
        self.devices.get(device).and_then(|d| d.session)
    }

    // Control requests and backend events arrive on separate queues. Apply
    // already queued events under the old radio state before enabling the
    // radio. Never drain an unbounded stream.
    pub(super) fn drain_pending_p2p(&mut self, events: &mut Option<Subscription<P2pEvent>>) {
        if let Some(events) = events {
            for _ in 0..events.len() {
                if let Ok(event) = events.try_recv() {
                    self.on_p2p(event);
                }
            }
        }
    }

    pub(super) fn on_p2p(&mut self, event: P2pEvent) {
        match event {
            P2pEvent::PeerFound { device, peer } => {
                if self.radio_usable()
                    && let Some(entry) = self.devices.get_mut(&device)
                {
                    let changed = entry.peers.get(&peer.address) != Some(&peer);
                    entry.peers.insert(peer.address, peer.clone());
                    if changed {
                        self.emit(ControllerEvent::PeerFound { device, peer });
                    }
                }
            }
            P2pEvent::PeerLost { device, address } => {
                if let Some(entry) = self.devices.get_mut(&device)
                    && entry.peers.remove(&address).is_some()
                {
                    self.emit(ControllerEvent::PeerLost { device, address });
                }
            }
            P2pEvent::FindStopped { device, id } => {
                self.update_discovery(&device, |state| {
                    state.stopped(id);
                    None
                });
            }
            P2pEvent::NegotiationRequest {
                device,
                peer,
                method,
            } => self.incoming_request(device, peer, method),
            P2pEvent::InvitationReceived {
                device,
                peer,
                go_address,
                persistent,
            } => self.incoming_invitation(device, peer, go_address, persistent),
            P2pEvent::GoNegotiationSucceeded { device, role } => {
                if let Some(id) = self.session_for_device(&device) {
                    self.session_input(id, SessionInput::GoNegotiationSucceeded { role });
                }
            }
            P2pEvent::GoNegotiationFailed { device, status } => {
                if let Some(id) = self.session_for_device(&device) {
                    self.session_input(id, SessionInput::GoNegotiationFailed { status });
                }
            }
            P2pEvent::PersistentGroupFormed {
                device,
                role,
                ssid,
                go_address,
                psk,
            } => self.save_formed_persistent_group(&device, role, ssid, go_address, psk),
            P2pEvent::GroupStarted {
                device,
                group_if,
                role,
            } => {
                if let Some(id) = self.session_for_device(&device) {
                    self.session_input(id, SessionInput::GroupStarted { group_if, role });
                } else if let Some(p2p) = self.p2p.clone() {
                    tracing::warn!(%device, %group_if, "removing a P2P group no session asked for");
                    tokio::spawn(async move {
                        if let Err(error) = p2p.remove_group(&device, &group_if).await {
                            tracing::warn!(%device, %group_if, %error, "failed to remove unexpected P2P group");
                        }
                    });
                }
            }
            P2pEvent::GroupFinished { device, group_if } => {
                if let Some(id) = self.session_for_device(&device) {
                    self.session_input(id, SessionInput::GroupFinished { group_if });
                }
            }
            P2pEvent::WpsFailed { device } => {
                if let Some(id) = self.session_for_device(&device) {
                    self.session_input(id, SessionInput::WpsFailed);
                }
            }
        }
    }

    fn save_formed_persistent_group(
        &self,
        device: &InterfaceName,
        role: P2pRole,
        ssid: Ssid,
        go_address: MacAddress,
        psk: Secret,
    ) {
        let peer = self
            .session_for_device(device)
            .and_then(|id| self.sessions.get(&id))
            .and_then(|s| s.machine.peer());
        let fallback_name = peer
            .and_then(|addr| {
                self.devices
                    .get(device)
                    .and_then(|d| d.peers.get(&addr))
                    .map(|p| p.name.clone())
            })
            .unwrap_or_default();
        if let Some(exec) = &self.group_exec {
            exec.submit(kestrel_catalog::FormedP2pGroup {
                role,
                ssid,
                go_address,
                peer,
                fallback_name,
                psk,
                at: unix_now(),
            });
        }
    }

    fn incoming_invitation(
        &mut self,
        device: InterfaceName,
        peer: MacAddress,
        go_address: MacAddress,
        persistent: bool,
    ) {
        if !persistent {
            return;
        }
        let Some(entry) = self.devices.get(&device) else {
            return;
        };
        if entry.session.is_some()
            || entry.hotspot.state().is_active_or_starting()
            || !self.radio_usable()
        {
            return;
        }
        let Some(group) = self.catalog.find_p2p_group_for_invitation(go_address, peer) else {
            return;
        };
        let Some(agent) = self.agent.clone() else {
            return;
        };
        let scope = Arc::downgrade(&entry.authorization);
        if !self.pending_peer_auth.insert((device.clone(), peer)) {
            return;
        }
        let request = PeerRequest {
            device: device.clone(),
            peer,
            peer_name: entry.peers.get(&peer).map(|p| p.name.clone()),
            method: RequestedMethod::PushButton,
        };
        let tx = self.tx.clone();
        let timeout = self.config.agent_timeout;
        let group_id = group.id;
        tokio::spawn(async move {
            let accepted = tokio::time::timeout(timeout, agent.authorize_peer(request))
                .await
                .ok()
                .flatten()
                .is_some();
            let _ = tx.send(Msg::IncomingInvitationAuthorized {
                scope,
                device,
                peer,
                group_id,
                accepted,
            });
        });
    }

    fn incoming_request(
        &mut self,
        device: InterfaceName,
        peer: MacAddress,
        method: RequestedMethod,
    ) {
        let Some(entry) = self.devices.get(&device) else {
            return;
        };
        if entry.session.is_some()
            || entry.hotspot.state().is_active_or_starting()
            || !self.radio_usable()
        {
            return;
        }
        let Some(agent) = self.agent.clone() else {
            tracing::info!(%device, %peer, "incoming P2P request declined: no agent registered");
            return;
        };
        let scope = Arc::downgrade(&entry.authorization);
        if !self.pending_peer_auth.insert((device.clone(), peer)) {
            return;
        }
        let request = PeerRequest {
            device: device.clone(),
            peer,
            peer_name: entry.peers.get(&peer).map(|p| p.name.clone()),
            method,
        };
        let tx = self.tx.clone();
        let timeout = self.config.agent_timeout;
        tokio::spawn(async move {
            let method = if let Ok(method) =
                tokio::time::timeout(timeout, agent.authorize_peer(request)).await
            {
                method
            } else {
                tracing::warn!(%device, %peer, "agent did not authorize peer in time");
                None
            };
            let _ = tx.send(Msg::IncomingAuthorized {
                scope,
                device,
                peer,
                method,
            });
        });
    }

    pub(super) fn on_incoming_authorized(
        &mut self,
        device: &InterfaceName,
        peer: MacAddress,
        method: Option<WpsMethod>,
    ) {
        if let Some(method) = method {
            if let Err(error) = self.create_session(device, peer, method, None, false, true) {
                tracing::warn!(%device, %peer, %error, "cannot accept P2P request");
            }
        } else {
            tracing::info!(%device, %peer, "P2P request rejected by the agent");
        }
    }
}

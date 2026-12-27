// SPDX-License-Identifier: LGPL-2.1-or-later

//! Route control requests and acknowledge admission to the coordinator.

use super::{DeviceJob, RadioCoordinator, Reply, Request};
use crate::error::ControllerError;
use crate::snapshot::ControllerEvent;
use kestrel_machines::hotspot::HotspotInput;
use kestrel_machines::p2p::SessionInput;
use kestrel_machines::station::StationInput;
use kestrel_model::InterfaceName;
use kestrel_ports::p2p::{DiscoveryId, P2pDeviceConfig};

impl RadioCoordinator {
    pub(super) fn on_request(&mut self, request: Request) {
        match request {
            Request::Devices(..)
            | Request::Device(..)
            | Request::ConnectionStatus(..)
            | Request::Scan(..)
            | Request::Connect(..)
            | Request::Disconnect(..)
            | Request::SetAutoconnect(..)
            | Request::StartHotspot { .. }
            | Request::StopHotspot(..) => self.on_device_request(request),
            Request::RadioSnapshot(..)
            | Request::WirelessEnabled(..)
            | Request::SetWirelessEnabled(..)
            | Request::WirelessHardwareEnabled(..)
            | Request::SetHardwareEnabled(..)
            | Request::SetSuspended(..)
            | Request::OnlineState(..)
            | Request::DefaultDevice(..)
            | Request::SetAgent(..) => self.on_radio_request(request),
            other => self.on_p2p_request(other),
        }
    }

    fn require_station(&self, name: &InterfaceName) -> Result<(), ControllerError> {
        self.require_enabled_device(name)?;
        let device = &self.devices[name];
        if !device.info.capabilities.station {
            return Err(ControllerError::NotSupported(format!(
                "{name} cannot join Wi-Fi networks"
            )));
        }
        if device.hotspot.state().is_active_or_starting() {
            return Err(ControllerError::Busy(format!(
                "{name} is running a hotspot"
            )));
        }
        Ok(())
    }

    fn on_device_request(&mut self, request: Request) {
        match request {
            Request::Devices(reply) => {
                let _ = reply.send(
                    self.devices
                        .values()
                        .map(|device| self.device_snapshot(device))
                        .collect(),
                );
            }
            Request::Device(name, reply) => {
                let _ = reply.send(
                    self.devices
                        .get(&name)
                        .map(|device| self.device_snapshot(device)),
                );
            }
            Request::ConnectionStatus(device, profile, reply) => {
                let result = self
                    .devices
                    .get(&device)
                    .map(|entry| entry.station.connection_status(profile))
                    .ok_or_else(|| ControllerError::NoSuchDevice(device.to_string()));
                let _ = reply.send(result);
            }
            Request::Scan(device, reply) => {
                let result = self.require_station(&device).map(|()| {
                    let generation = self.devices[&device].station.scan_generation();
                    self.station_input(&device, StationInput::Scan);
                    generation.saturating_add(1)
                });
                let _ = reply.send(result);
            }
            Request::Connect(device, profile, reply) => {
                self.sync_profiles_if_stale();
                let result = self.require_station(&device).and_then(|()| {
                    self.catalog.profile(profile)?;
                    self.station_input(&device, StationInput::Connect(profile));
                    Ok(())
                });
                let _ = reply.send(result);
            }
            Request::Disconnect(device, reply) => {
                let result = self.require_enabled_device(&device);
                if result.is_ok() {
                    self.station_input(&device, StationInput::Disconnect);
                }
                let _ = reply.send(result);
            }
            Request::SetAutoconnect(device, enabled, reply) => {
                let result = self.require_enabled_device(&device);
                if result.is_ok() {
                    self.station_input(&device, StationInput::SetAutoconnect(enabled));
                }
                let _ = reply.send(result);
            }
            Request::StartHotspot {
                device,
                config,
                secret,
                reply,
            } => {
                let _ = reply.send(self.start_hotspot(&device, config, secret));
            }
            Request::StopHotspot(device, reply) => {
                let result = if self.devices.contains_key(&device) {
                    self.hotspot_input(&device, HotspotInput::Stop);
                    Ok(())
                } else {
                    Err(ControllerError::NoSuchDevice(device.to_string()))
                };
                let _ = reply.send(result);
            }
            _ => unreachable!("handled by on_request"),
        }
    }

    fn on_radio_request(&mut self, request: Request) {
        match request {
            Request::RadioSnapshot(reply) => {
                let _ = reply.send(self.radio_snapshot());
            }
            Request::WirelessEnabled(reply) => {
                let _ = reply.send(self.wireless_enabled);
            }
            Request::SetWirelessEnabled(enabled, reply) => {
                self.handle_set_wireless_enabled(enabled, reply);
            }
            Request::WirelessHardwareEnabled(reply) => {
                let _ = reply.send(self.hardware_enabled);
            }
            Request::SetHardwareEnabled(enabled, reply) => {
                self.apply_hardware_enabled(enabled);
                let _ = reply.send(());
            }
            Request::SetSuspended(suspended, reply) => {
                self.apply_suspended(suspended);
                let _ = reply.send(());
            }
            Request::OnlineState(reply) => {
                let _ = reply.send(self.online_state());
            }
            Request::DefaultDevice(reply) => {
                let _ = reply.send(self.default_device());
            }
            Request::SetAgent(agent, reply) => {
                tracing::info!(registered = agent.is_some(), "agent changed");
                self.invalidate_authorizations();
                self.agent = agent;
                let _ = reply.send(());
            }
            _ => unreachable!("handled by on_request"),
        }
    }

    fn handle_set_wireless_enabled(&mut self, enabled: bool, reply: Reply<()>) {
        if enabled != self.wireless_enabled {
            tracing::info!(enabled, "wireless toggled");
            self.wireless_enabled = enabled;
            self.emit(ControllerEvent::WirelessEnabled(enabled));
            self.broadcast_station(&StationInput::SetEnabled(enabled));
            if !enabled {
                self.quiesce_radio();
            }
        }
        if let Some(exec) = &self.state_exec {
            exec.submit((enabled, reply));
        } else {
            let _ = reply.send(Err(ControllerError::Stopped));
        }
    }

    fn on_p2p_request(&mut self, request: Request) {
        match request {
            Request::P2pFind(..)
            | Request::P2pStopFind(..)
            | Request::P2pSetWfdSubelements(..)
            | Request::Peers(..) => self.on_p2p_discovery_request(request),
            other => self.on_p2p_session_request(other),
        }
    }

    fn on_p2p_discovery_request(&mut self, request: Request) {
        match request {
            Request::P2pFind(device, timeout, reply) => match self.require_p2p_device(&device) {
                Ok(_) => {
                    if self
                        .devices
                        .get(&device)
                        .is_some_and(|d| d.hotspot.state().is_active_or_starting())
                    {
                        let _ = reply.send(Err(ControllerError::Busy(format!(
                            "{device} has an active hotspot"
                        ))));
                        return;
                    }
                    self.expire_discoveries();
                    let id = DiscoveryId(self.next_find);
                    self.next_find += 1;
                    self.update_discovery(&device, |state| {
                        state.find(tokio::time::Instant::now(), id, timeout, reply)
                    });
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            Request::P2pStopFind(device, reply) => match self.require_p2p_device(&device) {
                Ok(_) => self.update_discovery(&device, |state| state.stop(reply)),
                Err(ControllerError::WirelessDisabled)
                    if self.devices[&device].info.capabilities.p2p =>
                {
                    let _ = reply.send(Ok(()));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            Request::P2pSetWfdSubelements(device, wfd_subelements, reply) => {
                match self.require_p2p_device(&device) {
                    Ok(p2p) => {
                        let config = P2pDeviceConfig {
                            device_name: self.config.p2p_device_name.clone(),
                            wfd_subelements,
                        };
                        self.devices[&device].exec.submit(DeviceJob::ConfigureP2p {
                            p2p,
                            device,
                            config,
                            reply: Some(reply),
                        });
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Request::Peers(device, reply) => {
                let result = self
                    .require_p2p_device(&device)
                    .map(|_| self.devices[&device].peers.values().cloned().collect());
                let _ = reply.send(result);
            }
            _ => unreachable!("handled by on_p2p_request"),
        }
    }

    fn on_p2p_session_request(&mut self, request: Request) {
        match request {
            Request::P2pConnect {
                device,
                peer,
                method,
                go_intent,
                persistent,
                reply,
            } => {
                let _ = reply
                    .send(self.create_session(&device, peer, method, go_intent, persistent, false));
            }
            Request::P2pStartGroup {
                device,
                frequency,
                persistent,
                reply,
            } => {
                let _ = reply.send(self.create_autonomous_session(&device, frequency, persistent));
            }
            Request::P2pConnectPersistent {
                device,
                group,
                peer,
                frequency,
                reply,
            } => {
                let _ = reply
                    .send(self.create_persistent_session(&device, group, peer, frequency, false));
            }
            Request::P2pStartPersistentGroup {
                device,
                group,
                frequency,
                reply,
            } => {
                let _ = reply
                    .send(self.create_persistent_autonomous_session(&device, group, frequency));
            }
            Request::Sessions(reply) => {
                let _ = reply.send(
                    self.sessions
                        .iter()
                        .map(|(id, s)| Self::session_snapshot(*id, s))
                        .collect(),
                );
            }
            Request::Session(id, reply) => {
                let _ = reply.send(
                    self.sessions
                        .get(&id)
                        .map(|s| Self::session_snapshot(id, s)),
                );
            }
            Request::CloseSession(id, reply) => {
                if self.sessions.contains_key(&id) {
                    self.session_input(id, SessionInput::Close);
                    let _ = reply.send(Ok(()));
                } else {
                    let _ = reply.send(Err(ControllerError::NoSuchSession(id)));
                }
            }
            _ => unreachable!("handled by on_p2p_request"),
        }
    }
}

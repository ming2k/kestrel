// SPDX-License-Identifier: LGPL-2.1-or-later

//! Station lifecycle driver: executes [`StationCommand`]s against `WlanProvider`,
//! `L3Provider`, `Catalog`, and `Agent`, and logs connection outcomes.

use std::sync::{Arc, Weak};
use std::time::Duration;

use kestrel_catalog::Catalog;
use kestrel_machines::station::{
    StationCommand, StationCommandKind, StationSnapshot, StationState,
};
use kestrel_model::{
    FailureReason, InterfaceName, L3Config, MacAddress, ProfileId, ProfileSecrets, SecretKey,
    WifiProfile,
};
use kestrel_ports::PortError;
use kestrel_ports::agent::{Agent, SecretRequest};
use kestrel_ports::l3::{L3Intent, L3Provider};
use kestrel_ports::wlan::{AssociationId, ConnectRequest, EnterpriseConnect, ScanId, WlanProvider};
use tokio::sync::mpsc;

use crate::l3;
use crate::radio::Msg;

#[derive(Debug)]
pub(crate) enum StationJob {
    Scan {
        device: InterfaceName,
        id: ScanId,
        frequency: Option<u32>,
    },
    Associate {
        device: InterfaceName,
        id: AssociationId,
        profile: Box<WifiProfile>,
        bssid: Option<MacAddress>,
    },
    Disassociate {
        device: InterfaceName,
    },
    BindL3 {
        device: InterfaceName,
        intent: L3Intent,
    },
    UnbindL3 {
        device: InterfaceName,
    },
}

#[derive(Clone)]
pub(crate) struct StationExecContext {
    pub(crate) wlan: Arc<dyn WlanProvider>,
    pub(crate) l3: Arc<dyn L3Provider>,
    pub(crate) catalog: Catalog,
    pub(crate) tx: mpsc::UnboundedSender<Msg>,
}

fn fail(
    scope: &Weak<()>,
    tx: &mpsc::UnboundedSender<Msg>,
    device: &InterfaceName,
    command: StationCommandKind,
    reason: FailureReason,
) {
    let _ = tx.send(Msg::StationFailed {
        scope: scope.clone(),
        device: device.clone(),
        command,
        reason,
    });
}

pub(crate) async fn execute_job(ctx: &StationExecContext, job: StationJob, scope: &Weak<()>) {
    // A request can expire while waiting behind other work on this radio.
    // Cleanup still owns resources acquired by an earlier request.
    if scope.strong_count() == 0
        && !matches!(
            job,
            StationJob::Disassociate { .. } | StationJob::UnbindL3 { .. }
        )
    {
        return;
    }
    match job {
        StationJob::Scan {
            device,
            id,
            frequency,
        } => {
            if let Err(error) = ctx.wlan.start_scan(&device, id, frequency).await {
                let command = if frequency.is_some() {
                    StationCommandKind::ScanFrequency
                } else {
                    StationCommandKind::Scan
                };
                tracing::warn!(%device, ?frequency, %error, "scan request failed");
                fail(scope, &ctx.tx, &device, command, error.into());
            }
        }
        StationJob::Associate {
            device,
            id,
            profile,
            bssid,
        } => {
            if let Err((command, reason)) =
                associate(ctx, &device, id, *profile, bssid, scope).await
            {
                fail(scope, &ctx.tx, &device, command, reason);
            }
        }
        StationJob::Disassociate { device } => {
            if let Err(error) = ctx.wlan.disconnect(&device).await {
                tracing::warn!(%device, %error, "disassociation failed; the sweep will retry");
                fail(
                    scope,
                    &ctx.tx,
                    &device,
                    StationCommandKind::Disassociate,
                    error.into(),
                );
            }
        }
        StationJob::BindL3 { device, intent } => {
            if let Err(reason) = l3::bind_intent(&*ctx.l3, &device, &intent).await {
                fail(scope, &ctx.tx, &device, StationCommandKind::BindL3, reason);
            }
        }
        StationJob::UnbindL3 { device } => {
            if let Err(reason) = l3::unbind(&*ctx.l3, None, &device).await {
                fail(
                    scope,
                    &ctx.tx,
                    &device,
                    StationCommandKind::UnbindL3,
                    reason,
                );
            }
        }
    }
}

async fn associate(
    ctx: &StationExecContext,
    device: &InterfaceName,
    id: AssociationId,
    profile: WifiProfile,
    bssid: Option<MacAddress>,
    scope: &Weak<()>,
) -> Result<(), (StationCommandKind, FailureReason)> {
    let secrets = load_station_secrets(&ctx.catalog, &profile)
        .await
        .map_err(|reason| (StationCommandKind::Associate, reason))?;
    // Secret unsealing may have outlived the association request.
    if scope.strong_count() == 0 {
        return Ok(());
    }
    let enterprise = resolve_enterprise(&ctx.catalog, &profile)
        .map_err(|reason| (StationCommandKind::Associate, reason))?;

    let request = ConnectRequest {
        id,
        ssid: profile.ssid.clone(),
        security: profile.security,
        secrets,
        enterprise,
        hidden: profile.hidden,
        bssid,
    };
    tracing::info!(%device, profile = %profile.id, ssid = %profile.ssid, "associating");
    ctx.wlan.connect(device, request).await.map_err(|error| {
        tracing::warn!(%device, %error, "association request failed");
        (StationCommandKind::Associate, error.into())
    })
}

async fn load_station_secrets(
    catalog: &Catalog,
    profile: &WifiProfile,
) -> Result<ProfileSecrets, FailureReason> {
    if !profile.security.needs_secret() {
        return Ok(ProfileSecrets::default());
    }
    match catalog.load_secret(SecretKey::Profile(profile.id)).await {
        Ok(Some(secrets)) if secrets.satisfies(profile) => Ok(secrets),
        Ok(_) => Err(FailureReason::SecretsRequired),
        Err(PortError::CorruptSecret(reason)) => {
            tracing::warn!(
                profile = %profile.id,
                %reason,
                "stored secret cannot be unsealed; requesting a fresh secret"
            );
            Err(FailureReason::SecretsRequired)
        }
        Err(error) => {
            tracing::error!(profile = %profile.id, %error, "cannot read secret");
            Err(error.into())
        }
    }
}

fn resolve_enterprise(
    catalog: &Catalog,
    profile: &WifiProfile,
) -> Result<Option<EnterpriseConnect>, FailureReason> {
    let Some(config) = &profile.enterprise else {
        return Ok(None);
    };
    let ca_cert_pem = match config.ca_cert {
        Some(id) => {
            let cert = catalog
                .certificate(id)
                .map_err(|_| FailureReason::Backend(format!("CA certificate {id} is missing")))?;
            Some(cert.pem.as_bytes().to_vec())
        }
        None => None,
    };
    let client_cert_pem = match config.client_cert {
        Some(id) => {
            let cert = catalog.certificate(id).map_err(|_| {
                FailureReason::Backend(format!("client certificate {id} is missing"))
            })?;
            Some(cert.pem.as_bytes().to_vec())
        }
        None => None,
    };
    Ok(Some(EnterpriseConnect {
        config: config.clone(),
        ca_cert_pem,
        client_cert_pem,
    }))
}

pub(crate) fn plan_job(
    catalog: &Catalog,
    tx: &mpsc::UnboundedSender<Msg>,
    device: &InterfaceName,
    command: &StationCommand,
    scope: &Weak<()>,
    association_id: Option<AssociationId>,
) -> Option<StationJob> {
    match command {
        StationCommand::Associate { profile, bssid } => {
            if let Ok(profile) = catalog.profile(*profile) {
                Some(StationJob::Associate {
                    id: association_id.expect("new association owns an ID"),
                    device: device.clone(),
                    profile: Box::new(profile),
                    bssid: *bssid,
                })
            } else {
                fail(
                    scope,
                    tx,
                    device,
                    StationCommandKind::Associate,
                    FailureReason::Backend("profile vanished".to_owned()),
                );
                None
            }
        }
        StationCommand::Disassociate => Some(StationJob::Disassociate {
            device: device.clone(),
        }),
        StationCommand::BindL3 { profile } => {
            let l3 = catalog.profile(*profile).ok().map(|p| p.l3);
            let intent = match l3 {
                Some(L3Config::Dhcp { ipv6 }) => L3Intent::DhcpClient {
                    ipv6,
                    anonymize: false,
                    required_for_online: true,
                },
                Some(L3Config::Static(config)) => L3Intent::Static(config),
                Some(L3Config::Unmanaged) | None => {
                    fail(
                        scope,
                        tx,
                        device,
                        StationCommandKind::BindL3,
                        FailureReason::Backend("no managed L3 for profile".to_owned()),
                    );
                    return None;
                }
            };
            Some(StationJob::BindL3 {
                device: device.clone(),
                intent,
            })
        }
        StationCommand::UnbindL3 => Some(StationJob::UnbindL3 {
            device: device.clone(),
        }),
        StationCommand::StartTimer { kind, token, after } => {
            let tx = tx.clone();
            let device = device.clone();
            let kind = *kind;
            let token = *token;
            let after = *after;
            let scope = scope.clone();
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let _ = tx.send(Msg::StationTimer {
                    scope,
                    device,
                    kind,
                    token,
                });
            });
            None
        }
        StationCommand::Scan
        | StationCommand::ScanFrequency(_)
        | StationCommand::RequestSecrets { .. }
        | StationCommand::RecordConnected { .. } => {
            unreachable!("handled directly by coordinator")
        }
    }
}

pub(crate) fn spawn_secret_prompt(
    catalog: Catalog,
    agent: Option<Arc<dyn Agent>>,
    tx: mpsc::UnboundedSender<Msg>,
    timeout: Duration,
    request: SecretRequest,
    scope: Weak<()>,
) {
    let id = request.profile;
    tokio::spawn(async move {
        let answer = if let Some(agent) = agent {
            tokio::time::timeout(timeout, agent.request_secret(request)).await
        } else {
            tracing::info!(profile = %id, "secrets required but no agent is registered");
            Ok(None)
        };
        if scope.strong_count() == 0 {
            return;
        }
        match answer {
            Ok(Some(secret)) => {
                catalog
                    .supply_agent_secret_if(id, secret, || scope.strong_count() != 0)
                    .await;
            }
            Ok(None) => catalog.notify_secrets_unavailable(id),
            Err(_) => {
                tracing::warn!(profile = %id, "agent did not answer in time");
                catalog.notify_secrets_unavailable(id);
            }
        }
        let _ = tx.send(Msg::SecretPromptFinished(id, scope));
    });
}

#[derive(Debug)]
pub(crate) struct MarkConnectedJob {
    pub(crate) id: ProfileId,
    pub(crate) at: u64,
}

pub(crate) async fn execute_mark_connected(catalog: Catalog, job: MarkConnectedJob) {
    if let Err(error) = catalog.mark_profile_connected(job.id, job.at).await {
        tracing::warn!(profile = %job.id, %error, "cannot record connection time");
    }
}

pub(crate) fn log_connected(catalog: &Catalog, device: &InterfaceName, id: ProfileId) {
    if let Ok(profile) = catalog.profile(id) {
        tracing::info!(
            %device,
            ssid = %profile.ssid,
            profile = %id,
            outcome = "connected",
            "station connected"
        );
    }
}

pub(crate) fn log_transition(
    catalog: &Catalog,
    device: &InterfaceName,
    before: &StationSnapshot,
    after: &StationSnapshot,
) {
    // A failed attempt may immediately start a different profile. Both
    // failures and disconnects belong to the profile we just left.
    let Some(id) = before.state.profile().or(after.state.profile()) else {
        return;
    };
    let Ok(profile) = catalog.profile(id) else {
        return;
    };
    if let Some(failure) = &after.last_failure
        && before.last_failure.as_ref() != Some(failure)
    {
        tracing::warn!(
            %device,
            ssid = %profile.ssid,
            profile = %id,
            outcome = "failed",
            failure = failure.code(),
            detail = %failure,
            "station connection failed"
        );
    } else if matches!(before.state, StationState::Connected { .. })
        && !matches!(after.state, StationState::Connected { .. })
        && matches!(
            after.state,
            StationState::Idle | StationState::Disabled | StationState::Waiting { .. }
        )
    {
        tracing::info!(
            %device,
            ssid = %profile.ssid,
            profile = %id,
            outcome = "disconnected",
            "station disconnected"
        );
    }
}

#[cfg(test)]
mod tests {
    use kestrel_catalog::CatalogStores;
    use kestrel_model::{Ipv6Mode, ProfileSecurity, Ssid};
    use kestrel_testkit::{
        FakeL3, FakeWlan, MemoryCerts, MemoryP2pGroups, MemoryProfiles, MemorySecrets, WlanCall,
    };

    use super::*;

    #[tokio::test]
    async fn expired_station_jobs_only_run_cleanup() {
        let wlan = FakeWlan::new();
        let l3 = FakeL3::new();
        let device = wlan.add_device("wlan0");
        let catalog = Catalog::open(CatalogStores {
            profiles: Arc::new(MemoryProfiles::default()),
            secrets: Arc::new(MemorySecrets::default()),
            certs: Arc::new(MemoryCerts::default()),
            p2p_groups: Arc::new(MemoryP2pGroups::default()),
        })
        .await
        .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let ctx = StationExecContext {
            wlan: Arc::new(wlan.clone()),
            l3: Arc::new(l3.clone()),
            catalog,
            tx,
        };
        let expired = Weak::new();
        for job in [
            StationJob::Scan {
                device: device.clone(),
                id: ScanId(1),
                frequency: None,
            },
            StationJob::Scan {
                device: device.clone(),
                id: ScanId(1),
                frequency: Some(2412),
            },
            StationJob::Associate {
                device: device.clone(),
                id: AssociationId(1),
                profile: Box::new(WifiProfile::new(
                    Ssid::new("cafe").unwrap(),
                    ProfileSecurity::Open,
                )),
                bssid: None,
            },
            StationJob::BindL3 {
                device: device.clone(),
                intent: L3Intent::DhcpClient {
                    ipv6: Ipv6Mode::Auto,
                    anonymize: false,
                    required_for_online: true,
                },
            },
            StationJob::UnbindL3 {
                device: device.clone(),
            },
            StationJob::Disassociate {
                device: device.clone(),
            },
        ] {
            execute_job(&ctx, job, &expired).await;
        }
        assert_eq!(l3.history(), [(device.clone(), None)]);
        assert_eq!(wlan.calls(), [WlanCall::Disconnect(device)]);
        assert!(rx.try_recv().is_err());
    }
}

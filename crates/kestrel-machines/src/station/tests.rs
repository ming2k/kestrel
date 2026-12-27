// SPDX-License-Identifier: LGPL-2.1-or-later

use std::time::{Duration, Instant};

use kestrel_model::{
    Bss, FailureReason, L3Config, MacAddress, ProfileId, ProfileSecurity, Security, Ssid,
    WifiProfile,
};
use proptest::prelude::*;

use super::*;

fn profile(ssid: &str, priority: i32) -> WifiProfile {
    let mut profile = WifiProfile::new(Ssid::new(ssid).unwrap(), ProfileSecurity::WpaPersonal);
    profile.priority = priority;
    profile
}

fn bss(ssid: &str, signal: i16) -> Bss {
    Bss {
        ssid: Ssid::new(ssid).unwrap(),
        bssid: MacAddress::from_octets([2, 0, 0, 0, 0, 1]),
        frequency: 2412,
        signal,
        security: Security::Wpa2Psk,
    }
}

/// Test harness: a station plus a model of the external resources implied
/// by the commands it emitted.
struct Harness {
    now: Instant,
    station: Station,
    log: Vec<StationCommand>,
    timers: Vec<(StationTimer, TimerToken, Instant)>,
    associated: u32,
    bound: u32,
}

impl Harness {
    fn new() -> Self {
        Self {
            now: Instant::now(),
            station: Station::new(StationConfig::default()),
            log: Vec::new(),
            timers: Vec::new(),
            associated: 0,
            bound: 0,
        }
    }

    fn send(&mut self, input: StationInput) -> Vec<StationCommand> {
        let commands = self.station.handle(self.now, input);
        for command in &commands {
            match command {
                StationCommand::Associate { .. } => {
                    assert_eq!(self.associated, 0, "double association: {commands:?}");
                    self.associated += 1;
                }
                StationCommand::Disassociate => {
                    assert_eq!(self.bound, 0, "disassociated before unbinding L3");
                    assert_eq!(self.associated, 1, "disassociate without association");
                    self.associated -= 1;
                }
                StationCommand::BindL3 { .. } => {
                    assert_eq!(self.associated, 1, "L3 bound without association");
                    assert_eq!(self.bound, 0, "double L3 binding");
                    self.bound += 1;
                }
                StationCommand::UnbindL3 => {
                    assert_eq!(self.bound, 1, "unbind without binding");
                    self.bound -= 1;
                }
                StationCommand::StartTimer { kind, token, after } => {
                    self.timers.push((*kind, *token, self.now + *after));
                }
                _ => {}
            }
        }
        assert_eq!(
            u32::try_from(self.station.held().len()).unwrap(),
            self.associated + self.bound,
            "held list diverged from emitted commands"
        );
        self.log.extend(commands.iter().cloned());
        commands
    }

    /// Advances time and fires every due timer, in order.
    fn advance(&mut self, by: Duration) {
        let until = self.now + by;
        loop {
            self.timers.sort_by_key(|(_, _, at)| *at);
            let Some(index) = self.timers.iter().position(|(_, _, at)| *at <= until) else {
                break;
            };
            let (kind, token, at) = self.timers.remove(index);
            self.now = self.now.max(at);
            self.send(StationInput::Timer { kind, token });
        }
        self.now = until;
    }

    fn state(&self) -> &StationState {
        self.station.state()
    }
}

fn enabled_with(profiles: Vec<WifiProfile>) -> Harness {
    let mut h = Harness::new();
    h.send(StationInput::ProfilesChanged(profiles));
    h.send(StationInput::SetEnabled(true));
    h
}

#[test]
fn autoconnect_scans_then_connects_to_best_candidate() {
    let home = profile("home", 10);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe]);
    assert!(h.log.contains(&StationCommand::Scan));
    let commands = h.send(StationInput::ScanFinished(Ok(vec![
        bss("cafe", -30),
        bss("home", -70),
    ])));
    assert!(commands.contains(&StationCommand::Associate {
        profile: home.id,
        bssid: None
    }));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    assert_eq!(h.state(), &StationState::ConfiguringL3 { profile: home.id });
    let commands = h.send(StationInput::L3Ready);
    assert!(commands.contains(&StationCommand::RecordConnected { profile: home.id }));
    assert!(matches!(h.state(), StationState::Connected { profile, .. } if *profile == home.id));
}

#[test]
fn unmanaged_l3_skips_binding() {
    let mut home = profile("home", 0);
    home.l3 = L3Config::Unmanaged;
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    let commands = h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    assert!(
        !commands
            .iter()
            .any(|c| matches!(c, StationCommand::BindL3 { .. }))
    );
    assert!(matches!(h.state(), StationState::Connected { .. }));
}

#[test]
fn no_candidate_backs_off_rescans() {
    let mut h = enabled_with(vec![profile("home", 0)]);
    h.send(StationInput::ScanFinished(Ok(vec![])));
    assert_eq!(h.state(), &StationState::Idle);
    let scans_before = h.log.iter().filter(|c| **c == StationCommand::Scan).count();
    h.advance(Duration::from_secs(9));
    assert_eq!(
        h.log.iter().filter(|c| **c == StationCommand::Scan).count(),
        scans_before
    );
    h.advance(Duration::from_secs(2));
    assert_eq!(
        h.log.iter().filter(|c| **c == StationCommand::Scan).count(),
        scans_before + 1
    );
    // The next empty result doubles the delay.
    h.send(StationInput::ScanFinished(Ok(vec![])));
    h.advance(Duration::from_secs(19));
    assert_eq!(
        h.log.iter().filter(|c| **c == StationCommand::Scan).count(),
        scans_before + 1
    );
    h.advance(Duration::from_secs(2));
    assert_eq!(
        h.log.iter().filter(|c| **c == StationCommand::Scan).count(),
        scans_before + 2
    );
}

#[test]
fn auth_failure_requests_secrets_and_never_retries_blindly() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    let commands = h.send(StationInput::AuthFailed);
    assert!(commands.contains(&StationCommand::Disassociate));
    assert!(commands.contains(&StationCommand::RequestSecrets { profile: home.id }));
    assert_eq!(h.state(), &StationState::Idle);
    assert_eq!(
        h.station.snapshot().last_failure,
        Some(FailureReason::AuthFailed)
    );
    // Without new secrets, nothing retries.
    h.advance(Duration::from_secs(3600));
    assert!(
        !h.log
            .iter()
            .skip_while(|c| !matches!(c, StationCommand::RequestSecrets { .. }))
            .any(|c| matches!(c, StationCommand::Associate { .. }))
    );
    // New secrets retry immediately.
    let commands = h.send(StationInput::SecretsUpdated(home.id));
    assert!(commands.contains(&StationCommand::Associate {
        profile: home.id,
        bssid: None
    }));
}

#[test]
fn manual_attempt_takes_over_autoconnect_and_retries_until_exhausted() {
    let home = profile("home", 10);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![
        bss("home", -50),
        bss("cafe", -60),
    ])));
    assert_eq!(h.send(StationInput::Connect(home.id)), []);
    // Three association timeouts for `home`.
    h.advance(Duration::from_secs(31));
    assert!(
        matches!(h.state(), StationState::Waiting { profile, attempt: 1 } if *profile == home.id)
    );
    h.advance(Duration::from_secs(2));
    assert!(
        matches!(h.state(), StationState::Associating { profile, attempt: 2 } if *profile == home.id)
    );
    h.advance(Duration::from_secs(31));
    h.advance(Duration::from_secs(4));
    assert!(
        matches!(h.state(), StationState::Associating { profile, attempt: 3 } if *profile == home.id)
    );
    h.advance(Duration::from_secs(31));
    // By now the old scan is too old to use for autoconnect.
    assert!(h.station.snapshot().scanning);
    assert_eq!(h.station.snapshot().retry_at, None);
    h.send(StationInput::ScanFinished(Ok(vec![
        bss("home", -45),
        bss("cafe", -60),
    ])));
    assert!(
        matches!(h.state(), StationState::Associating { profile, .. } if *profile == cafe.id),
        "{:?}",
        h.state()
    );
}

#[test]
fn link_loss_has_a_grace_period() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    let commands = h.send(StationInput::LinkDisconnected);
    assert!(
        commands
            .iter()
            .all(|c| matches!(c, StationCommand::StartTimer { .. }))
    );
    assert_eq!(h.state(), &StationState::Reconnecting { profile: home.id });
    h.advance(Duration::from_secs(5));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    assert!(matches!(h.state(), StationState::Connected { .. }));
    // A second loss without recovery tears down and retries.
    h.send(StationInput::LinkDisconnected);
    h.advance(Duration::from_secs(11));
    assert_eq!(
        h.station.snapshot().last_failure,
        Some(FailureReason::LinkLost)
    );
    assert!(matches!(h.state(), StationState::Waiting { .. }));
    assert_eq!(h.associated + h.bound, 0);
}

#[test]
fn autoconnect_can_be_disabled_and_resumed_without_a_teardown() {
    let home = profile("home", 0);
    let mut h = Harness::new();
    h.send(StationInput::SetEnabled(true));
    h.send(StationInput::ProfilesChanged(vec![home]));
    h.send(StationInput::SetAutoconnect(false));
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    assert_eq!(h.state(), &StationState::Idle);
    assert!(h.station.snapshot().autoconnect_held);
    h.send(StationInput::SetAutoconnect(true));
    assert!(matches!(h.state(), StationState::Associating { .. }));
}

#[test]
fn user_disconnect_holds_autoconnect_until_explicit_connect() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    let commands = h.send(StationInput::Disconnect);
    assert_eq!(
        commands,
        vec![StationCommand::UnbindL3, StationCommand::Disassociate]
    );
    h.send(StationInput::Measurements(vec![bss("home", -50)]));
    h.advance(Duration::from_secs(3600));
    assert_eq!(h.state(), &StationState::Idle);
    h.send(StationInput::Connect(home.id));
    assert!(matches!(h.state(), StationState::Associating { .. }));
}

#[test]
fn switching_profiles_releases_in_reverse_order_first() {
    let home = profile("home", 0);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -40)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    let commands = h.send(StationInput::Connect(cafe.id));
    let kinds: Vec<_> = commands
        .iter()
        .filter(|c| !matches!(c, StationCommand::StartTimer { .. }))
        .cloned()
        .collect();
    assert_eq!(
        kinds,
        vec![
            StationCommand::UnbindL3,
            StationCommand::Disassociate,
            StationCommand::Associate {
                profile: cafe.id,
                bssid: None
            },
        ]
    );
    // A stale link-up for the old network is ignored.
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    assert!(matches!(h.state(), StationState::Associating { profile, .. } if *profile == cafe.id));
}

#[test]
fn deleting_the_active_profile_disconnects() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -40)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::ProfilesChanged(vec![]));
    assert_eq!(h.state(), &StationState::Idle);
    assert_eq!(h.associated + h.bound, 0);
}

#[test]
fn editing_the_active_profile_reconnects_but_renaming_does_not() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -40)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    let mut renamed = home.clone();
    renamed.name = "Home".into();
    let commands = h.send(StationInput::ProfilesChanged(vec![renamed.clone()]));
    assert!(commands.is_empty(), "{commands:?}");
    let mut edited = renamed;
    edited.l3 = L3Config::Unmanaged;
    let commands = h.send(StationInput::ProfilesChanged(vec![edited]));
    assert!(commands.contains(&StationCommand::UnbindL3));
    assert!(matches!(h.state(), StationState::Associating { .. }));
}

#[test]
fn disabling_releases_everything() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -40)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::SetEnabled(false));
    assert_eq!(h.state(), &StationState::Disabled);
    assert_eq!(h.station.held(), &[] as &[Held]);
    // Old timers are inert.
    h.advance(Duration::from_secs(3600));
    assert_eq!(h.state(), &StationState::Disabled);
}

#[test]
fn suspend_and_resume_tears_down_clears_stale_scan_and_preserves_user_hold() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -40)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    assert!(matches!(h.state(), StationState::Connected { .. }));

    // Suspend releases L3 then L2.
    let commands = h.send(StationInput::SetSuspended(true));
    assert_eq!(
        commands,
        vec![StationCommand::UnbindL3, StationCommand::Disassociate]
    );
    assert_eq!(h.state(), &StationState::Disabled);

    // Resume clears the stale scan cache and checks the previous channel.
    let commands = h.send(StationInput::SetSuspended(false));
    assert_eq!(h.state(), &StationState::Idle);
    assert!(commands.contains(&StationCommand::ScanFrequency(2412)));
    h.send(StationInput::FrequencyScanFinished(Ok(vec![bss(
        "home", -40,
    )])));
    assert!(matches!(h.state(), StationState::Associating { .. }));

    // If the user explicitly disconnected before sleep, resume keeps autoconnect held.
    h.send(StationInput::Disconnect);
    assert!(h.station.snapshot().autoconnect_held);
    h.send(StationInput::SetSuspended(true));
    let commands = h.send(StationInput::SetSuspended(false));
    assert_eq!(h.state(), &StationState::Idle);
    assert!(h.station.snapshot().autoconnect_held);
    assert!(!commands.iter().any(|c| matches!(
        c,
        StationCommand::Scan | StationCommand::ScanFrequency(_) | StationCommand::Associate { .. }
    )));
}

// ---------------------------------------------------------------------------
// Property test: no sequence of inputs can leak or double-acquire resources.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Step {
    Enable(bool),
    Autoconnect(bool),
    Suspend(bool),
    Scan,
    ScanOk(Vec<usize>),
    ProbeOk(usize),
    ScanErr,
    Connect(usize),
    Disconnect,
    LinkUp(usize),
    LinkDown,
    Auth,
    L3Ready,
    L3Failed,
    FailAssociate,
    FailBind,
    Secrets(usize),
    NoSecrets(usize),
    DropProfile(usize),
    EditProfile(usize),
    Advance(u16),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        any::<bool>().prop_map(Step::Enable),
        any::<bool>().prop_map(Step::Autoconnect),
        any::<bool>().prop_map(Step::Suspend),
        Just(Step::Scan),
        proptest::collection::vec(0..3usize, 0..3).prop_map(Step::ScanOk),
        (0..3usize).prop_map(Step::ProbeOk),
        Just(Step::ScanErr),
        (0..3usize).prop_map(Step::Connect),
        Just(Step::Disconnect),
        (0..3usize).prop_map(Step::LinkUp),
        Just(Step::LinkDown),
        Just(Step::Auth),
        Just(Step::L3Ready),
        Just(Step::L3Failed),
        Just(Step::FailAssociate),
        Just(Step::FailBind),
        (0..3usize).prop_map(Step::Secrets),
        (0..3usize).prop_map(Step::NoSecrets),
        (0..3usize).prop_map(Step::DropProfile),
        (0..3usize).prop_map(Step::EditProfile),
        (0..400u16).prop_map(Step::Advance),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn resources_are_never_leaked_or_doubled(steps in proptest::collection::vec(step(), 1..80)) {
        let names = ["a", "b", "c"];
        let mut profiles: Vec<WifiProfile> = names.iter().map(|n| profile(n, 0)).collect();
        profiles[2].l3 = L3Config::Unmanaged;
        let ids: Vec<ProfileId> = profiles.iter().map(|p| p.id).collect();
        let mut h = Harness::new();
        h.send(StationInput::ProfilesChanged(profiles.clone()));
        for step in steps {
            let input = match step {
                Step::Enable(on) => StationInput::SetEnabled(on),
                Step::Autoconnect(on) => StationInput::SetAutoconnect(on),
                Step::Suspend(suspended) => StationInput::SetSuspended(suspended),
                Step::Scan => StationInput::Scan,
                Step::ScanOk(seen) => StationInput::ScanFinished(Ok(
                    seen.into_iter().map(|i| bss(names[i], -50)).collect(),
                )),
                Step::ProbeOk(i) => StationInput::FrequencyScanFinished(Ok(vec![bss(names[i], -50)])),
                Step::ScanErr => StationInput::ScanFinished(Err(FailureReason::Backend("x".into()))),
                Step::Connect(i) => StationInput::Connect(ids[i]),
                Step::Disconnect => StationInput::Disconnect,
                Step::LinkUp(i) => StationInput::LinkConnected { ssid: Ssid::new(names[i]).unwrap(), bssid: None },
                Step::LinkDown => StationInput::LinkDisconnected,
                Step::Auth => StationInput::AuthFailed,
                Step::L3Ready => StationInput::L3Ready,
                Step::L3Failed => StationInput::L3Failed("x".into()),
                Step::FailAssociate => StationInput::CommandFailed {
                    command: StationCommandKind::Associate,
                    reason: FailureReason::Backend("x".into()),
                },
                Step::FailBind => StationInput::CommandFailed {
                    command: StationCommandKind::BindL3,
                    reason: FailureReason::Backend("x".into()),
                },
                Step::Secrets(i) => StationInput::SecretsUpdated(ids[i]),
                Step::NoSecrets(i) => StationInput::SecretsUnavailable(ids[i]),
                Step::DropProfile(i) => {
                    let remaining: Vec<_> = profiles.iter().filter(|p| p.id != ids[i]).cloned().collect();
                    StationInput::ProfilesChanged(remaining)
                }
                Step::EditProfile(i) => {
                    let mut edited = profiles.clone();
                    edited[i].hidden = !edited[i].hidden;
                    profiles = edited.clone();
                    StationInput::ProfilesChanged(edited)
                }
                Step::Advance(secs) => {
                    h.advance(Duration::from_secs(u64::from(secs)));
                    continue;
                }
            };
            h.send(input);
            let snapshot = h.station.snapshot();
            prop_assert_eq!(snapshot.retry_at.is_some(), matches!(h.state(), StationState::Waiting { .. }));
            prop_assert_eq!(snapshot.attempt > 0, matches!(h.state(),
                StationState::Waiting { .. } | StationState::Associating { .. } | StationState::ConfiguringL3 { .. }));
            if h.state() == &StationState::Disabled {
                prop_assert!(!snapshot.scanning && snapshot.visible.is_empty());
            }
            // Resource shape matches the state.
            let held = h.station.held().to_vec();
            match h.state() {
                StationState::Disabled | StationState::Idle | StationState::Waiting { .. } => {
                    prop_assert!(held.is_empty(), "{:?} holds {:?}", h.state(), held);
                }
                StationState::Associating { .. } => prop_assert_eq!(held, vec![Held::Association]),
                StationState::ConfiguringL3 { .. } => {
                    prop_assert_eq!(held, vec![Held::Association, Held::L3Binding]);
                }
                StationState::Connected { .. } | StationState::Reconnecting { .. } => {
                    prop_assert!(!held.is_empty() && held[0] == Held::Association);
                }
            }
        }
        h.send(StationInput::SetEnabled(false));
        prop_assert_eq!(h.associated + h.bound, 0);
    }
}

#[test]
fn hotspot_active_suspends_station_and_preserves_user_hold() {
    let mut h = Harness::new();
    let home = profile("home", 1);
    h.send(StationInput::SetEnabled(true));
    h.send(StationInput::ProfilesChanged(vec![home.clone()]));
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -45)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    assert!(matches!(h.state(), StationState::Connected { .. }));

    h.send(StationInput::SetHotspotActive(true));
    assert_eq!(h.state(), &StationState::Disabled);
    assert_eq!(h.associated + h.bound, 0);

    let cmds = h.send(StationInput::SetHotspotActive(false));
    assert!(cmds.contains(&StationCommand::Scan));
    assert_eq!(h.station.snapshot().visible.as_ref(), []);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -45)])));
    assert!(matches!(h.state(), StationState::Associating { .. }));

    // If user disconnected before hotspot, user_hold stays preserved across hotspot.
    h.send(StationInput::Disconnect);
    assert!(h.station.snapshot().autoconnect_held);
    h.send(StationInput::SetHotspotActive(true));
    assert_eq!(h.state(), &StationState::Disabled);
    h.send(StationInput::SetHotspotActive(false));
    assert_eq!(h.state(), &StationState::Idle);
    assert!(h.station.snapshot().autoconnect_held);
}

#[test]
fn l3_failure_during_reconnecting_tears_down_and_retries() {
    let mut h = Harness::new();
    let home = profile("home", 1);
    h.send(StationInput::SetEnabled(true));
    h.send(StationInput::ProfilesChanged(vec![home.clone()]));
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -45)])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    assert!(matches!(h.state(), StationState::Connected { .. }));

    h.send(StationInput::LinkDisconnected);
    assert!(matches!(h.state(), StationState::Reconnecting { .. }));

    h.send(StationInput::L3Failed("dhcp failed".into()));
    assert!(matches!(h.state(), StationState::Waiting { .. }));
    assert_eq!(h.associated + h.bound, 0);
}

#[test]
fn editing_profile_to_open_clears_needs_secrets() {
    let mut h = Harness::new();
    let mut home = profile("home", 1);
    h.send(StationInput::SetEnabled(true));
    h.send(StationInput::ProfilesChanged(vec![home.clone()]));
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -45)])));
    h.send(StationInput::AuthFailed);
    assert!(h.station.snapshot().needs_secrets.contains(&home.id));

    home.security = ProfileSecurity::Open;
    h.send(StationInput::ProfilesChanged(vec![home.clone()]));
    assert!(!h.station.snapshot().needs_secrets.contains(&home.id));
}

#[test]
fn connected_bss_does_not_guess_the_strongest_ap() {
    let mut station = Station::new(StationConfig::default());
    let home = profile("home", 0);
    let id = home.id;
    station.profiles.insert(id, home);
    station.state = StationState::Connected {
        profile: id,
        bssid: None,
    };
    let weak = bss("home", -75);
    let mut strong = bss("home", -30);
    strong.bssid = MacAddress::from_octets([2, 0, 0, 0, 0, 2]);
    strong.frequency = 5180;
    station.scans.visible = [weak.clone()].into();
    assert_eq!(station.connected_bss(), Some(&weak));
    station.scans.visible = [weak.clone(), strong].into();
    assert_eq!(station.connected_bss(), None);
    station.state = StationState::Connected {
        profile: id,
        bssid: Some(weak.bssid),
    };
    assert_eq!(station.connected_bss(), Some(&weak));
}

#[test]
fn replay_of_station_intents_and_link_events_has_one_resource_lifetime() {
    let home = profile("home", 10);
    let mut h = enabled_with(vec![home.clone()]);
    assert_eq!(h.send(StationInput::Scan), []);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    let link = || StationInput::LinkConnected {
        ssid: home.ssid.clone(),
        bssid: None,
    };
    h.send(link());
    assert_eq!(h.send(link()), []);
    h.send(StationInput::L3Ready);
    let connected = h.station.snapshot();
    for event in [
        StationInput::SetEnabled(true),
        StationInput::SetSuspended(false),
        StationInput::ProfilesChanged(vec![home.clone()]),
        StationInput::Connect(home.id),
        link(),
        StationInput::L3Ready,
    ] {
        assert_eq!(h.send(event), []);
        assert_eq!(h.station.snapshot(), connected);
    }
    assert_eq!(
        h.send(StationInput::Disconnect),
        [StationCommand::UnbindL3, StationCommand::Disassociate]
    );
    for event in [
        StationInput::Disconnect,
        link(),
        StationInput::L3Ready,
        StationInput::LinkDisconnected,
    ] {
        assert_eq!(h.send(event), []);
    }
    assert!(h.station.snapshot().autoconnect_held);
}

#[test]
fn hidden_profile_does_not_preempt_discovery_on_cold_start() {
    let plain = profile("home", 5);
    let mut hidden = profile("secret", 1);
    hidden.hidden = true;
    let mut h = enabled_with(vec![plain.clone(), hidden.clone()]);
    assert!(h.station.snapshot().scanning);
    assert_eq!(h.state(), &StationState::Idle);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    assert_eq!(h.state().profile(), Some(plain.id));

    // If discovery misses, hidden networks remain eligible.
    let mut h = enabled_with(vec![plain, hidden.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![])));
    assert_eq!(h.state().profile(), Some(hidden.id));
    let h = enabled_with(vec![hidden.clone()]);
    assert!(!h.station.snapshot().scanning);
    assert_eq!(h.state().profile(), Some(hidden.id));
}

#[test]
fn automatic_early_switch_requires_a_fresh_visible_untried_alternative() {
    let home = profile("home", 10);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![
        bss("home", -50),
        bss("cafe", -60),
    ])));
    h.advance(Duration::from_secs(11));
    assert_eq!(h.state().profile(), Some(home.id));
    h.advance(Duration::from_secs(1));
    assert_eq!(h.state().profile(), Some(cafe.id));
    assert_eq!(h.station.snapshot().attempt, 1);
    assert_eq!(h.station.snapshot().retry_at, None);
    // The second failure cannot immediately switch back to the first.
    h.send(StationInput::CommandFailed {
        command: StationCommandKind::Associate,
        reason: FailureReason::NotFound,
    });
    assert_eq!(
        h.state(),
        &StationState::Waiting {
            profile: cafe.id,
            attempt: 1
        }
    );
    assert_eq!(
        h.station.snapshot().retry_at,
        Some(h.now + Duration::from_secs(2))
    );
    h.advance(Duration::from_secs(2));
    assert_eq!(h.state().profile(), Some(cafe.id));
    assert_eq!(h.station.snapshot().attempt, 2);
    assert_eq!(h.station.snapshot().retry_at, None);
}

#[test]
fn enterprise_authentication_keeps_its_configured_timeout() {
    let mut corp = profile("corp", 10);
    corp.security = ProfileSecurity::WpaEnterprise;
    let mut ap = bss("corp", -50);
    ap.security = Security::Enterprise;
    let mut h = enabled_with(vec![corp.clone(), profile("cafe", 0)]);
    h.send(StationInput::ScanFinished(Ok(vec![ap, bss("cafe", -60)])));
    h.advance(Duration::from_secs(29));
    assert_eq!(h.state().profile(), Some(corp.id));
}

#[test]
fn fresh_scan_can_redirect_a_pending_automatic_retry() {
    let home = profile("home", 10);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    h.advance(Duration::from_secs(31));
    assert_eq!(
        h.state(),
        &StationState::Waiting {
            profile: home.id,
            attempt: 1
        }
    );
    h.send(StationInput::Scan);
    h.send(StationInput::ScanFinished(Ok(vec![bss("cafe", -60)])));
    h.advance(Duration::from_secs(2));
    assert_eq!(
        h.state(),
        &StationState::Associating {
            profile: cafe.id,
            attempt: 1
        }
    );
    assert_eq!(h.station.snapshot().retry_at, None);
}

#[test]
fn stale_candidates_are_rechecked_while_retry_waits() {
    let home = profile("home", 10);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    h.advance(Duration::from_secs(33));
    // The two-second backoff has elapsed, but discovery is still running.
    assert!(h.station.snapshot().scanning);
    assert_eq!(
        h.state(),
        &StationState::Waiting {
            profile: home.id,
            attempt: 1
        }
    );
    h.send(StationInput::ScanFinished(Ok(vec![bss("cafe", -60)])));
    assert_eq!(h.state().profile(), Some(cafe.id));
}

#[test]
fn no_polling_while_all_networks_are_cooling_down() {
    let mut h = enabled_with(vec![profile("home", 10)]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -50)])));
    h.send(StationInput::CommandFailed {
        command: StationCommandKind::Associate,
        reason: FailureReason::NotSupported("x".into()),
    });
    h.advance(Duration::from_secs(299));
    assert_eq!(
        h.log.iter().filter(|c| **c == StationCommand::Scan).count(),
        1
    );
    h.advance(Duration::from_secs(1));
    assert!(h.station.snapshot().scanning);
}

#[test]
fn user_actions_restart_automatic_scan_backoff() {
    for explicit_scan in [true, false] {
        let mut h = enabled_with(vec![profile("home", 0)]);
        h.send(StationInput::ScanFinished(Ok(vec![])));
        h.advance(Duration::from_secs(10));
        h.send(StationInput::ScanFinished(Ok(vec![])));
        if explicit_scan {
            h.send(StationInput::Scan);
        } else {
            h.send(StationInput::Disconnect);
            h.send(StationInput::SetAutoconnect(true));
        }
        assert!(h.station.snapshot().scanning);
        h.send(StationInput::ScanFinished(Ok(vec![])));
        h.advance(Duration::from_secs(10));
        assert!(h.station.snapshot().scanning);
    }
}

#[test]
fn background_measurements_do_not_complete_a_pending_scan() {
    let mut h = enabled_with(vec![]);
    h.send(StationInput::Scan);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -65)])));
    h.advance(Duration::from_secs(5));
    h.send(StationInput::Scan);
    let mut expected = h.station.snapshot();
    let mut changed = bss("home", -35);
    changed.frequency = 5180;
    let mut extra = bss("guest", -30);
    extra.bssid = MacAddress::from_octets([2, 0, 0, 0, 0, 2]);
    h.send(StationInput::Measurements(vec![changed.clone(), extra]));
    expected.visible = [changed.clone()].into();
    assert_eq!(h.station.snapshot(), expected);

    let mut conflicting = bss("home", -20);
    conflicting.security = Security::Open;
    h.send(StationInput::Measurements(vec![conflicting]));
    assert_eq!(h.station.snapshot(), expected);
    h.send(StationInput::ScanFinished(Ok(vec![changed])));
    assert_eq!(h.station.scan_generation(), 2);
    let completed = h.station.snapshot();
    assert!(!completed.scanning);
    assert_eq!(completed.last_scan_success, Some(h.now));
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -60)])));
    assert_eq!(h.station.snapshot(), completed);
}

#[test]
fn completion_counts_identical_results_errors_timeout_and_cancellation() {
    let mut h = enabled_with(vec![]);
    let ap = bss("home", -50);
    for seq in 1..=2 {
        h.send(StationInput::Scan);
        assert_eq!(h.send(StationInput::Scan), []);
        h.send(StationInput::ScanFinished(Ok(vec![ap.clone()])));
        assert_eq!(h.station.snapshot().scan_generation, seq);
    }
    let success = h.now;
    let reason = FailureReason::Backend("scan failed".into());
    h.send(StationInput::Scan);
    h.send(StationInput::CommandFailed {
        command: StationCommandKind::Scan,
        reason: reason.clone(),
    });
    let snapshot = h.station.snapshot();
    assert_eq!(snapshot.scan_generation, 3);
    assert_eq!(snapshot.last_scan_success, Some(success));
    assert_eq!(snapshot.last_scan_failure, Some(reason));
    assert_eq!(snapshot.last_failure, None);
    assert_eq!(snapshot.visible.as_ref(), std::slice::from_ref(&ap));
    h.send(StationInput::Scan);
    h.advance(Duration::from_secs(15));
    let snapshot = h.station.snapshot();
    assert_eq!(snapshot.scan_generation, 4);
    assert_eq!(
        snapshot.last_scan_failure,
        Some(FailureReason::Timeout("scan".into()))
    );
    // A late signal cannot mark the failed scan successful.
    h.send(StationInput::ScanFinished(Ok(vec![bss("different", -10)])));
    assert_eq!(h.station.snapshot(), snapshot);
    h.send(StationInput::Scan);
    h.send(StationInput::SetEnabled(false));
    let snapshot = h.station.snapshot();
    assert_eq!(snapshot.scan_generation, 5);
    assert_eq!(
        snapshot.last_scan_failure,
        Some(FailureReason::DeviceUnavailable)
    );
    assert_eq!(snapshot.visible.as_ref(), []);
    assert_eq!(snapshot.last_scan_success, None);
    h.send(StationInput::ScanFinished(Ok(vec![ap])));
    h.advance(Duration::from_secs(30));
    assert_eq!(h.station.snapshot(), snapshot);
}

fn waking() -> Harness {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    let ap = bss("home", -50);
    h.send(StationInput::ScanFinished(Ok(vec![ap.clone()])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid,
        bssid: Some(ap.bssid),
    });
    h.send(StationInput::L3Ready);
    h.send(StationInput::SetSuspended(true));
    let commands = h.send(StationInput::SetSuspended(false));
    assert!(commands.contains(&StationCommand::ScanFrequency(2412)));
    h
}

#[test]
fn limited_probe_keeps_link_details_separate_from_the_full_cache() {
    let mut h = waking();
    let ap = bss("home", -35);
    h.send(StationInput::FrequencyScanFinished(Ok(vec![ap.clone()])));
    h.send(StationInput::LinkConnected {
        ssid: ap.ssid.clone(),
        bssid: Some(ap.bssid),
    });
    h.send(StationInput::L3Ready);
    assert_eq!(h.station.connected_bss(), Some(&ap));
    let snapshot = h.station.snapshot();
    assert!(!snapshot.scanning);
    assert_eq!(snapshot.scan_generation, 1);
    assert_eq!(snapshot.visible.as_ref(), []);
    assert_eq!(snapshot.last_scan_success, None);
}

#[test]
fn probe_timeout_rejection_and_miss_all_fall_back_to_full_scan() {
    let mut elsewhere = bss("home", -45);
    elsewhere.frequency = 5180;
    for event in [
        None,
        Some(StationInput::FrequencyScanFinished(Ok(vec![elsewhere]))),
        Some(StationInput::FrequencyScanFinished(Err(
            FailureReason::NotFound,
        ))),
        Some(StationInput::CommandFailed {
            command: StationCommandKind::ScanFrequency,
            reason: FailureReason::NotSupported("probe".into()),
        }),
    ] {
        let mut h = waking();
        if let Some(event) = event {
            h.send(event);
        } else {
            h.advance(Duration::from_secs(3));
        }
        assert_eq!(
            h.log.iter().filter(|c| **c == StationCommand::Scan).count(),
            2
        );
        let pending = h.station.snapshot();
        assert!(pending.scanning);
        assert_eq!(pending.scan_generation, 1);
        h.send(StationInput::FrequencyScanFinished(Ok(vec![bss(
            "home", -50,
        )])));
        assert_eq!(h.station.snapshot(), pending);
        h.send(StationInput::ScanFinished(Ok(vec![bss("home", -60)])));
        assert_eq!(h.station.snapshot().scan_generation, 2);
        assert!(matches!(h.state(), StationState::Associating { .. }));
    }
}

#[test]
fn explicit_scan_during_probe_always_gets_a_full_completion() {
    let mut h = waking();
    assert_eq!(h.send(StationInput::Scan), []);
    let commands = h.send(StationInput::FrequencyScanFinished(Ok(vec![bss(
        "home", -35,
    )])));
    assert!(commands.contains(&StationCommand::Scan));
    assert!(h.station.snapshot().scanning);
    assert_eq!(h.station.snapshot().scan_generation, 1);
    h.send(StationInput::ScanFinished(Ok(vec![])));
    assert_eq!(h.station.snapshot().scan_generation, 2);

    let mut h = waking();
    h.send(StationInput::Scan);
    h.send(StationInput::SetHotspotActive(true));
    assert_eq!(h.station.snapshot().scan_generation, 2);
    assert_eq!(
        h.station.snapshot().last_scan_failure,
        Some(FailureReason::DeviceUnavailable)
    );
}

#[test]
fn roam_during_address_configuration_preserves_the_new_bssid() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home]);
    let first = bss("home", -50);
    let mut second = bss("home", -35);
    second.bssid = MacAddress::from_octets([2, 0, 0, 0, 0, 2]);
    second.frequency = 5180;
    h.send(StationInput::ScanFinished(Ok(vec![
        first.clone(),
        second.clone(),
    ])));
    for ap in [first, second.clone()] {
        h.send(StationInput::LinkConnected {
            ssid: ap.ssid,
            bssid: Some(ap.bssid),
        });
    }
    h.send(StationInput::L3Ready);
    assert_eq!(h.station.connected_bss(), Some(&second));
}

#[test]
fn manual_takeover_starts_a_new_budget_without_restarting_association() {
    let home = profile("home", 1);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -45)])));
    let failure = StationInput::CommandFailed {
        command: StationCommandKind::Associate,
        reason: FailureReason::NotFound,
    };
    h.send(failure.clone());
    h.advance(Duration::from_secs(2));
    assert_eq!(h.station.snapshot().attempt, 2);
    assert_eq!(h.send(StationInput::Connect(home.id)), []);
    assert_eq!(h.station.snapshot().attempt, 1);
    assert_eq!(h.station.snapshot().last_failure, None);
    h.send(failure);
    assert_eq!(
        h.station.snapshot().retry_at,
        Some(h.now + Duration::from_secs(2))
    );
    h.advance(Duration::from_secs(2));
    // Replaying an already manual request must not reset retries repeatedly.
    assert_eq!(h.send(StationInput::Connect(home.id)), []);
    assert_eq!(h.station.snapshot().attempt, 2);
}

#[test]
fn manual_intent_ends_when_connected_and_a_later_outage_can_switch() {
    let home = profile("home", 10);
    let cafe = profile("cafe", 1);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::Connect(home.id));
    h.send(StationInput::ScanFinished(Ok(vec![
        bss("home", -40),
        bss("cafe", -50),
    ])));
    h.send(StationInput::LinkConnected {
        ssid: home.ssid,
        bssid: None,
    });
    h.send(StationInput::L3Ready);
    h.send(StationInput::LinkDisconnected);
    h.advance(Duration::from_secs(10));
    assert_eq!(h.state().profile(), Some(cafe.id));
}

#[test]
fn cancelling_a_retry_clears_its_deadline_and_invalidates_the_timer() {
    for input in [
        StationInput::ProfilesChanged(vec![]),
        StationInput::SetEnabled(false),
        StationInput::SetAutoconnect(false),
        StationInput::Disconnect,
    ] {
        let mut h = enabled_with(vec![profile("home", 1)]);
        h.send(StationInput::ScanFinished(Ok(vec![bss("home", -45)])));
        h.send(StationInput::CommandFailed {
            command: StationCommandKind::Associate,
            reason: FailureReason::NotFound,
        });
        assert!(h.station.snapshot().retry_at.is_some());
        h.send(input);
        assert_eq!(h.station.snapshot().retry_at, None);
        let count = h.log.len();
        h.advance(Duration::from_secs(60));
        assert_eq!(h.log.len(), count);
    }
}

#[test]
fn credentials_changed_during_association_replace_only_the_old_request() {
    let home = profile("home", 0);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -40)])));
    h.advance(Duration::from_secs(5));
    assert_eq!(h.send(StationInput::Connect(home.id)), []);
    assert_eq!(h.send(StationInput::SecretsUpdated(cafe.id)), []);
    let commands = h.send(StationInput::SecretsUpdated(home.id));
    assert_eq!(commands[0], StationCommand::Disassociate);
    assert_eq!(
        commands[1],
        StationCommand::Associate {
            profile: home.id,
            bssid: None
        }
    );
    h.advance(Duration::from_secs(26));
    // The previous association timeout must not expire the new request.
    assert_eq!(
        h.state(),
        &StationState::Associating {
            profile: home.id,
            attempt: 1
        }
    );
    h.send(StationInput::LinkConnected {
        ssid: home.ssid,
        bssid: None,
    });
    assert_eq!(h.send(StationInput::SecretsUpdated(home.id)), []);
    h.send(StationInput::L3Ready);
    assert_eq!(h.send(StationInput::SecretsUpdated(home.id)), []);
    assert!(matches!(h.state(), StationState::Connected { .. }));
}

#[test]
fn reconfirmed_credentials_release_only_the_matching_authentication_failure() {
    let home = profile("home", 0);
    let cafe = profile("cafe", 0);
    let mut h = enabled_with(vec![home.clone(), cafe.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![
        bss("home", -40),
        bss("cafe", -50),
    ])));
    h.send(StationInput::AuthFailed);
    h.send(StationInput::SecretsUnavailable(home.id));
    assert_eq!(h.state().profile(), Some(cafe.id));
    h.send(StationInput::AuthFailed);
    h.send(StationInput::SecretsUpdated(home.id));
    assert_eq!(
        h.station.snapshot().last_failure,
        Some(FailureReason::AuthFailed)
    );
    assert_eq!(h.station.awaiting_secrets(), Some(cafe.id));
    h.send(StationInput::SecretsUpdated(cafe.id));
    assert_eq!(h.station.snapshot().last_failure, None);
    assert_eq!(h.state().profile(), Some(cafe.id));
    assert_eq!(h.station.snapshot().needs_secrets, []);
}

#[test]
fn reconfirmation_without_an_agent_retries_the_profile() {
    let home = profile("home", 0);
    let mut h = enabled_with(vec![home.clone()]);
    h.send(StationInput::ScanFinished(Ok(vec![bss("home", -40)])));
    h.send(StationInput::AuthFailed);
    h.send(StationInput::SecretsUnavailable(home.id));
    assert_eq!(h.state(), &StationState::Idle);
    let commands = h.send(StationInput::SecretsUpdated(home.id));
    assert!(commands.contains(&StationCommand::Associate {
        profile: home.id,
        bssid: None
    }));
    assert_eq!(h.station.snapshot().needs_secrets, []);
    assert_eq!(h.station.snapshot().last_failure, None);
}

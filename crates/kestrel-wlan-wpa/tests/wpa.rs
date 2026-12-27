// SPDX-License-Identifier: LGPL-2.1-or-later

//! The production adapter against the fake `wpa_supplicant` on a private
//! bus.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use kestrel_model::{
    EapMethod, EnterpriseConfig, GoIntent, HotspotSecurity, InterfaceName, MacAddress, P2pRole,
    ProfileSecrets, ProfileSecurity, Secret, Security, Ssid, WpsMethod,
};
use kestrel_ports::Subscription;
use kestrel_ports::ap::{ApEvent, ApStartRequest};
use kestrel_ports::p2p::{
    DiscoveryId, P2pConnectRequest, P2pEvent, P2pGroupRequest, PersistentGroupConnect,
    RequestedMethod,
};
use kestrel_ports::wlan::{
    AssociationId, ConnectRequest, EnterpriseConnect, LinkStatus, ScanId, WlanEvent, WlanProvider,
};
use kestrel_wlan_wpa::WpaSupplicant;
use kestrel_wlan_wpa::testkit::FakeWpa;

struct TestBus {
    child: Child,
    address: String,
}

impl TestBus {
    fn start() -> Self {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon must be installed");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        Self {
            child,
            address: line.trim().to_owned(),
        }
    }

    async fn connect(&self) -> zbus::Connection {
        zbus::connection::Builder::address(self.address.as_str())
            .build()
            .await
            .unwrap()
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn next_matching<T: std::fmt::Debug>(
    events: &mut Subscription<T>,
    what: &str,
    mut pred: impl FnMut(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout_at(deadline, events.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("event stream open");
        if pred(&event) {
            return event;
        }
    }
}

fn wlan0() -> InterfaceName {
    InterfaceName::new("wlan0").unwrap()
}

fn request(ssid: &str, security: ProfileSecurity, secret: Option<&str>) -> ConnectRequest {
    ConnectRequest {
        id: AssociationId(1),
        ssid: Ssid::new(ssid).unwrap(),
        security,
        secrets: secret
            .map(|s| ProfileSecrets::from_passphrase(Secret::new(s)))
            .unwrap_or_default(),
        enterprise: None,
        hidden: false,
        bssid: None,
    }
}

async fn setup() -> (TestBus, FakeWpa, WpaSupplicant) {
    let bus = TestBus::start();
    let fake = FakeWpa::start(&bus.address, &["wlan0"]).await.unwrap();
    fake.add_access_point("home", Some("correct horse battery"), "transition")
        .await
        .unwrap();
    fake.add_access_point("cafe", None, "open").await.unwrap();
    let wpa = WpaSupplicant::new(bus.connect().await).await.unwrap();
    (bus, fake, wpa)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovers_devices_and_scans_through_signals() {
    let (_bus, _fake, wpa) = setup().await;
    let devices = wpa.devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, wlan0());
    assert!(devices[0].capabilities.p2p);
    assert!(wpa.p2p().is_some());

    let mut events = WlanProvider::subscribe(&wpa);
    wpa.start_scan(&wlan0(), ScanId(1), None).await.unwrap();
    let WlanEvent::ScanFinished {
        id: Some(ScanId(1)),
        result,
        ..
    } = next_matching(&mut events, "scan", |e| {
        matches!(e, WlanEvent::ScanFinished { .. })
    })
    .await
    else {
        unreachable!()
    };
    let mut results = result.unwrap();
    results.sort_by(|a, b| a.ssid.cmp(&b.ssid));
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].security, Security::Open);
    assert_eq!(results[1].security, Security::Wpa2Wpa3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frequency_scan_uses_the_last_channel_and_ignores_stale_bss_entries() {
    let (_bus, fake, wpa) = setup().await;
    fake.add_access_point_with_age("gone", None, "open", 60)
        .await
        .unwrap();
    let mut events = WlanProvider::subscribe(&wpa);
    for (frequency, expected) in [(2412, 2), (5180, 0)] {
        let token = ScanId(u64::from(frequency));
        wpa.start_scan(&wlan0(), token, Some(frequency))
            .await
            .unwrap();
        let WlanEvent::ScanFinished { device, id, result } =
            next_matching(&mut events, "probe", |_| true).await
        else {
            panic!("a frequency probe must not complete a full scan")
        };
        assert_eq!(device, wlan0());
        assert_eq!(id, Some(token));
        assert_eq!(result.unwrap().len(), expected);
        assert!(
            fake.calls()
                .contains(&format!("Scan Channels=[({frequency}, 0)]"))
        );
    }
    wpa.start_scan(&wlan0(), ScanId(1), None).await.unwrap();
    let WlanEvent::ScanFinished {
        id: Some(ScanId(1)),
        result,
        ..
    } = next_matching(&mut events, "full scan", |_| true).await
    else {
        panic!("expected full scan after a probe miss")
    };
    // The same expired entry must not reappear during fallback.
    assert_eq!(result.unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_scan_results_keep_their_original_request_id() {
    let (_bus, fake, wpa) = setup().await;
    let mut events = WlanProvider::subscribe(&wpa);
    for (old, new) in [(None, ScanId(1)), (Some(ScanId(2)), ScanId(3))] {
        let (reading, resume) = fake.pause_next_bss_read();
        if let Some(id) = old {
            wpa.start_scan(&wlan0(), id, None).await.unwrap();
        } else {
            fake.unsolicited_scan("wlan0").await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), reading)
            .await
            .unwrap()
            .unwrap();
        wpa.start_scan(&wlan0(), new, None).await.unwrap();
        resume.send(()).unwrap();
        for expected in [old, Some(new)] {
            let WlanEvent::ScanFinished { id, result, .. } =
                next_matching(&mut events, "scan", |_| true).await
            else {
                panic!("expected scan result")
            };
            assert_eq!(id, expected);
            assert_eq!(result.unwrap().len(), 2);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_scan_after_probe_timeout_waits_for_its_own_completion() {
    let (_bus, fake, wpa) = setup().await;
    let mut events = WlanProvider::subscribe(&wpa);
    fake.hold_next_scan();
    wpa.start_scan(&wlan0(), ScanId(42), Some(5180))
        .await
        .unwrap();
    wpa.start_scan(&wlan0(), ScanId(1), None).await.unwrap();
    assert!(!fake.calls().contains(&"Scan".to_owned()));
    fake.finish_scan(false).await.unwrap();
    let WlanEvent::ScanFinished {
        id: Some(ScanId(1)),
        result,
        ..
    } = next_matching(&mut events, "full scan", |_| true).await
    else {
        panic!("a superseded probe cannot satisfy the new request")
    };
    assert_eq!(result.unwrap().len(), 2);
    assert_eq!(fake.calls().iter().filter(|c| *c == "Scan").count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn associates_and_reports_link_up_then_cleans_up() {
    let (_bus, fake, wpa) = setup().await;
    let mut events = WlanProvider::subscribe(&wpa);
    WlanProvider::connect(
        &wpa,
        &wlan0(),
        request(
            "home",
            ProfileSecurity::WpaPersonal,
            Some("correct horse battery"),
        ),
    )
    .await
    .unwrap();
    let event = next_matching(&mut events, "link up", |e| {
        matches!(
            e,
            WlanEvent::Link {
                status: LinkStatus::Connected { .. },
                ..
            }
        )
    })
    .await;
    let WlanEvent::Link {
        status: LinkStatus::Connected { ssid, bssid },
        ..
    } = event
    else {
        unreachable!()
    };
    assert_eq!(ssid.to_string(), "home");
    assert!(bssid.is_some());
    assert_eq!(fake.network_count(), 1);
    assert!(
        fake.calls()
            .contains(&"AddNetwork key_mgmt=WPA-PSK WPA-PSK-SHA256 SAE".to_owned())
    );

    // Reconnecting replaces, never accumulates, network blocks.
    WlanProvider::connect(&wpa, &wlan0(), request("cafe", ProfileSecurity::Open, None))
        .await
        .unwrap();
    assert_eq!(fake.network_count(), 1);

    wpa.disconnect(&wlan0()).await.unwrap();
    next_matching(&mut events, "link down", |e| {
        matches!(
            e,
            WlanEvent::Link {
                status: LinkStatus::Disconnected,
                ..
            }
        )
    })
    .await;
    assert_eq!(fake.network_count(), 0);
    // Idempotent.
    wpa.disconnect(&wlan0()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_password_is_an_auth_failure() {
    let (_bus, _fake, wpa) = setup().await;
    let mut events = WlanProvider::subscribe(&wpa);
    WlanProvider::connect(
        &wpa,
        &wlan0(),
        request("home", ProfileSecurity::WpaPersonal, Some("wrong password")),
    )
    .await
    .unwrap();
    next_matching(&mut events, "auth failure", |e| {
        matches!(
            e,
            WlanEvent::AuthFailed {
                id: AssociationId(1),
                ..
            }
        )
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_auth_failure_cannot_reject_a_replacement_password() {
    let (_bus, fake, wpa) = setup().await;
    let mut events = WlanProvider::subscribe(&wpa);
    // Pause the signal worker, letting method replies progress normally.
    let resume = wpa.pause_signals();
    wpa.connect(
        &wlan0(),
        request("home", ProfileSecurity::WpaPersonal, Some("wrong password")),
    )
    .await
    .unwrap();
    // The second successful connection has the same SSID and BSSID as
    // the first. Both attempts must emit their own connected state.
    for id in [AssociationId(2), AssociationId(3)] {
        let mut next = request(
            "home",
            ProfileSecurity::WpaPersonal,
            Some("correct horse battery"),
        );
        next.id = id;
        wpa.connect(&wlan0(), next).await.unwrap();
    }
    // ScanDone follows the queued mismatch on the same stream.
    fake.unsolicited_scan("wlan0").await.unwrap();
    resume.send(()).unwrap();
    let mut connected = Vec::new();
    next_matching(&mut events, "queued signals", |event| {
        match event {
            WlanEvent::AuthFailed { .. } => panic!("stale failure: {event:?}"),
            WlanEvent::Link {
                id,
                status: LinkStatus::Connected { .. },
                ..
            } => connected.push(*id),
            WlanEvent::ScanFinished { .. } => return true,
            _ => {}
        }
        false
    })
    .await;
    assert_eq!(connected, [Some(AssociationId(2)), Some(AssociationId(3))]);
    fake.drop_link("wlan0").await.unwrap();
    next_matching(&mut events, "spontaneous disconnect", |event| {
        matches!(
            event,
            WlanEvent::Link {
                id: Some(AssociationId(3)),
                status: LinkStatus::Disconnected,
                ..
            }
        )
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_removes_only_kestrel_networks() {
    let (bus, fake, wpa) = setup().await;
    let foreign = fake.add_foreign_network("wlan0");
    WlanProvider::connect(&wpa, &wlan0(), request("cafe", ProfileSecurity::Open, None))
        .await
        .unwrap();
    assert_eq!(fake.network_count(), 2);
    // A new process (after a crash) sweeps what the old one left.
    drop(wpa);
    let restarted = WpaSupplicant::new(bus.connect().await).await.unwrap();
    restarted.sweep().await.unwrap();
    assert_eq!(
        fake.network_count(),
        1,
        "the foreign network {foreign:?} must survive"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_supplicant_appears_without_restarting_the_adapter() {
    let bus = TestBus::start();
    let wpa = WpaSupplicant::new(bus.connect().await).await.unwrap();
    let mut events = wpa.subscribe();
    assert_eq!(wpa.devices().await.unwrap().len(), 0);
    wpa.sweep().await.unwrap();

    let _service = FakeWpa::start(&bus.address, &["wlan0"]).await.unwrap();
    next_matching(
        &mut events,
        "late station",
        |event| matches!(event, WlanEvent::DeviceAdded(device) if device.name == wlan0()),
    )
    .await;
    let devices = wpa.devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, wlan0());
    assert!(devices[0].capabilities.p2p);
    assert!(devices[0].capabilities.access_point);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_restart_removes_and_re_adds_devices() {
    let (_bus, fake, wpa) = setup().await;
    let mut events = WlanProvider::subscribe(&wpa);
    fake.vanish().await.unwrap();
    next_matching(&mut events, "device removed", |e| {
        matches!(e, WlanEvent::DeviceRemoved(_))
    })
    .await;
    assert_eq!(wpa.devices().await.unwrap().len(), 0);
    fake.reappear().await.unwrap();
    next_matching(&mut events, "device added", |e| {
        matches!(e, WlanEvent::DeviceAdded(_))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2p_discovery_negotiation_and_group_lifecycle() {
    let (_bus, fake, wpa) = setup().await;
    let p2p = wpa.p2p().unwrap();
    let mut events = p2p.subscribe();
    let peer = [2, 0, 0, 0, 0xaa, 0x42];
    fake.add_peer(peer, "Living room TV");

    p2p.configure(
        &wlan0(),
        &kestrel_ports::p2p::P2pDeviceConfig {
            device_name: "Kestrel test".into(),
            wfd_subelements: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(fake.device_name().as_deref(), Some("Kestrel test"));

    p2p.find(&wlan0(), DiscoveryId(1), Duration::from_secs(10))
        .await
        .unwrap();
    let P2pEvent::PeerFound { peer: found, .. } = next_matching(&mut events, "peer", |e| {
        matches!(e, P2pEvent::PeerFound { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(found.name, "Living room TV");
    assert_eq!(found.address, MacAddress::from_octets(peer));
    assert_eq!(found.device_type.as_deref(), Some("10-0050F204-5"));

    let request = P2pConnectRequest {
        peer: found.address,
        method: WpsMethod::DisplayPin,
        go_intent: GoIntent::MAX,
        persistent: false,
        frequency: Some(5180),
    };
    let pin = p2p.connect(&wlan0(), &request).await.unwrap();
    fake.reject_preferred_frequency();
    assert!(matches!(
        p2p.connect(&wlan0(), &request).await,
        Err(kestrel_ports::PortError::ChannelRejected(_))
    ));
    assert_eq!(pin.unwrap().as_str(), "12345670");
    assert!(fake.calls().iter().any(|c| c
        == "P2P.Connect peer=02000000aa42 method=display go_intent=15 pin=- frequency=Some(5180)"));

    fake.start_group("wlan0", "p2p-wlan0-0", true)
        .await
        .unwrap();
    next_matching(&mut events, "negotiated", |e| {
        matches!(
            e,
            P2pEvent::GoNegotiationSucceeded {
                role: P2pRole::GroupOwner,
                ..
            }
        )
    })
    .await;
    let P2pEvent::GroupStarted {
        device,
        group_if,
        role,
    } = next_matching(&mut events, "group", |e| {
        matches!(e, P2pEvent::GroupStarted { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(
        (device, group_if.as_str(), role),
        (wlan0(), "p2p-wlan0-0", P2pRole::GroupOwner)
    );
    // Group interfaces are never offered as devices.
    assert_eq!(wpa.devices().await.unwrap().len(), 1);

    p2p.remove_group(&wlan0(), &group_if).await.unwrap();
    next_matching(&mut events, "group finished", |e| {
        matches!(e, P2pEvent::GroupFinished { .. })
    })
    .await;

    fake.request_negotiation("wlan0", peer, 4).await.unwrap();
    let P2pEvent::NegotiationRequest { method, .. } = next_matching(&mut events, "request", |e| {
        matches!(e, P2pEvent::NegotiationRequest { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(method, RequestedMethod::PushButton);

    fake.fail_negotiation("wlan0", 9).await.unwrap();
    next_matching(&mut events, "failure", |e| {
        matches!(e, P2pEvent::GoNegotiationFailed { status: 9, .. })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_group_adds_an_autonomous_group() {
    let (_bus, fake, wpa) = setup().await;
    let p2p = wpa.p2p().unwrap();
    let mut events = p2p.subscribe();

    p2p.start_group(
        &wlan0(),
        &P2pGroupRequest {
            frequency: Some(2412),
            persistent: false,
        },
    )
    .await
    .unwrap();
    assert!(
        fake.calls()
            .iter()
            .any(|c| c == "P2P.GroupAdd frequency=2412")
    );

    let P2pEvent::GroupStarted {
        device,
        group_if,
        role,
    } = next_matching(&mut events, "autonomous group", |e| {
        matches!(e, P2pEvent::GroupStarted { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(
        (device, group_if.as_str(), role),
        (wlan0(), "p2p-wlan0-0", P2pRole::GroupOwner)
    );

    p2p.authorize_group(&wlan0(), &group_if).await.unwrap();
    assert!(
        fake.calls()
            .iter()
            .any(|c| c == "WPS.Start role=registrar type=pbc")
    );

    p2p.remove_group(&wlan0(), &group_if).await.unwrap();
    next_matching(&mut events, "group finished", |e| {
        matches!(e, P2pEvent::GroupFinished { .. })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_removes_leftover_groups() {
    let (bus, fake, wpa) = setup().await;
    fake.start_group("wlan0", "p2p-wlan0-0", false)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(wpa);
    let restarted = WpaSupplicant::new(bus.connect().await).await.unwrap();
    restarted.sweep().await.unwrap();
    for _ in 0..50 {
        if fake.interface_names() == ["wlan0"] {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("group survived the sweep: {:?}", fake.interface_names());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unrelated_bus_clients_coming_and_going_change_nothing() {
    let (bus, _fake, wpa) = setup().await;
    let mut events = WlanProvider::subscribe(&wpa);
    for _ in 0..3 {
        drop(bus.connect().await);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(
                event,
                WlanEvent::DeviceRemoved(_) | WlanEvent::DeviceAdded(_)
            ),
            "spurious {event:?}"
        );
    }
    assert_eq!(wpa.devices().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attaches_sysfs_interfaces_when_supplicant_starts_empty() {
    let bus = TestBus::start();
    let fake = FakeWpa::start(&bus.address, &[]).await.unwrap();
    let sysfs = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(sysfs.path().join("wlp0s20f3/wireless")).unwrap();
    std::fs::write(
        sysfs.path().join("wlp0s20f3/address"),
        "40:c7:3c:ce:ba:9e\n",
    )
    .unwrap();
    std::fs::create_dir_all(sysfs.path().join("enp0s31f6")).unwrap();

    let file = sysfs.path().join("client.conf");
    std::fs::write(&file, include_str!("../../../data/wpa-client.conf")).unwrap();
    let wpa = WpaSupplicant::with_client_config(bus.connect().await, sysfs.path(), &file)
        .await
        .unwrap();
    assert!(
        fake.calls()
            .contains(&format!("ConfigFile {}", file.display()))
    );
    let devices = wpa.devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name.as_str(), "wlp0s20f3");
    assert_eq!(
        devices[0].address,
        Some(MacAddress::parse("40:c7:3c:ce:ba:9e").unwrap())
    );
    assert!(
        fake.calls()
            .contains(&"CreateInterface wlp0s20f3".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2p_over_truncated_p2p_dev_interface() {
    let bus = TestBus::start();
    let fake = FakeWpa::start(&bus.address, &["wlp0s20f3", "p2p-dev-wlp0s20"])
        .await
        .unwrap();
    let wpa = WpaSupplicant::new(bus.connect().await).await.unwrap();
    let device = InterfaceName::new("wlp0s20f3").unwrap();
    let devices = wpa.devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, device);

    let p2p = wpa.p2p().unwrap();
    let mut events = p2p.subscribe();
    let peer = [2, 0, 0, 0, 0xaa, 0x77];
    fake.add_peer(peer, "Android Phone");

    p2p.find(&device, DiscoveryId(1), Duration::from_secs(10))
        .await
        .unwrap();
    let P2pEvent::PeerFound {
        device: found_on,
        peer: found,
    } = next_matching(&mut events, "peer on truncated p2p-dev", |e| {
        matches!(e, P2pEvent::PeerFound { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(found_on, device);
    assert_eq!(found.name, "Android Phone");

    fake.start_group("p2p-dev-wlp0s20", "p2p-wlp0s20f3-0", true)
        .await
        .unwrap();
    let P2pEvent::GroupStarted {
        device: started_on,
        group_if,
        role,
    } = next_matching(&mut events, "group on truncated p2p-dev", |e| {
        matches!(e, P2pEvent::GroupStarted { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(started_on, device);
    assert_eq!(group_if.as_str(), "p2p-wlp0s20f3-0");
    assert_eq!(role, P2pRole::GroupOwner);

    p2p.remove_group(&device, &group_if).await.unwrap();
    let P2pEvent::GroupFinished {
        device: finished_on,
        ..
    } = next_matching(&mut events, "group finished on truncated p2p-dev", |e| {
        matches!(e, P2pEvent::GroupFinished { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(finished_on, device);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn softap_starts_tracks_clients_and_stops_cleanly() {
    let (_bus, fake, wpa) = setup().await;
    let ap = wpa.ap().unwrap();
    let mut events = ap.subscribe();
    ap.start_ap(
        &wlan0(),
        &ApStartRequest {
            id: kestrel_ports::ap::ApId(1),
            ssid: Ssid::new("kestrel-hotspot").unwrap(),
            security: HotspotSecurity::WpaPersonal,
            secret: Some(Secret::new("hotspot-pass")),
            frequency: Some(2437),
            hidden: false,
        },
    )
    .await
    .unwrap();
    next_matching(&mut events, "ap started", |e| {
        matches!(
            e,
            ApEvent::Started {
                frequency: 2437,
                ..
            }
        )
    })
    .await;

    fake.authorize_sta("wlan0", "02:11:22:33:44:55")
        .await
        .unwrap();
    let ApEvent::ClientConnected { mac, .. } = next_matching(&mut events, "sta authorized", |e| {
        matches!(e, ApEvent::ClientConnected { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(mac.to_string(), "02:11:22:33:44:55");

    ap.stop_ap(&wlan0()).await.unwrap();
    next_matching(&mut events, "ap stopped", |e| {
        matches!(e, ApEvent::Stopped { .. })
    })
    .await;
    assert_eq!(fake.network_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enterprise_uploads_blobs_and_maps_eap_failure() {
    let (_bus, fake, wpa) = setup().await;
    fake.add_access_point("corp", Some("good-eap-pw"), "wpa3-enterprise")
        .await
        .unwrap();
    let mut events = WlanProvider::subscribe(&wpa);

    let bad_req = ConnectRequest {
        id: AssociationId(1),
        ssid: Ssid::new("corp").unwrap(),
        security: ProfileSecurity::Wpa3Enterprise,
        secrets: ProfileSecrets {
            passphrase: None,
            private_key: Some(Secret::new(
                "-----BEGIN PRIVATE KEY-----\nMAowAwIBAQMDAAEC\n-----END PRIVATE KEY-----\n",
            )),
            private_key_password: None,
        },
        enterprise: Some(EnterpriseConnect {
            config: EnterpriseConfig {
                eap: EapMethod::Tls,
                identity: "alice@corp.example".into(),
                anonymous_identity: None,
                phase2: None,
                ca_cert: None,
                system_ca: false,
                client_cert: None,
                domain_suffix_match: Some("radius.corp.example".into()),
                altsubject_match: Vec::new(),
            },
            ca_cert_pem: Some(b"CA-PEM".to_vec()),
            client_cert_pem: Some(b"CERT-PEM".to_vec()),
        }),
        hidden: false,
        bssid: None,
    };
    WlanProvider::connect(&wpa, &wlan0(), bad_req)
        .await
        .unwrap();
    next_matching(&mut events, "eap auth failed", |e| {
        matches!(
            e,
            WlanEvent::AuthFailed {
                id: AssociationId(1),
                ..
            }
        )
    })
    .await;
    assert_eq!(
        fake.blob_names("wlan0"),
        vec!["kestrel-ca", "kestrel-cert", "kestrel-key"]
    );

    wpa.disconnect(&wlan0()).await.unwrap();
    assert_eq!(fake.blob_names("wlan0"), [] as [std::string::String; 0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_p2p_events_and_reinvocation() {
    let (_bus, fake, wpa) = setup().await;
    let p2p = wpa.p2p().unwrap();
    let mut events = p2p.subscribe();
    let peer = MacAddress::from_octets([2, 0, 0, 0, 0xbb, 0x11]);
    fake.add_peer(peer.octets(), "Saved Phone");

    fake.emit_persistent_group(
        "wlan0",
        "DIRECT-ab-Kestrel",
        "02:00:00:00:aa:01",
        "p2p-secret-psk",
        true,
    )
    .await
    .unwrap();
    let P2pEvent::PersistentGroupFormed {
        role,
        ssid,
        go_address,
        psk,
        ..
    } = next_matching(&mut events, "persistent group formed", |e| {
        matches!(e, P2pEvent::PersistentGroupFormed { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(role, P2pRole::GroupOwner);
    assert_eq!(ssid.to_string(), "DIRECT-ab-Kestrel");
    assert_eq!(go_address.to_string(), "02:00:00:00:aa:01");
    assert_eq!(psk.expose(), "p2p-secret-psk");

    p2p.connect_persistent(
        &wlan0(),
        &PersistentGroupConnect {
            peer,
            role: P2pRole::Client,
            ssid,
            go_address,
            psk,
            frequency: Some(2412),
        },
    )
    .await
    .unwrap();
    assert!(fake.calls().iter().any(|c| c == "P2P.AddPersistentGroup"));
    assert!(
        fake.calls()
            .iter()
            .any(|c| c == "P2P.Invite peer=02000000bb11")
    );
    assert_eq!(fake.persistent_group_count(), 1);

    wpa.sweep().await.unwrap();
    assert_eq!(fake.persistent_group_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_burst_during_large_scan_does_not_deadlock() {
    let (_bus, fake, wpa) = setup().await;
    fake.add_access_point("测试网络", Some("utf8-wpa2-secret"), "wpa2")
        .await
        .unwrap();
    for i in 0..79 {
        fake.add_access_point(&format!("ap-{i:02}"), None, "open")
            .await
            .unwrap();
    }
    let mut events = WlanProvider::subscribe(&wpa);

    // Trigger a large scan while simultaneously flooding >64 native
    // `Interface.PropertiesChanged` signals to prove `zbus::MessageStream`
    // draining cannot deadlock the shared `zbus::Connection`.
    wpa.start_scan(&wlan0(), ScanId(1), None).await.unwrap();
    fake.flood_properties_changed("wlan0", 200).await.unwrap();

    let WlanEvent::ScanFinished {
        id: Some(ScanId(1)),
        result,
        ..
    } = next_matching(&mut events, "large scan", |e| {
        matches!(e, WlanEvent::ScanFinished { .. })
    })
    .await
    else {
        unreachable!()
    };
    let bss_list = result.unwrap();
    assert!(
        bss_list.len() >= 80,
        "expected >=80 BSSs, got {}",
        bss_list.len()
    );
    assert!(
        bss_list
            .iter()
            .any(|b| b.ssid.to_string_lossy() == "测试网络")
    );

    WlanProvider::connect(
        &wpa,
        &wlan0(),
        ConnectRequest {
            id: AssociationId(1),
            ssid: Ssid::new("测试网络").unwrap(),
            security: ProfileSecurity::WpaPersonal,
            secrets: ProfileSecrets::from_passphrase(Secret::new("utf8-wpa2-secret")),
            enterprise: None,
            hidden: false,
            bssid: None,
        },
    )
    .await
    .unwrap();
    next_matching(&mut events, "utf8 ssid connected via native signal", |e| {
        matches!(
            e,
            WlanEvent::Link {
                status: LinkStatus::Connected { ssid, .. },
                ..
            } if ssid.to_string_lossy() == "测试网络"
        )
    })
    .await;

    wpa.disconnect(&wlan0()).await.unwrap();
    next_matching(&mut events, "disconnected after burst", |e| {
        matches!(
            e,
            WlanEvent::Link {
                status: LinkStatus::Disconnected,
                ..
            }
        )
    })
    .await;
}

#[tokio::test]
async fn unsupported_client_config_retries_once_with_supplicant_defaults() {
    let bus = TestBus::start();
    let fake = FakeWpa::start(&bus.address, &[]).await.unwrap();
    fake.reject_client_config();
    let sysfs = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(sysfs.path().join("wlan0/wireless")).unwrap();
    let file = sysfs.path().join("client.conf");
    std::fs::write(&file, "p2p_add_cli_chan=1").unwrap();
    let wpa = WpaSupplicant::with_client_config(bus.connect().await, sysfs.path(), &file)
        .await
        .unwrap();
    assert_eq!(wpa.devices().await.unwrap().len(), 1);
    let calls = fake.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("ConfigFile "))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "CreateInterface wlan0")
            .count(),
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_stop_signals_keep_their_identity_on_the_private_bus() {
    let (_bus, _fake, wpa) = setup().await;
    let p2p = wpa.p2p().unwrap();
    let mut events = p2p.subscribe();
    let device = wlan0();
    for id in [DiscoveryId(5), DiscoveryId(6)] {
        p2p.find(&device, id, Duration::from_secs(5)).await.unwrap();
        p2p.stop_find(&device).await.unwrap();
        let event = next_matching(&mut events, "stop", |event| {
            matches!(event, P2pEvent::FindStopped { .. })
        })
        .await;
        assert_eq!(
            event,
            P2pEvent::FindStopped {
                device: device.clone(),
                id
            }
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_hotspot_stop_does_not_disconnect_the_station() {
    let (_bus, fake, backend) = setup().await;
    let mut events = WlanProvider::subscribe(&backend);
    backend
        .connect(&wlan0(), request("cafe", ProfileSecurity::Open, None))
        .await
        .unwrap();
    next_matching(&mut events, "link up", |event| {
        matches!(
            event,
            WlanEvent::Link {
                status: LinkStatus::Connected { .. },
                ..
            }
        )
    })
    .await;
    let ap = backend.ap().unwrap();
    let mut ap_events = ap.subscribe();
    let before = fake.calls();
    ap.stop_ap(&wlan0()).await.unwrap();
    ap.stop_ap(&wlan0()).await.unwrap();
    assert!(ap_events.try_recv().is_err());
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains("Disconnect") || call.contains("Stop"))
            .count(),
        before
            .iter()
            .filter(|call| call.contains("Disconnect") || call.contains("Stop"))
            .count()
    );
    assert_eq!(fake.network_count(), 1);
}

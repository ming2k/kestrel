// SPDX-License-Identifier: LGPL-2.1-or-later

//! The D-Bus server and typed client over a private bus, with the controller
//! driving in-memory fakes.

#![allow(clippy::used_underscore_binding)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kestrel_api::client::{Client, DeviceResolutionError};
use kestrel_api::{Action, AllowAll, ApiError, Authorizer, ProfileSettings, SecretBundle, Server};
use kestrel_catalog::{Catalog, CatalogStores};
use kestrel_controller::{Controller, ControllerConfig, ControllerPorts};
use kestrel_model::{Bss, InterfaceName, MacAddress, P2pRole, Security, Ssid};
use kestrel_ports::p2p::P2pEvent;
use kestrel_testkit::{
    FakeL3, FakeWlan, MemoryCerts, MemoryP2pGroups, MemoryProfiles, MemorySecrets, MemoryState,
};
use zbus::{OwnedVariant, Variant};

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

struct Env {
    bus: TestBus,
    wlan: FakeWlan,
    l3: FakeL3,
    catalog: Catalog,
    controller: Option<Controller>,
    server: Option<Server>,
    client: Client,
}

impl Env {
    async fn start(authorizer: Arc<dyn Authorizer>) -> Self {
        Self::start_with_config(authorizer, ControllerConfig::default()).await
    }

    async fn start_with_config(authorizer: Arc<dyn Authorizer>, config: ControllerConfig) -> Self {
        let bus = TestBus::start();
        let wlan = FakeWlan::new();
        let l3 = FakeL3::new();
        l3.set_dns(vec!["1.1.1.1".parse().unwrap()]);
        wlan.add_device("wlan0");
        wlan.set_visible(vec![Bss {
            ssid: Ssid::new("home").unwrap(),
            bssid: MacAddress::from_octets([2, 0, 0, 0, 0, 1]),
            frequency: 2412,
            signal: -40,
            security: Security::Wpa2Psk,
        }]);
        let catalog = Catalog::open(CatalogStores {
            profiles: Arc::new(MemoryProfiles::default()),
            secrets: Arc::new(MemorySecrets::default()),
            certs: Arc::new(MemoryCerts::default()),
            p2p_groups: Arc::new(MemoryP2pGroups::default()),
        })
        .await
        .unwrap();
        let controller = Controller::start(
            config,
            ControllerPorts {
                wlan: Arc::new(wlan.clone()),
                l3: Arc::new(l3.clone()),
                state: Arc::new(MemoryState::default()),
            },
            catalog.clone(),
        )
        .await
        .unwrap();
        let server = Server::serve(
            bus.connect().await,
            controller.handle(),
            catalog.clone(),
            authorizer,
        )
        .await
        .unwrap();
        let client = Client::new(bus.connect().await).await.unwrap();
        Self {
            bus,
            wlan,
            l3,
            catalog,
            controller: Some(controller),
            server: Some(server),
            client,
        }
    }

    async fn stop(mut self) {
        if let Some(server) = self.server.take() {
            server.stop().await;
        }
        if let Some(controller) = self.controller.take() {
            controller.shutdown().await;
        }
    }
}

fn secrets(passphrase: &str) -> SecretBundle {
    if passphrase.is_empty() {
        SecretBundle::new()
    } else {
        HashMap::from([("passphrase".to_owned(), passphrase.to_owned())])
    }
}

fn settings(pairs: &[(&str, Variant<'_>)]) -> ProfileSettings {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), OwnedVariant::try_from(v.clone()).unwrap()))
        .collect()
}

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..300 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn error_name(error: &zbus::Error) -> String {
    match error {
        zbus::Error::MethodError(name, _, _) => name.to_string(),
        other => other.to_string(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn profile_lifecycle_and_station_connection() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let manager = env.client.manager().await.unwrap();
    assert!(manager.wireless_enabled().await.unwrap());

    let devices = env.client.devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    let device = &devices[0];
    assert_eq!(
        manager.list_devices().await.unwrap(),
        [zbus::OwnedObjectPath::from(
            device.inner().path().to_owned()
        )]
    );
    assert_eq!(device.interface().await.unwrap(), "wlan0");
    assert_eq!(
        device.capabilities().await.unwrap(),
        ["station", "p2p", "access-point"]
    );

    // Validation errors carry a stable name.
    let error = manager
        .add_profile(settings(&[("ssid", Variant::from("home"))]), secrets(""))
        .await
        .unwrap_err();
    assert_eq!(
        error_name(&error),
        "com.hihusky.Kestrel.Error.InvalidArgument"
    );

    let path = manager
        .add_profile(
            settings(&[
                ("ssid", Variant::from("home")),
                ("security", Variant::from("wpa-personal")),
                ("priority", Variant::from(3i32)),
            ]),
            secrets("correct horse battery staple"),
        )
        .await
        .unwrap();
    let profile = env.client.profile(path.clone()).await.unwrap();
    // A returned path is usable at once.
    assert_ne!(profile.id().await.unwrap(), "");
    eventually("profile exported", || async {
        profile.has_secret().await.unwrap_or(false)
    })
    .await;
    let exported = profile.settings().await.unwrap();
    assert_eq!(
        String::try_from(exported["ssid"].try_clone().unwrap()).unwrap(),
        "home"
    );
    assert!(!exported.contains_key("psk"), "secrets are never exported");
    let snapshots = env.client.profile_snapshots().await.unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].path, path);
    assert_eq!(snapshots[0].id, profile.id().await.unwrap());
    assert_eq!(snapshots[0].settings, exported);
    assert!(snapshots[0].has_secret);

    // Autoconnect picks it up; the device object follows.
    eventually("connected", || async {
        device.state().await.unwrap() == "connected"
    })
    .await;
    assert_eq!(device.active_profile().await.unwrap(), path);
    assert_eq!(device.frequency().await.unwrap(), 2412);
    assert_eq!(device.security().await.unwrap(), "wpa2-psk");
    assert_eq!(device.dns().await.unwrap(), ["1.1.1.1"]);
    assert_eq!(device.online_state().await.unwrap(), "online");
    eventually("manager online", || async {
        manager.online_state().await.unwrap() == "online"
    })
    .await;
    assert!(manager.wireless_hardware_enabled().await.unwrap());
    let results = device.get_scan_results().await.unwrap();
    assert_eq!(results[0].5, path, "scan result links to saved profile");
    assert!(
        env.l3
            .bindings()
            .contains_key(&InterfaceName::new("wlan0").unwrap())
    );

    device.disconnect().await.unwrap();
    eventually("idle", || async { device.state().await.unwrap() == "idle" }).await;
    assert!(!device.autoconnect_enabled().await.unwrap());
    device.connect(&path.as_ref()).await.unwrap();
    eventually("reconnected", || async {
        device.state().await.unwrap() == "connected"
    })
    .await;

    profile
        .update(
            settings(&[("name", Variant::from("Home"))]),
            "keep",
            secrets(""),
        )
        .await
        .unwrap();
    eventually("renamed", || async {
        profile
            .settings()
            .await
            .ok()
            .and_then(|s| {
                s.get("name")
                    .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            })
            .as_deref()
            == Some("Home")
    })
    .await;

    profile.delete().await.unwrap();
    eventually("profile gone", || async {
        env.client.profiles().await.unwrap().is_empty()
    })
    .await;
    eventually("disconnected", || async {
        device.state().await.unwrap() == "idle"
    })
    .await;

    let results = device.get_scan_results().await.unwrap();
    assert_eq!(results[0].0, "home");
    assert_eq!(results[0].4, "wpa2-psk");
    assert_eq!(results[0].5.as_str(), "/", "deleted profile is unlinked");

    manager.set_wireless_enabled(false).await.unwrap();
    // The two proxies apply their property change signals independently.
    eventually("device and manager disabled", || async {
        device.state().await.unwrap() == "disabled" && !manager.wireless_enabled().await.unwrap()
    })
    .await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scans_publish_completion_even_for_equal_results_and_failures() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let device = env.client.device("wlan0").await.unwrap();
    assert_eq!(device.scan_generation().await.unwrap(), 0);
    assert_eq!(device.last_scan_time().await.unwrap(), 0);
    for generation in 1..=4 {
        if generation == 3 {
            env.wlan
                .fail_next_scan(kestrel_ports::PortError::Timeout("scan".into()));
        }
        let target = device.request_scan().await.unwrap();
        assert_eq!(target, generation);
        eventually("scan completion", || async {
            device.scan_generation().await.unwrap() == target
        })
        .await;
        assert!(!device.scanning().await.unwrap());
        assert!(device.last_scan_time().await.unwrap() > 0);
        assert_eq!(device.get_scan_results().await.unwrap()[0].0, "home");
        assert_eq!(device.last_failure().await.unwrap(), "");
        if generation == 3 {
            assert_eq!(device.scan_failure().await.unwrap(), "timeout");
            assert!(device.scan_failure_detail().await.unwrap().contains("scan"));
        } else {
            assert_eq!(device.scan_failure().await.unwrap(), "");
            assert_eq!(device.scan_failure_detail().await.unwrap(), "");
        }
    }
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_deadline_is_visible_and_clears_on_disconnect() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let device = env.client.device("wlan0").await.unwrap();
    let profile = env
        .client
        .manager()
        .await
        .unwrap()
        .add_profile(
            settings(&[
                ("ssid", Variant::from("test")),
                ("security", Variant::from("open")),
                ("autoconnect", Variant::from(false)),
            ]),
            secrets(""),
        )
        .await
        .unwrap();
    env.wlan
        .fail_next_connect(kestrel_ports::PortError::Timeout("association".into()));
    device.connect(&profile.as_ref()).await.unwrap();
    eventually("backoff", || async {
        device.state().await.unwrap() == "waiting"
    })
    .await;
    assert_eq!(device.attempt().await.unwrap(), 1);
    let (state, active, code, detail, needs_secrets) = device
        .get_connection_status(&profile.as_ref())
        .await
        .unwrap();
    assert!(!needs_secrets);
    assert_eq!(state, "waiting");
    assert_eq!(active, profile);
    assert_eq!(code, "timeout");
    assert!(detail.contains("association"));
    let deadline = device.retry_at_ms().await.unwrap();
    assert!(deadline > 0);
    assert_eq!(device.last_failure().await.unwrap(), "timeout");
    device.scan().await.unwrap();
    eventually("scan during retry", || async {
        device.scan_generation().await.unwrap() > 0
    })
    .await;
    assert_eq!(device.retry_at_ms().await.unwrap(), deadline);
    device.disconnect().await.unwrap();
    eventually("cancelled", || async {
        device.state().await.unwrap() == "idle"
    })
    .await;
    assert_eq!(device.attempt().await.unwrap(), 0);
    assert_eq!(device.retry_at_ms().await.unwrap(), 0);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2p_sessions_are_objects() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let p2p = env.client.p2p("wlan0").await.unwrap();
    let session_path = p2p
        .connect("02:00:00:00:aa:42", "pbc", "", 255, false)
        .await
        .unwrap();
    let session = env.client.session(session_path.clone()).await.unwrap();
    assert_ne!(session.peer().await.unwrap(), "");
    assert_eq!(session.state().await.unwrap(), "negotiating");
    assert_eq!(session.peer().await.unwrap(), "02:00:00:00:aa:42");

    let error = p2p
        .connect("02:00:00:00:aa:43", "pbc", "", 255, false)
        .await
        .unwrap_err();
    assert_eq!(error_name(&error), "com.hihusky.Kestrel.Error.Busy");
    let error = p2p
        .connect("02:00:00:00:aa:43", "keypad", "12345678", 255, false)
        .await
        .unwrap_err();
    assert_eq!(
        error_name(&error),
        "com.hihusky.Kestrel.Error.InvalidArgument"
    );

    let wlan0 = InterfaceName::new("wlan0").unwrap();
    env.wlan.emit_p2p(&P2pEvent::GroupStarted {
        device: wlan0.clone(),
        group_if: InterfaceName::new("p2p-wlan0-0").unwrap(),
        role: P2pRole::GroupOwner,
    });
    eventually("ready", || async {
        session.state().await.unwrap() == "ready"
    })
    .await;
    assert_eq!(session.role().await.unwrap(), "group-owner");
    assert_eq!(session.group_interface().await.unwrap(), "p2p-wlan0-0");

    session.close().await.unwrap();
    eventually("session removed", || async {
        env.client.sessions().await.unwrap().is_empty()
    })
    .await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autonomous_group_is_a_session_without_a_peer() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let p2p = env.client.p2p("wlan0").await.unwrap();
    let session_path = p2p.start_group(2412, false).await.unwrap();
    let session = env.client.session(session_path).await.unwrap();
    assert!(session.autonomous().await.unwrap());
    assert_eq!(session.peer().await.unwrap(), "");
    assert_eq!(session.state().await.unwrap(), "forming");
    assert_eq!(session.role().await.unwrap(), "group-owner");

    let error = p2p.start_group(0, false).await.unwrap_err();
    assert_eq!(error_name(&error), "com.hihusky.Kestrel.Error.Busy");

    env.wlan.emit_p2p(&P2pEvent::GroupStarted {
        device: InterfaceName::new("wlan0").unwrap(),
        group_if: InterfaceName::new("p2p-wlan0-0").unwrap(),
        role: P2pRole::GroupOwner,
    });
    eventually("ready", || async {
        session.state().await.unwrap() == "ready"
    })
    .await;
    assert_eq!(session.group_interface().await.unwrap(), "p2p-wlan0-0");

    session.close().await.unwrap();
    eventually("session removed", || async {
        env.client.sessions().await.unwrap().is_empty()
    })
    .await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2p_set_wfd_subelements_updates_and_clears_advertisement() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let p2p = env.client.p2p("wlan0").await.unwrap();
    let sample = [0x00, 0x00, 0x06, 0x00, 0x10, 0x1c, 0x44, 0x00, 0x32];
    p2p.set_wfd_subelements(&sample).await.unwrap();
    assert_eq!(env.wlan.wfd_subelements().as_deref(), Some(&sample[..]));

    p2p.set_wfd_subelements(&[]).await.unwrap();
    assert_eq!(env.wlan.wfd_subelements(), None);
    env.stop().await;
}

// ---------------------------------------------------------------------------
// Agent
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct AgentState {
    secret_requests: Vec<(String, String)>,
    pins: Vec<String>,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "com.hihusky.Kestrel.Agent.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Declined(String),
}

struct TestAgent {
    state: Arc<Mutex<AgentState>>,
    secret: Option<String>,
}

#[allow(
    clippy::unnecessary_wraps,
    clippy::unused_self,
    clippy::used_underscore_binding,
    clippy::needless_pass_by_value
)]
#[zbus::interface(name = "com.hihusky.Kestrel.Agent")]
impl TestAgent {
    fn request_secret(
        &self,
        _device: zbus::OwnedObjectPath,
        _profile: zbus::OwnedObjectPath,
        ssid: String,
        _security: String,
        reason: String,
    ) -> Result<String, AgentError> {
        self.state
            .lock()
            .unwrap()
            .secret_requests
            .push((ssid, reason));
        self.secret
            .clone()
            .ok_or_else(|| AgentError::Declined("no".into()))
    }

    fn authorize_peer(
        &self,
        _device: zbus::OwnedObjectPath,
        _peer: String,
        _name: String,
        _method: String,
    ) -> Result<(String, String), AgentError> {
        Ok(("pbc".into(), String::new()))
    }

    fn display_pin(&self, _session: zbus::OwnedObjectPath, _peer: String, pin: String) {
        self.state.lock().unwrap().pins.push(pin);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_supplies_secrets_and_is_dropped_with_its_owner() {
    let env = Env::start(Arc::new(AllowAll)).await;
    env.wlan
        .set_password(&Ssid::new("home").unwrap(), "the real password");

    // A separate consumer process, with its own connection, is the agent.
    let agent_connection = env.bus.connect().await;
    let state = Arc::new(Mutex::new(AgentState::default()));
    agent_connection
        .object_server()
        .at(
            "/test/agent",
            TestAgent {
                state: state.clone(),
                secret: Some("the real password".into()),
            },
        )
        .await
        .unwrap();
    let agent_client = Client::new(agent_connection.clone()).await.unwrap();
    let agent_path = zbus::ObjectPath::try_from("/test/agent").unwrap();
    agent_client
        .manager()
        .await
        .unwrap()
        .register_agent(&agent_path)
        .await
        .unwrap();
    // A second agent is refused while the first is alive.
    let error = env
        .client
        .manager()
        .await
        .unwrap()
        .register_agent(&agent_path)
        .await
        .unwrap_err();
    assert_eq!(error_name(&error), "com.hihusky.Kestrel.Error.Busy");

    // A profile without a secret: the agent is asked on first use.
    env.client
        .manager()
        .await
        .unwrap()
        .add_profile(
            settings(&[
                ("ssid", Variant::from("home")),
                ("security", Variant::from("wpa-personal")),
            ]),
            secrets(""),
        )
        .await
        .unwrap();
    let device = env.client.device("wlan0").await.unwrap();
    eventually("connected with the agent's secret", || async {
        device.state().await.unwrap() == "connected"
    })
    .await;
    assert_eq!(
        state.lock().unwrap().secret_requests,
        [("home".to_owned(), "secrets-required".to_owned())]
    );

    // The agent's owner leaves; a new agent may register.
    drop(agent_client);
    drop(agent_connection);
    let again = env.client.manager().await.unwrap();
    eventually("agent slot freed", || async {
        again.register_agent(&agent_path).await.is_ok()
    })
    .await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacement_agent_is_not_cleared_by_previous_owner_disconnect() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let agent_path = zbus::ObjectPath::try_from("/test/agent").unwrap();

    // First agent registers and then disconnects abruptly.
    let agent_connection = env.bus.connect().await;
    let agent_client = Client::new(agent_connection.clone()).await.unwrap();
    agent_client
        .manager()
        .await
        .unwrap()
        .register_agent(&agent_path)
        .await
        .unwrap();
    drop(agent_client);
    drop(agent_connection);

    // Second agent registers as soon as the slot frees and must remain active
    // in RadioCoordinator to serve subsequent secret requests.
    let state_b = Arc::new(Mutex::new(AgentState::default()));
    env.client
        .connection()
        .object_server()
        .at(
            "/test/agent",
            TestAgent {
                state: state_b.clone(),
                secret: Some("office secret".into()),
            },
        )
        .await
        .unwrap();
    let manager = env.client.manager().await.unwrap();
    eventually("agent slot freed", || async {
        manager.register_agent(&agent_path).await.is_ok()
    })
    .await;

    env.wlan.set_visible(vec![Bss {
        ssid: Ssid::new("office").unwrap(),
        bssid: MacAddress::from_octets([2, 0, 0, 0, 0, 2]),
        frequency: 2437,
        signal: -42,
        security: Security::Wpa2Psk,
    }]);
    env.wlan
        .set_password(&Ssid::new("office").unwrap(), "office secret");
    let office_path = manager
        .add_profile(
            settings(&[
                ("ssid", Variant::from("office")),
                ("security", Variant::from("wpa-personal")),
            ]),
            secrets(""),
        )
        .await
        .unwrap();
    let device = env.client.device("wlan0").await.unwrap();
    device.connect(&office_path).await.unwrap();
    eventually("connected with replacement agent's secret", || async {
        device.state().await.unwrap() == "connected" && device.ssid().await.unwrap() == "office"
    })
    .await;
    assert_eq!(
        state_b.lock().unwrap().secret_requests,
        [("office".to_owned(), "secrets-required".to_owned())]
    );
    env.stop().await;
}

// ---------------------------------------------------------------------------
// Authorization
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ToggleAuthorizer {
    allow_all: std::sync::atomic::AtomicBool,
    denied: Mutex<Vec<Action>>,
}

impl ToggleAuthorizer {
    fn new(allow_all: bool) -> Self {
        Self {
            allow_all: std::sync::atomic::AtomicBool::new(allow_all),
            denied: Mutex::new(Vec::new()),
        }
    }

    fn set_allow_all(&self, allow: bool) {
        self.allow_all
            .store(allow, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl Authorizer for ToggleAuthorizer {
    async fn check(&self, _sender: &str, action: Action) -> Result<(), ApiError> {
        if self.allow_all.load(std::sync::atomic::Ordering::SeqCst) {
            Ok(())
        } else {
            self.denied.lock().unwrap().push(action);
            Err(ApiError::AccessDenied("test policy".into()))
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn every_mutation_is_authorized() {
    let auth = Arc::new(ToggleAuthorizer::new(true));
    let env = Env::start(auth.clone()).await;
    let manager = env.client.manager().await.unwrap();
    let device = env.client.device("wlan0").await.unwrap();
    let p2p = env.client.p2p("wlan0").await.unwrap();
    let hotspot = env.client.hotspot("wlan0").await.unwrap();

    // Seed objects while authorization is enabled.
    let profile_path = manager
        .add_profile(
            settings(&[
                ("ssid", Variant::from("home")),
                ("security", Variant::from("open")),
            ]),
            secrets(""),
        )
        .await
        .unwrap();
    let cert_path = manager
        .import_certificate("Auth CA", TEST_CERT_PEM)
        .await
        .unwrap();
    let session_path = p2p
        .connect("02:00:00:00:aa:42", "pbc", "", 255, false)
        .await
        .unwrap();
    env.wlan.emit_p2p(&P2pEvent::PersistentGroupFormed {
        device: InterfaceName::new("wlan0").unwrap(),
        role: P2pRole::GroupOwner,
        ssid: Ssid::new("DIRECT-auth").unwrap(),
        go_address: MacAddress::from_octets([2, 0, 0, 0, 0, 0x66]),
        psk: kestrel_model::Secret::new("group-psk"),
    });
    eventually("persistent group exported", || async {
        !env.client.p2p_groups().await.unwrap().is_empty()
    })
    .await;
    let group_path: zbus::OwnedObjectPath = env.client.p2p_groups().await.unwrap()[0]
        .inner()
        .path()
        .to_owned()
        .into();
    let profile = env.client.profile(profile_path.clone()).await.unwrap();
    let cert = env.client.certificate(cert_path).await.unwrap();
    let group = env.client.p2p_group(group_path.clone()).await.unwrap();
    let session = env.client.session(session_path).await.unwrap();
    let agent_path = zbus::ObjectPath::try_from("/test/agent").unwrap();
    manager.register_agent(&agent_path).await.unwrap();

    // Wrong path on unregister must fail even for the owner; another peer must also fail.
    let wrong_path = zbus::ObjectPath::try_from("/test/other").unwrap();
    assert_eq!(
        error_name(&manager.unregister_agent(&wrong_path).await.unwrap_err()),
        "com.hihusky.Kestrel.Error.AccessDenied"
    );
    let other_client = Client::new(env.bus.connect().await).await.unwrap();
    assert_eq!(
        error_name(
            &other_client
                .manager()
                .await
                .unwrap()
                .unregister_agent(&agent_path)
                .await
                .unwrap_err()
        ),
        "com.hihusky.Kestrel.Error.AccessDenied"
    );
    manager.unregister_agent(&agent_path).await.unwrap();

    // Deny all actions and verify every mutating method fails with AccessDenied.
    auth.set_allow_all(false);
    let denied: Vec<zbus::Error> = vec![
        manager.set_wireless_enabled(false).await.unwrap_err(),
        manager
            .add_profile(
                settings(&[
                    ("ssid", Variant::from("blocked")),
                    ("security", Variant::from("open")),
                ]),
                secrets(""),
            )
            .await
            .unwrap_err(),
        manager
            .import_certificate("Blocked", TEST_CERT_PEM)
            .await
            .unwrap_err(),
        manager.register_agent(&agent_path).await.unwrap_err(),
        device.scan().await.unwrap_err(),
        device.connect(&profile_path.as_ref()).await.unwrap_err(),
        device.disconnect().await.unwrap_err(),
        device.set_autoconnect(false).await.unwrap_err(),
        p2p.find(10).await.unwrap_err(),
        p2p.stop_find().await.unwrap_err(),
        p2p.set_wfd_subelements(&[0, 1]).await.unwrap_err(),
        p2p.connect("02:00:00:00:aa:42", "pbc", "", 255, false)
            .await
            .unwrap_err(),
        p2p.start_group(0, false).await.unwrap_err(),
        p2p.connect_persistent(&group_path.as_ref(), "", 0)
            .await
            .unwrap_err(),
        p2p.start_persistent_group(&group_path.as_ref(), 0)
            .await
            .unwrap_err(),
        hotspot
            .start(
                settings(&[
                    ("ssid", Variant::from("blocked-ap")),
                    ("security", Variant::from("open")),
                ]),
                "",
            )
            .await
            .unwrap_err(),
        hotspot.stop().await.unwrap_err(),
        profile
            .update(
                settings(&[("name", Variant::from("Blocked"))]),
                "keep",
                secrets(""),
            )
            .await
            .unwrap_err(),
        profile.delete().await.unwrap_err(),
        cert.delete().await.unwrap_err(),
        group.delete().await.unwrap_err(),
        session.close().await.unwrap_err(),
    ];
    for err in &denied {
        assert_eq!(error_name(err), "com.hihusky.Kestrel.Error.AccessDenied");
    }
    // Read-only calls still succeed.
    assert!(manager.wireless_enabled().await.unwrap());
    assert_eq!(manager.default_device().await.unwrap(), "");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn polkit_authorizer_checks_authority_allow_and_deny() {
    struct MockAuthority {
        allow: std::sync::atomic::AtomicBool,
    }

    #[zbus::interface(name = "org.freedesktop.PolicyKit1.Authority")]
    impl MockAuthority {
        #[allow(clippy::unused_self, clippy::needless_pass_by_value)]
        fn check_authorization(
            &self,
            _subject: (String, HashMap<String, zbus::OwnedVariant>),
            action_id: String,
            _details: HashMap<String, String>,
            _flags: u32,
            _cancellation_id: String,
        ) -> (bool, bool, HashMap<String, String>) {
            assert_eq!(action_id, "com.hihusky.kestrel.toggle-wireless");
            let ok = self.allow.load(std::sync::atomic::Ordering::SeqCst);
            (ok, false, HashMap::new())
        }
    }

    let bus = TestBus::start();
    let authority_conn = bus.connect().await;
    authority_conn
        .object_server()
        .at(
            "/org/freedesktop/PolicyKit1/Authority",
            MockAuthority {
                allow: std::sync::atomic::AtomicBool::new(true),
            },
        )
        .await
        .unwrap();
    authority_conn
        .request_name("org.freedesktop.PolicyKit1")
        .await
        .unwrap();

    let polkit = kestrel_api::Polkit::new(bus.connect().await);
    polkit
        .check(":1.99", Action::ToggleWireless)
        .await
        .expect("authorized by mock polkit");

    let iface = authority_conn
        .object_server()
        .interface::<_, MockAuthority>("/org/freedesktop/PolicyKit1/Authority")
        .await
        .unwrap();
    iface
        .get()
        .await
        .allow
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let err = polkit
        .check(":1.99", Action::ToggleWireless)
        .await
        .unwrap_err();
    assert!(matches!(err, ApiError::AccessDenied(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn register_agent_caller_disconnect_during_auth_does_not_strand_slot() {
    #[derive(Debug)]
    struct DelayedAllow {
        entered: Arc<tokio::sync::Notify>,
        proceed: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Authorizer for DelayedAllow {
        async fn check(&self, _sender: &str, action: Action) -> Result<(), ApiError> {
            if action == Action::RegisterAgent {
                self.entered.notify_one();
                self.proceed.notified().await;
            }
            Ok(())
        }
    }

    let entered = Arc::new(tokio::sync::Notify::new());
    let proceed = Arc::new(tokio::sync::Notify::new());
    let env = Env::start(Arc::new(DelayedAllow {
        entered: entered.clone(),
        proceed: proceed.clone(),
    }))
    .await;

    let doomed_conn = env.bus.connect().await;
    let doomed_client = Client::new(doomed_conn.clone()).await.unwrap();
    let doomed_mgr = doomed_client.manager().await.unwrap();
    let agent_path = zbus::ObjectPath::try_from("/test/agent").unwrap();
    let reg_task = tokio::spawn({
        let path = agent_path.to_owned();
        async move { doomed_mgr.register_agent(&path.as_ref()).await }
    });

    // Wait until the server is blocked inside authorization, then drop the caller.
    entered.notified().await;
    reg_task.abort();
    drop(doomed_client);
    drop(doomed_conn);
    tokio::time::sleep(Duration::from_millis(50)).await;
    proceed.notify_waiters();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // A healthy client can still register without hitting Busy.
    let healthy_mgr = env.client.manager().await.unwrap();
    let ok_task = tokio::spawn({
        let path = agent_path.to_owned();
        async move { healthy_mgr.register_agent(&path.as_ref()).await }
    });
    entered.notified().await;
    proceed.notify_waiters();
    ok_task
        .await
        .unwrap()
        .expect("slot must remain free after dead caller");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wfd_subelements_limit_and_p2p_group_change_propagation() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let p2p = env.client.p2p("wlan0").await.unwrap();
    let oversized = vec![0u8; 1025];
    let err = p2p.set_wfd_subelements(&oversized).await.unwrap_err();
    assert_eq!(
        error_name(&err),
        "com.hihusky.Kestrel.Error.InvalidArgument"
    );

    let go = MacAddress::from_octets([2, 0, 0, 0, 0, 0x77]);
    env.wlan.emit_p2p(&P2pEvent::PersistentGroupFormed {
        device: InterfaceName::new("wlan0").unwrap(),
        role: P2pRole::GroupOwner,
        ssid: Ssid::new("DIRECT-sync").unwrap(),
        go_address: go,
        psk: kestrel_model::Secret::new("group-psk-1"),
    });
    eventually("persistent group exported", || async {
        !env.client.p2p_groups().await.unwrap().is_empty()
    })
    .await;
    let group = env.client.p2p_groups().await.unwrap().pop().unwrap();
    assert_eq!(group.role().await.unwrap(), "group-owner");
    assert_eq!(group.peer().await.unwrap(), "");

    // Updating the group in catalog propagates CatalogEvent::P2pGroupChanged to D-Bus.
    let peer = MacAddress::from_octets([2, 0, 0, 0, 0, 0x88]);
    env.catalog
        .save_formed_p2p_group(kestrel_catalog::FormedP2pGroup {
            role: P2pRole::GroupOwner,
            ssid: Ssid::new("DIRECT-sync").unwrap(),
            go_address: go,
            peer: Some(peer),
            fallback_name: "DIRECT-sync".into(),
            psk: kestrel_model::Secret::new("group-psk-2"),
            at: 1_750_000_000,
        })
        .await
        .unwrap();
    eventually("persistent group updated", || async {
        group.last_connected().await.unwrap() == 1_750_000_000
            && group.peer().await.unwrap() == "02:00:00:00:00:88"
    })
    .await;
    env.stop().await;
}

// ---------------------------------------------------------------------------
// The reference documentation matches what is exported.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet};

/// Member names per interface, from `docs/reference/dbus-api.md`: every backticked
/// name in the first column of each interface's table, without arguments.
fn documented() -> BTreeMap<String, BTreeSet<String>> {
    let doc = include_str!("../../../docs/reference/dbus-api.md");
    let mut result = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in doc.lines() {
        if line.starts_with("## ") {
            current = line
                .split('`')
                .find(|part| part.starts_with("com.hihusky.Kestrel."))
                .map(str::to_owned);
            continue;
        }
        let (Some(interface), Some(first)) = (&current, line.strip_prefix('|')) else {
            continue;
        };
        let cell = first.split('|').next().unwrap_or("");
        for (index, part) in cell.split('`').enumerate() {
            let name = part.split('(').next().unwrap_or("").trim();
            if index % 2 == 1 && name.chars().next().is_some_and(char::is_uppercase) {
                result
                    .entry(interface.clone())
                    .or_insert_with(BTreeSet::new)
                    .insert(name.to_owned());
            }
        }
    }
    result
}

async fn exported(connection: &zbus::Connection, path: &str) -> BTreeMap<String, BTreeSet<String>> {
    let proxy = zbus::fdo::IntrospectableProxy::builder(connection)
        .destination(kestrel_api::BUS_NAME)
        .path(path.to_owned())
        .build()
        .await
        .unwrap();
    let xml = proxy.introspect().await.unwrap();
    let mut result = BTreeMap::new();
    for block in xml.split("<interface name=\"").skip(1) {
        let name = block.split('"').next().unwrap().to_owned();
        if !name.starts_with("com.hihusky.Kestrel.") {
            continue;
        }
        let body = block.split("</interface>").next().unwrap();
        let members: BTreeSet<String> = ["<method name=\"", "<property name=\"", "<signal name=\""]
            .iter()
            .flat_map(|tag| {
                body.split(tag)
                    .skip(1)
                    .map(|rest| rest.split('"').next().unwrap().to_owned())
            })
            .collect();
        result.insert(name, members);
    }
    result
}

const TEST_CERT_PEM: &str =
    "-----BEGIN CERTIFICATE-----\nMAowAwIBAQMDAAEC\n-----END CERTIFICATE-----\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reference_documentation_matches_the_exported_api() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let profile = env
        .client
        .manager()
        .await
        .unwrap()
        .add_profile(
            settings(&[
                ("ssid", Variant::from("doc")),
                ("security", Variant::from("open")),
            ]),
            secrets(""),
        )
        .await
        .unwrap();
    let session = env
        .client
        .p2p("wlan0")
        .await
        .unwrap()
        .connect("02:00:00:00:aa:42", "pbc", "", 255, true)
        .await
        .unwrap();
    let certificate = env
        .client
        .manager()
        .await
        .unwrap()
        .import_certificate("Doc CA", TEST_CERT_PEM)
        .await
        .unwrap();
    // A persistent group object appears once the backend provisions one.
    env.wlan.emit_p2p(&P2pEvent::PersistentGroupFormed {
        device: InterfaceName::new("wlan0").unwrap(),
        role: P2pRole::GroupOwner,
        ssid: Ssid::new("DIRECT-doc").unwrap(),
        go_address: MacAddress::from_octets([2, 0, 0, 0, 0, 0x43]),
        psk: kestrel_model::Secret::new("group-psk"),
    });
    eventually("persistent group exported", || async {
        !env.client.p2p_groups().await.unwrap().is_empty()
    })
    .await;
    let connection = env.client.connection().clone();
    let mut actual = BTreeMap::new();
    let mut paths = vec![
        kestrel_api::ROOT_PATH.to_owned(),
        "/com/hihusky/Kestrel/Device/wlan0".to_owned(),
        profile.as_str().to_owned(),
        session.as_str().to_owned(),
        certificate.as_str().to_owned(),
    ];
    for group in env.client.p2p_groups().await.unwrap() {
        paths.push(group.inner().path().as_str().to_owned());
    }
    for path in &paths {
        actual.extend(exported(&connection, path).await);
    }
    let mut documented = documented();
    // Exported by consumers, not by Kestrel.
    documented.remove("com.hihusky.Kestrel.Agent");
    assert_eq!(
        documented.keys().collect::<Vec<_>>(),
        actual.keys().collect::<Vec<_>>(),
        "documented interfaces differ from exported ones"
    );
    for (interface, members) in &actual {
        assert_eq!(
            &documented[interface], members,
            "{interface}: docs/reference/dbus-api.md is out of date"
        );
    }
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hotspot_starts_configures_shared_l3_and_stops() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let device = env.client.device("wlan0").await.unwrap();
    assert_ne!(
        device.supported_security().await.unwrap(),
        [] as [String; 0]
    );

    let hotspot = env.client.hotspot("wlan0").await.unwrap();
    assert_eq!(hotspot.state().await.unwrap(), "stopped");

    hotspot
        .start(
            settings(&[
                ("ssid", Variant::from("kestrel-hotspot")),
                ("security", Variant::from("wpa-personal")),
                ("frequency", Variant::from(2437u32)),
            ]),
            "hotspot-passphrase",
        )
        .await
        .unwrap();
    eventually("hotspot active", || async {
        hotspot.state().await.unwrap() == "active"
    })
    .await;
    assert_eq!(hotspot.ssid().await.unwrap(), "kestrel-hotspot");
    assert_eq!(hotspot.security().await.unwrap(), "wpa-personal");
    assert_eq!(hotspot.frequency().await.unwrap(), 2437);
    assert_ne!(hotspot.gateway().await.unwrap(), "");

    hotspot.stop().await.unwrap();
    eventually("hotspot stopped", || async {
        hotspot.state().await.unwrap() == "stopped"
    })
    .await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn certificate_import_enterprise_profile_and_delete_guard() {
    let env = Env::start(Arc::new(AllowAll)).await;
    let manager = env.client.manager().await.unwrap();
    let ca_path = manager
        .import_certificate("Corp CA", TEST_CERT_PEM)
        .await
        .unwrap();
    let ca = env.client.certificate(ca_path.clone()).await.unwrap();
    let ca_id = ca.id().await.unwrap();
    assert_eq!(ca.name().await.unwrap(), "Corp CA");
    assert_ne!(ca.fingerprint_sha256().await.unwrap(), "");

    let mut bundle = SecretBundle::new();
    bundle.insert("passphrase".to_owned(), "eap-secret".to_owned());
    let profile_path = manager
        .add_profile(
            settings(&[
                ("ssid", Variant::from("corp-wifi")),
                ("security", Variant::from("wpa3-enterprise")),
                ("enterprise.eap", Variant::from("peap")),
                ("enterprise.identity", Variant::from("alice@corp.example")),
                ("enterprise.phase2", Variant::from("mschapv2")),
                ("enterprise.ca_cert", Variant::from(ca_id.as_str())),
                (
                    "enterprise.domain_suffix_match",
                    Variant::from("radius.corp.example"),
                ),
            ]),
            bundle,
        )
        .await
        .unwrap();
    let profile = env.client.profile(profile_path).await.unwrap();
    assert!(profile.has_secret().await.unwrap());
    let exported = profile.settings().await.unwrap();
    assert_eq!(
        String::try_from(exported["enterprise.identity"].try_clone().unwrap()).unwrap(),
        "alice@corp.example"
    );

    // Certificate referenced by a profile cannot be deleted until the profile is deleted.
    let err = ca.delete().await.unwrap_err();
    assert_eq!(error_name(&err), "com.hihusky.Kestrel.Error.Busy");

    profile.delete().await.unwrap();
    eventually("profile removed", || async {
        env.client.profiles().await.unwrap().is_empty()
    })
    .await;
    ca.delete().await.unwrap();
    eventually("cert removed", || async {
        env.client.certificates().await.unwrap().is_empty()
    })
    .await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_p2p_group_lifecycle_and_reconnect() {
    let env = Env::start(Arc::new(AllowAll)).await;
    env.wlan.emit_p2p(&P2pEvent::PersistentGroupFormed {
        device: InterfaceName::new("wlan0").unwrap(),
        role: P2pRole::GroupOwner,
        ssid: Ssid::new("DIRECT-persist").unwrap(),
        go_address: MacAddress::from_octets([2, 0, 0, 0, 0, 0x55]),
        psk: kestrel_model::Secret::new("group-psk"),
    });
    eventually("persistent group exported", || async {
        !env.client.p2p_groups().await.unwrap().is_empty()
    })
    .await;
    let groups = env.client.p2p_groups().await.unwrap();
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group.ssid().await.unwrap(), "DIRECT-persist");
    assert_eq!(group.role().await.unwrap(), "group-owner");

    let p2p = env.client.p2p("wlan0").await.unwrap();
    let session_path = p2p
        .start_persistent_group(&group.inner().path().as_ref(), 0)
        .await
        .unwrap();
    let session = env.client.session(session_path).await.unwrap();
    assert_eq!(
        session.device().await.unwrap().as_str(),
        "/com/hihusky/Kestrel/Device/wlan0"
    );
    session.close().await.unwrap();
    eventually("session closed", || async {
        env.client.sessions().await.unwrap().is_empty()
    })
    .await;

    group.delete().await.unwrap();
    eventually("persistent group removed", || async {
        env.client.p2p_groups().await.unwrap().is_empty()
    })
    .await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_wait_fault_reports_bus_name_loss() {
    let mut env = Env::start(Arc::new(AllowAll)).await;
    let mut server = env.server.take().unwrap();
    let conn = server.connection().clone();
    conn.release_name(kestrel_api::BUS_NAME).await.unwrap();
    let reason = tokio::time::timeout(Duration::from_secs(3), server.wait_fault())
        .await
        .expect("server must report bus name loss promptly");
    assert!(
        reason.contains("lost D-Bus name"),
        "unexpected fault reason: {reason}"
    );
    server.stop().await;
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_select_device_tracks_activity_and_capabilities() {
    use kestrel_ports::wlan::Capabilities;

    let env = Env::start(Arc::new(AllowAll)).await;
    let manager = env.client.manager().await.unwrap();
    assert_eq!(manager.default_device().await.unwrap(), "");

    let (resolved, _) = env.client.resolve_device(None, None).await.unwrap();
    assert_eq!(resolved, "wlan0");

    env.wlan.add_device_with_capabilities(
        "wlp3s0",
        Capabilities {
            station: true,
            p2p: false,
            access_point: false,
        },
    );
    eventually("second device exported", || async {
        env.client.devices().await.unwrap().len() == 2
    })
    .await;

    let err = env.client.resolve_device(None, None).await.unwrap_err();
    assert!(matches!(err, DeviceResolutionError::Ambiguous { .. }));

    let (p2p_iface, _) = env.client.resolve_device(None, Some("p2p")).await.unwrap();
    assert_eq!(p2p_iface, "wlan0");

    env.wlan
        .set_password(&Ssid::new("home").unwrap(), "passphrase");
    let profile_path = manager
        .add_profile(
            settings(&[
                ("ssid", Variant::from("home")),
                ("security", Variant::from("wpa-personal")),
                ("autoconnect", Variant::from(false)),
            ]),
            secrets("passphrase"),
        )
        .await
        .unwrap();
    env.client
        .device("wlp3s0")
        .await
        .unwrap()
        .connect(&profile_path.as_ref())
        .await
        .unwrap();
    eventually("wlp3s0 connected", || async {
        env.client
            .device("wlp3s0")
            .await
            .unwrap()
            .state()
            .await
            .is_ok_and(|s| s == "connected")
    })
    .await;
    let (selected_any, _) = env.client.select_device(None).await.unwrap().unwrap();
    assert_eq!(selected_any, "wlp3s0");
    let (selected_p2p, _) = env
        .client
        .select_device(Some("p2p"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selected_p2p, "wlan0");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configured_default_device_disambiguates_client_resolution() {
    let config = ControllerConfig {
        default_device: Some(InterfaceName::new("wlp3s0").unwrap()),
        ..ControllerConfig::default()
    };
    let env = Env::start_with_config(Arc::new(AllowAll), config).await;
    let manager = env.client.manager().await.unwrap();
    assert_eq!(manager.default_device().await.unwrap(), "wlp3s0");

    // While `wlp3s0` is absent, single-device selection still falls back to `wlan0`.
    let (selected, _) = env.client.select_device(None).await.unwrap().unwrap();
    assert_eq!(selected, "wlan0");

    env.wlan.add_device("wlp3s0");
    eventually("wlp3s0 exported", || async {
        env.client.devices().await.unwrap().len() == 2
    })
    .await;
    let (resolved, _) = env.client.resolve_device(None, None).await.unwrap();
    assert_eq!(resolved, "wlp3s0");
    let (selected, _) = env.client.select_device(None).await.unwrap().unwrap();
    assert_eq!(selected, "wlp3s0");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_device_selection_handles_zero_devices() {
    let env = Env::start(Arc::new(AllowAll)).await;
    env.wlan
        .remove_device(&InterfaceName::new("wlan0").unwrap());
    eventually("zero devices exported", || async {
        env.client.devices().await.unwrap().is_empty()
    })
    .await;
    assert!(env.client.select_device(None).await.unwrap().is_none());
    let err = env.client.resolve_device(None, None).await.unwrap_err();
    assert!(matches!(
        err,
        DeviceResolutionError::NoDevices { capability: None }
    ));

    env.wlan.add_device("wlp3s0");
    eventually("wlp3s0 exported", || async {
        env.client.devices().await.unwrap().len() == 1
    })
    .await;
    let (selected, _) = env.client.select_device(None).await.unwrap().unwrap();
    assert_eq!(selected, "wlp3s0");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn select_and_resolve_respect_hotspot_p2p_and_capability_mismatch() {
    use kestrel_ports::wlan::Capabilities;

    let config = ControllerConfig {
        default_device: Some(InterfaceName::new("wlp3s0").unwrap()),
        ..ControllerConfig::default()
    };
    let env = Env::start_with_config(Arc::new(AllowAll), config).await;
    // `wlan0` has full capabilities; add `wlan1` with full capabilities and `wlp3s0` station-only.
    env.wlan.add_device("wlan1");
    env.wlan.add_device_with_capabilities(
        "wlp3s0",
        Capabilities {
            station: true,
            p2p: false,
            access_point: false,
        },
    );
    eventually("all 3 devices exported", || async {
        env.client.devices().await.unwrap().len() == 3
    })
    .await;

    // Configured `wlp3s0` lacks P2P, so `resolve_device(None, Some("p2p"))` refuses to guess
    // between `wlan0` and `wlan1` instead of misrouting to `wlp3s0`.
    let err = env
        .client
        .resolve_device(None, Some("p2p"))
        .await
        .unwrap_err();
    match err {
        DeviceResolutionError::Ambiguous {
            capability,
            candidates,
        } => {
            assert_eq!(capability.as_deref(), Some("p2p"));
            assert_eq!(candidates, vec!["wlan0", "wlan1"]);
        }
        other => panic!("expected Ambiguous for p2p, got {other:?}"),
    }

    // Starting a P2P session on `wlan1` makes `select_device(Some("p2p"))` prefer `wlan1`.
    let session_path = env
        .client
        .p2p("wlan1")
        .await
        .unwrap()
        .start_group(0, false)
        .await
        .unwrap();
    let (selected_p2p, _) = env
        .client
        .select_device(Some("p2p"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selected_p2p, "wlan1");
    env.client
        .session(session_path)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    eventually("p2p session removed", || async {
        env.client.sessions().await.unwrap().is_empty()
    })
    .await;

    // Starting a hotspot on `wlan1` makes `select_device(Some("access-point"))` prefer `wlan1`.
    let ap = settings(&[
        ("ssid", Variant::from("lab")),
        ("security", Variant::from("open")),
    ]);
    env.client
        .hotspot("wlan1")
        .await
        .unwrap()
        .start(ap, "")
        .await
        .unwrap();
    eventually("hotspot active on wlan1", || async {
        env.client
            .hotspot("wlan1")
            .await
            .unwrap()
            .state()
            .await
            .is_ok_and(|s| s == "active")
    })
    .await;
    let (selected_ap, _) = env
        .client
        .select_device(Some("access-point"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selected_ap, "wlan1");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_repeated_dbus_requests_have_one_backend_effect() {
    use kestrel_testkit::WlanCall;

    let env = Env::start(Arc::new(AllowAll)).await;
    env.wlan.omit_find_stopped(true);
    let device = InterfaceName::new("wlan0").unwrap();
    let p2p = env.client.p2p("wlan0").await.unwrap();
    assert!(!p2p.finding().await.unwrap());
    p2p.stop_find().await.unwrap();
    let (a, b) = tokio::join!(p2p.find(20), p2p.find(20));
    a.unwrap();
    b.unwrap();
    eventually("finding", || async { p2p.finding().await.unwrap() }).await;
    let (a, b) = tokio::join!(p2p.stop_find(), p2p.stop_find());
    a.unwrap();
    b.unwrap();
    eventually("stopped", || async { !p2p.finding().await.unwrap() }).await;
    let calls: Vec<_> = env
        .wlan
        .calls()
        .into_iter()
        .filter(|call| matches!(call, WlanCall::P2pFind(_) | WlanCall::P2pStopFind(_)))
        .collect();
    assert_eq!(
        calls,
        [
            WlanCall::P2pFind(device.clone()),
            WlanCall::P2pStopFind(device)
        ]
    );
    env.stop().await;
}

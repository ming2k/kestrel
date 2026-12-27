// SPDX-License-Identifier: LGPL-2.1-or-later

//! Real file transactions with a private networkd bus. Never touches live links.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kestrel_l3_networkd::{Networkd, NetworkdConfig};
use kestrel_model::{InterfaceName, Ipv6Mode};
use kestrel_ports::l3::{L3Intent, L3Provider};
use zbus::{OwnedObjectPath, fdo};

struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default, Clone)]
struct Manager {
    calls: Arc<AtomicUsize>,
    reconfigures: Arc<AtomicUsize>,
    reject: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.freedesktop.network1.Manager")]
impl Manager {
    fn reload(&self) -> fdo::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.reject.swap(false, Ordering::SeqCst) {
            return Err(fdo::Error::Failed("injected reload failure".into()));
        }
        Ok(())
    }

    fn get_link_by_name(&self, name: &str) -> fdo::Result<(i32, OwnedObjectPath)> {
        if name != "wlan0" {
            return Err(fdo::Error::UnknownObject(format!(
                "no {name} after {} reloads",
                self.calls.load(Ordering::SeqCst)
            )));
        }
        Ok((
            7,
            OwnedObjectPath::try_from("/org/freedesktop/network1/link/_37").unwrap(),
        ))
    }

    fn reconfigure_link(&self, index: i32) {
        assert_eq!(index, 7);
        self.reconfigures.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn repeated_binds_repair_drift_and_failed_cleanup_retries_reload() {
    let mut bus = Bus(Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap());
    let address = BufReader::new(bus.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let manager = Manager::default();
    let _server = zbus::connection::Builder::address(address.as_str())
        .name("org.freedesktop.network1")
        .serve_at("/org/freedesktop/network1", manager.clone())
        .build()
        .await
        .unwrap();
    let client = zbus::connection::Builder::address(address.as_str())
        .build()
        .await
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let provider = Networkd::new(
        client,
        NetworkdConfig {
            unit_dir: tmp.path().into(),
            ..NetworkdConfig::default()
        },
    )
    .await
    .unwrap();
    let link = InterfaceName::new("wlan0").unwrap();
    let intent = L3Intent::DhcpClient {
        ipv6: Ipv6Mode::Auto,
        anonymize: false,
        required_for_online: true,
    };
    let path = tmp.path().join("10-kestrel-wlan0.network");
    let (a, b) = tokio::join!(provider.bind(&link, &intent), provider.bind(&link, &intent));
    a.unwrap();
    b.unwrap();
    assert_eq!(manager.calls.load(Ordering::SeqCst), 1);
    let expected = std::fs::read(&path).unwrap();
    std::fs::write(&path, "drift").unwrap();
    provider.bind(&link, &intent).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    assert_eq!(manager.calls.load(Ordering::SeqCst), 2);
    manager.reject.store(true, Ordering::SeqCst);
    assert!(provider.unbind(&link).await.is_err());
    assert!(!path.exists());
    provider.unbind(&link).await.unwrap();
    provider.unbind(&link).await.unwrap();
    assert_eq!(manager.calls.load(Ordering::SeqCst), 4);
    manager.reject.store(true, Ordering::SeqCst);
    assert!(provider.bind(&link, &intent).await.is_err());
    assert!(!path.exists());
    manager.reject.store(true, Ordering::SeqCst);
    assert!(provider.sweep().await.is_err());
    assert_eq!(provider.sweep().await.unwrap(), std::slice::from_ref(&link));
    assert_eq!(provider.sweep().await.unwrap(), Vec::<InterfaceName>::new());
    assert_eq!(manager.calls.load(Ordering::SeqCst), 7);

    // A directory obstructs one unlink. Keep the reload for the other link
    // even though its file is already gone when sweep runs again.
    let blocked = tmp.path().join("10-kestrel-wlan1.network");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(&path, "owned").unwrap();
    assert!(provider.sweep().await.is_err());
    assert!(!path.exists());
    std::fs::remove_dir(blocked).unwrap();
    assert_eq!(provider.sweep().await.unwrap(), [link]);
    assert_eq!(manager.calls.load(Ordering::SeqCst), 8);
    assert_eq!(manager.reconfigures.load(Ordering::SeqCst), 0);
}

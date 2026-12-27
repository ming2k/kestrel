// SPDX-License-Identifier: LGPL-2.1-or-later

//! Compare CLI startup and request latency on the same private daemon.
//! The measured interval includes process launch through exit, excluding
//! fixture setup, validation, Wi-Fi association and IP configuration.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use kestrel_api::{SecretBundle, settings_from_profile};
use kestrel_model::{ProfileSecurity, Security, Ssid, WifiProfile};
use kestrel_tests::{TestEnv, kestrel_bin, wait_until};
use serde_json::Value;
use tokio::process::Command;

const SAMPLES: usize = 7;

async fn timed_cli(env: &TestEnv, bin: &Path, args: &[&str]) -> (Duration, Value) {
    let bus = env.bus.address();
    assert!(bus.starts_with("unix:"), "expected a private D-Bus address");
    let mut cmd = Command::new(bin);
    cmd.args(["--bus", bus, "--json"])
        .args(args)
        .env("KESTREL_BUS", bus)
        .env("DBUS_SYSTEM_BUS_ADDRESS", bus)
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .env_remove("KESTREL_DEVICE")
        .env_remove("KESTREL_BUS_UID")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let start = Instant::now();
    let output = cmd.output().await.expect("run kestrel");
    let elapsed = start.elapsed();
    assert!(
        output.status.success(),
        "kestrel {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        elapsed,
        serde_json::from_slice(&output.stdout).expect("CLI JSON"),
    )
}

fn median_ms(mut samples: [Duration; SAMPLES]) -> f64 {
    samples.sort_unstable();
    samples[SAMPLES / 2].as_secs_f64() * 1_000.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "manual CLI timing on a private bus"]
async fn saved_network_cli_medians() {
    let bin = std::env::var_os("KESTREL_BIN_DIR")
        .map_or_else(kestrel_bin, |dir| PathBuf::from(dir).join("kestrel"))
        .canonicalize()
        .expect("expected a kestrel binary");
    println!("CLI {} ({SAMPLES} samples after warmup)", bin.display());
    println!("profiles\tconnect_no_wait_ms\tscan_cached_ms");
    for count in [1, 10, 50, 100] {
        let mut env = TestEnv::start_memory().await;
        env.wlan.set_visible(vec![super::visible_network(
            "lab-0",
            Security::Open,
            1,
            -40,
        )]);
        env.wlan.set_auto_associate(false);
        let manager = env.client.manager().await.unwrap();
        for index in 0..count {
            let mut profile = WifiProfile::new(
                Ssid::new(format!("lab-{index}")).unwrap(),
                ProfileSecurity::Open,
            );
            profile.autoconnect = false;
            manager
                .add_profile(settings_from_profile(&profile), SecretBundle::new())
                .await
                .unwrap();
        }
        assert_eq!(env.client.profiles().await.unwrap().len(), count);
        let device = env.client.device("wlan0").await.unwrap();
        device.scan().await.unwrap();
        wait_until("warm scan cache", Duration::from_secs(5), || async {
            device.get_scan_results().await.is_ok_and(|rows| {
                rows.len() == 1 && rows[0].0 == "lab-0" && rows[0].5.as_str() != "/"
            })
        })
        .await;

        let mut connects = [Duration::ZERO; SAMPLES];
        let mut scans = [Duration::ZERO; SAMPLES];
        for sample in 0..=SAMPLES {
            let (scan, rows) = timed_cli(&env, &bin, &["scan", "--cached"]).await;
            assert_eq!(rows[0]["ssid"], "lab-0");
            assert_eq!(rows[0]["known"], true);
            let (connect, reply) = timed_cli(&env, &bin, &["connect", "lab-0", "--no-wait"]).await;
            assert_eq!(reply["state"], "requested");
            assert_eq!(reply["profile"], rows[0]["profile"]);
            device.disconnect().await.unwrap();
            if sample > 0 {
                connects[sample - 1] = connect;
                scans[sample - 1] = scan;
            }
        }
        println!(
            "{count}\t{:.3}\t{:.3}",
            median_ms(connects),
            median_ms(scans)
        );
        env.shutdown().await;
    }
}

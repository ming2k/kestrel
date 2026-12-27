// SPDX-License-Identifier: LGPL-2.1-or-later

//! Scan requests, live results and security selection for new networks.

use std::collections::{BTreeSet, HashSet};
use std::io::IsTerminal;
use std::time::Duration;

use futures_util::StreamExt;
use kestrel_api::client::{Client, DeviceProxy, ScanResult};
use kestrel_model::{ProfileSecurity, SCAN_CACHE_TTL};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{interactive, since_epoch, station_error};
use crate::cli::ScanArgs;
use crate::common::{CliError, CliResult, format_age, print, print_table, resolve_device};

const SCAN_WAIT: Duration = Duration::from_secs(20);

fn scan_is_fresh(at: u64) -> bool {
    at != 0
        && since_epoch()
            .checked_sub(Duration::from_secs(at))
            .is_some_and(|age| age < SCAN_CACHE_TTL)
}

pub(crate) async fn scan(client: &Client, args: &ScanArgs, json: bool) -> CliResult<()> {
    let (iface, proxy) =
        resolve_device(client, args.device.device.as_deref(), Some("station")).await?;
    if args.watch {
        return match watch_scan(&proxy, args.all).await {
            Err(CliError::Interrupted) => Ok(()),
            result => result,
        };
    }
    let results = if args.cached {
        if !json {
            let at = proxy.last_scan_time().await?;
            print_cache_age(at);
            if at == 0 {
                return Ok(());
            }
        }
        proxy.get_scan_results().await?
    } else {
        if interactive(json) {
            eprintln!("{iface}: scanning for nearby networks...");
        }
        scan_and_get(&proxy, SCAN_WAIT).await?.1
    };
    print_scan(json, &results, args.all);
    Ok(())
}

fn print_cache_age(at: u64) {
    if at == 0 {
        eprintln!("No cached scan. Run `kestrel scan` to refresh.");
    } else {
        let warning = if scan_is_fresh(at) { "" } else { " (stale)" };
        eprintln!("Cached scan from {}{warning}", format_age(at));
    }
}

async fn watch_scan(device: &DeviceProxy<'_>, all: bool) -> CliResult<()> {
    // A profile edit can change the saved-network markers without a new scan.
    let mut result_changes = device.receive_scan_results_changed().await?;
    let mut completions = device.receive_scan_generation_changed().await;
    let cached = device.get_scan_results().await?;
    if !cached.is_empty() {
        print_cache_age(device.last_scan_time().await?);
        print_scan(false, &cached, all);
    }
    eprintln!("Refreshing networks... Press Ctrl-C to stop watching.");
    let (mut generation, mut rows) = scan_and_get(device, SCAN_WAIT).await?;
    redraw_scan(&rows, all);
    // Signal and profile updates can change rows without refreshing the scan.
    let mut refresh_at = Instant::now() + SCAN_CACHE_TTL;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            () = tokio::time::sleep_until(refresh_at) => {
                (generation, rows) = scan_and_get(device, SCAN_WAIT).await?;
                refresh_at = Instant::now() + SCAN_CACHE_TTL;
                redraw_scan(&rows, all);
                continue;
            }
            event = completions.next() => {
                let change = event.ok_or_else(|| CliError::runtime("scan stream closed"))?;
                let next = change.get().await?;
                if next == generation {
                    continue;
                }
                generation = next;
                check_scan_failure(device).await?;
                refresh_at = Instant::now() + SCAN_CACHE_TTL;
            }
            event = result_changes.next() => {
                if event.is_none() {
                    return Err(CliError::runtime("scan stream closed"));
                }
            }
        }
        let latest = device.get_scan_results().await?;
        if rows != latest {
            rows = latest;
            redraw_scan(&rows, all);
        }
    }
}

fn redraw_scan(results: &[ScanResult], all: bool) {
    if std::io::stdout().is_terminal() {
        print!("\x1b[2J\x1b[H");
        println!("Nearby networks   •   Ctrl-C to stop watching");
    }
    print_scan(false, results, all);
}

async fn check_scan_failure(device: &DeviceProxy<'_>) -> CliResult<()> {
    let code = device.scan_failure().await?;
    if code.is_empty() {
        return Ok(());
    }
    let detail = device.scan_failure_detail().await?;
    let reason = if detail.is_empty() { &code } else { &detail };
    let message =
        format!("scan failed ({reason}). Try `kestrel scan --cached` for the last results");
    Err(if code == "timeout" {
        CliError::timeout(message)
    } else {
        CliError::runtime(message)
    })
}

async fn scan_and_get(
    device: &DeviceProxy<'_>,
    timeout: Duration,
) -> CliResult<(u64, Vec<ScanResult>)> {
    let scan = async {
        let mut completions = device.receive_scan_generation_changed().await;
        // RequestScan returns the generation that this call started or joined.
        // Even an empty or unchanged scan completes, while profile edits do not.
        let target = device.request_scan().await.map_err(station_error)?;
        loop {
            let generation = device.scan_generation().await?;
            if generation >= target {
                check_scan_failure(device).await?;
                return Ok((generation, device.get_scan_results().await?));
            }
            if completions.next().await.is_none() {
                return Err(CliError::runtime("scan stream closed"));
            }
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => Err(CliError::Interrupted),
        result = tokio::time::timeout(timeout, scan) => result.map_err(|_| {
            CliError::timeout("scan timed out. Check `kestrel status` or try `kestrel scan --cached`")
        })?,
    }
}

fn security_group(security: &str) -> &str {
    match ProfileSecurity::from_scan_security(security) {
        Some(mode) => mode.as_str(),
        None => security,
    }
}

fn security_for_ssid(results: &[ScanResult], ssid: &str) -> CliResult<Option<ProfileSecurity>> {
    let mut modes = BTreeSet::new();
    let mut unsupported = BTreeSet::new();
    for (found, _, _, _, security, _) in results {
        if found == ssid {
            if let Some(mode) = ProfileSecurity::from_scan_security(security) {
                modes.insert(mode);
            } else {
                unsupported.insert(security.as_str());
            }
        }
    }
    if modes.is_empty() && !unsupported.is_empty() {
        return Err(CliError::runtime(format!(
            "{ssid:?} is visible but its security mode is unsupported ({})",
            unsupported.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    if modes.len() > 1 || !unsupported.is_empty() {
        let choices = modes
            .into_iter()
            .map(|mode| mode.to_string())
            .chain(unsupported.into_iter().map(str::to_owned))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(CliError::runtime(format!(
            "{ssid:?} advertises different security modes ({choices}). Check `kestrel scan --all` and choose --security explicitly. For enterprise use `kestrel network add`"
        )));
    }
    Ok(modes.into_iter().next())
}

pub(super) async fn infer_security(
    device: &DeviceProxy<'_>,
    ssid: &str,
    timeout: Duration,
    json: bool,
) -> CliResult<ProfileSecurity> {
    if scan_is_fresh(device.last_scan_time().await?)
        && device.scan_failure().await?.is_empty()
        && let Some(security) = security_for_ssid(&device.get_scan_results().await?, ssid)?
    {
        return Ok(security);
    }
    if interactive(json) {
        eprintln!("Scanning for {ssid:?}...");
    }
    let (_, results) = scan_and_get(device, timeout.min(SCAN_WAIT)).await?;
    security_for_ssid(&results, ssid)?.ok_or_else(|| {
        CliError::runtime(format!(
            "{ssid:?} was not found. Check `kestrel scan --watch` or use --hidden --security <mode> for a hidden network"
        ))
    })
}

fn scan_rows(results: &[ScanResult], all: bool) -> Vec<&ScanResult> {
    let mut rows: Vec<_> = results.iter().collect();
    rows.sort_by(|a, b| {
        b.3.cmp(&a.3)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    if !all {
        let mut seen = HashSet::new();
        rows.retain(|row| seen.insert((row.0.as_str(), security_group(&row.4))));
    }
    rows
}

fn print_scan(json: bool, results: &[ScanResult], all: bool) {
    let rows = scan_rows(results, all);
    if json {
        let value: Vec<Value> = rows
            .iter()
            .map(|(ssid, bssid, frequency, signal, security, profile)| {
                json!({
                    "ssid": ssid,
                    "bssid": bssid,
                    "frequency": frequency,
                    "signal": signal,
                    "security": security,
                    "known": profile.as_str() != "/",
                    "profile": profile.as_str(),
                })
            })
            .collect();
        print(true, &Value::Array(value), || {});
        return;
    }
    let table: Vec<_> = rows
        .iter()
        .map(|(ssid, bssid, frequency, signal, security, profile)| {
            vec![
                if profile.as_str() == "/" {
                    String::new()
                } else {
                    "*".to_owned()
                },
                ssid.clone(),
                security.clone(),
                format!("{signal} dBm"),
                format!("{frequency} MHz"),
                bssid.clone(),
            ]
        })
        .collect();
    print_table(
        &["SAVED", "SSID", "SECURITY", "SIGNAL", "FREQUENCY", "BSSID"],
        &table,
        Some("No networks found."),
    );
}

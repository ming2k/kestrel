// SPDX-License-Identifier: LGPL-2.1-or-later

//! Station operations: `scan`, `connect`, and `disconnect`.

mod scan;

use std::collections::HashMap;
use std::io::IsTerminal;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use kestrel_api::client::{Client, DeviceProxy};
use kestrel_api::{Action, ProfileSettings};
use kestrel_model::ProfileSecurity;
use serde_json::json;
use tokio::time::Instant;
use zbus::{OwnedObjectPath, Variant};
use zeroize::Zeroizing;

use crate::cli::{ConnectArgs, PersonalSecurityMode};
use crate::common::{
    CliError, CliResult, MatchedProfile, format_ambiguous_profiles, matching_profiles, print,
    print_device_summary, profile_security, prompt_secret, put_setting, resolve_device,
    secret_bundle, setting_string, stdin_secret,
};
use crate::polkit;
pub(crate) use scan::scan;

impl PersonalSecurityMode {
    pub(crate) const fn to_profile_security(self) -> ProfileSecurity {
        match self {
            Self::Open => ProfileSecurity::Open,
            Self::Owe => ProfileSecurity::Owe,
            Self::WpaPersonal => ProfileSecurity::WpaPersonal,
            Self::Wpa3Personal => ProfileSecurity::Wpa3Personal,
        }
    }
}

fn interactive(json: bool) -> bool {
    !json && std::io::stderr().is_terminal()
}

fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn station_error(error: zbus::Error) -> CliError {
    if let zbus::Error::MethodError(name, _, _) = &error {
        match name.as_str() {
            "com.hihusky.Kestrel.Error.WirelessDisabled" => {
                return CliError::runtime(
                    "WirelessDisabled: check `kestrel status` for a hardware block or run `kestrel on`",
                );
            }
            "com.hihusky.Kestrel.Error.Busy" => {
                return CliError::runtime(format!(
                    "{}. Check `kestrel hotspot` or select another device with -d",
                    CliError::from(error)
                ));
            }
            _ => {}
        }
    }
    error.into()
}

pub(crate) async fn disconnect(
    client: &Client,
    device: Option<&str>,
    no_wait: bool,
    timeout: u64,
    json: bool,
) -> CliResult<()> {
    let (iface, proxy) = resolve_device(client, device, Some("station")).await?;
    let mut state_changes = proxy.receive_state_changed().await;
    proxy.disconnect().await.map_err(station_error)?;
    if no_wait {
        print(
            json,
            &json!({"device": iface, "state": "requested"}),
            || {
                println!("{iface}: disconnect requested");
            },
        );
        return Ok(());
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    loop {
        let state = proxy.state().await?;
        if matches!(state.as_str(), "idle" | "disabled") {
            break;
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Err(CliError::Interrupted),
            () = tokio::time::sleep_until(deadline) => {
                return Err(CliError::timeout("timed out waiting for disconnect"));
            }
            event = state_changes.next() => {
                if event.is_none() {
                    return Err(CliError::runtime("device disappeared while disconnecting"));
                }
            }
        }
    }
    print(
        json,
        &json!({"device": iface, "state": "disconnected"}),
        || {
            println!("{iface}: disconnected; autoconnect is held until `kestrel connect`");
        },
    );
    Ok(())
}

pub(crate) async fn connect(
    client: &Client,
    bus: &str,
    polkit_guard: &mut polkit::PolkitGuard,
    args: ConnectArgs,
    json: bool,
) -> CliResult<()> {
    let Some(target) = args.target.clone() else {
        if args.security.is_some()
            || args.name.is_some()
            || args.priority.is_some()
            || args.hidden
            || args.ask_secret
            || args.secret_stdin
        {
            return Err(CliError::runtime(
                "network options require a <TARGET> saved network or SSID",
            ));
        }
        return resume_autoconnect(
            client,
            args.device.device.as_deref(),
            args.no_wait,
            Duration::from_secs(args.timeout),
            json,
        )
        .await;
    };

    let (iface, device) =
        resolve_device(client, args.device.device.as_deref(), Some("station")).await?;
    let mut matches = matching_profiles(client, &target).await?;
    if matches.len() > 1
        && let Some(mode) = args.security
    {
        let desired = mode.to_profile_security().as_str();
        if matches.iter().any(|item| item.security == desired) {
            matches.retain(|item| item.security == desired);
        }
    }

    match matches.len() {
        1 => {
            let entry = matches.remove(0);
            connect_existing(
                client,
                bus,
                polkit_guard,
                &iface,
                &device,
                entry,
                &args,
                json,
            )
            .await
        }
        0 => {
            connect_new(
                client,
                bus,
                polkit_guard,
                &iface,
                &device,
                &target,
                &args,
                json,
            )
            .await
        }
        _ => Err(CliError::runtime(format_ambiguous_profiles(
            &target, &matches,
        ))),
    }
}

async fn resume_autoconnect(
    client: &Client,
    device: Option<&str>,
    no_wait: bool,
    timeout: Duration,
    json: bool,
) -> CliResult<()> {
    let (iface, proxy) = resolve_device(client, device, Some("station")).await?;
    proxy.set_autoconnect(true).await?;
    if !no_wait {
        wait_autoconnect(&proxy, true, timeout).await?;
    }
    print(json, &json!({"device": iface, "autoconnect": true}), || {
        println!("{iface}: autoconnect resumed");
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn connect_existing(
    client: &Client,
    bus: &str,
    polkit_guard: &mut polkit::PolkitGuard,
    iface: &str,
    device: &DeviceProxy<'_>,
    entry: MatchedProfile,
    args: &ConnectArgs,
    json: bool,
) -> CliResult<()> {
    let MatchedProfile {
        path,
        settings: existing_settings,
        has_secret: existing_has_secret,
        ..
    } = entry;
    let existing_security = profile_security(&existing_settings)?;
    let ssid = entry.ssid;
    let is_eap_tls = setting_string(&existing_settings, "enterprise.eap") == "tls";

    let target_security = match args.security {
        Some(mode) => {
            if existing_security.is_enterprise() {
                return Err(CliError::runtime(
                    "use `kestrel network edit` to change an 802.1X enterprise network's security mode",
                ));
            }
            mode.to_profile_security()
        }
        None => existing_security,
    };

    let security_changed = target_security != existing_security;
    // Recheck a rejection with the coordinator. The exported properties
    // can still reflect the previous password immediately after an edit.
    let needs_replacement = target_security.needs_secret()
        && device.profiles_needing_secrets().await?.contains(&path)
        && device.get_connection_status(&path.as_ref()).await?.4;
    let missing_secret = target_security.needs_secret()
        && (!existing_has_secret || security_changed || needs_replacement);
    let wants_secret = args.secret_stdin || args.ask_secret || missing_secret;
    let settings = connection_settings(args, security_changed.then_some(target_security));
    if wants_secret || !settings.is_empty() {
        polkit_guard
            .ensure_authorized(client.connection(), bus, &[Action::ModifyProfiles])
            .await?;
    }

    if is_eap_tls && wants_secret {
        return Err(CliError::runtime(
            "check the EAP-TLS certificate and key with `kestrel network edit <network> --private-key-file <path>`",
        ));
    }
    if needs_replacement && interactive(json) && !args.secret_stdin {
        eprintln!("The saved credentials for {ssid:?} need updating.");
    }
    let secret = network_secret(args, missing_secret)?;
    if !settings.is_empty() || secret.is_some() {
        let action = if secret.is_some() { "set" } else { "keep" };
        client
            .profile(path.clone())
            .await?
            .update(
                settings,
                action,
                secret_bundle(secret.as_deref().map(String::as_str)),
            )
            .await?;
    }

    connect_and_wait(
        client,
        device,
        ConnectionTarget {
            path: &path,
            iface,
            ssid: &ssid,
            is_eap_tls,
        },
        args.no_wait,
        Duration::from_secs(args.timeout),
        json,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn connect_new(
    client: &Client,
    bus: &str,
    polkit_guard: &mut polkit::PolkitGuard,
    iface: &str,
    device: &DeviceProxy<'_>,
    target: &str,
    args: &ConnectArgs,
    json: bool,
) -> CliResult<()> {
    let started = Instant::now();
    let budget = Duration::from_secs(args.timeout);
    let security = match args.security {
        Some(mode) => mode.to_profile_security(),
        None if args.hidden => {
            return Err(CliError::runtime(
                "a hidden network needs --security open|owe|wpa-personal|wpa3-personal",
            ));
        }
        None => scan::infer_security(device, target, budget, json).await?,
    };
    let remaining = budget.saturating_sub(started.elapsed());
    if security.is_enterprise() {
        return Err(CliError::runtime(
            "enterprise networks require `kestrel network add <SSID> --security wpa-enterprise --eap <method> --identity <name>`",
        ));
    }

    polkit_guard
        .ensure_authorized(client.connection(), bus, &[Action::ModifyProfiles])
        .await?;

    let secret = network_secret(args, security.needs_secret())?;
    let mut settings = connection_settings(args, Some(security));
    put_setting(&mut settings, "ssid", Variant::from(target));
    let path = client
        .manager()
        .await?
        .add_profile(
            settings,
            secret_bundle(secret.as_deref().map(String::as_str)),
        )
        .await?;

    connect_and_wait(
        client,
        device,
        ConnectionTarget {
            path: &path,
            iface,
            ssid: target,
            is_eap_tls: false,
        },
        args.no_wait,
        remaining,
        json,
    )
    .await
}

struct ConnectionTarget<'a> {
    path: &'a OwnedObjectPath,
    iface: &'a str,
    ssid: &'a str,
    is_eap_tls: bool,
}

impl ConnectionTarget<'_> {
    fn id(&self) -> String {
        kestrel_api::profile_from_path(self.path.as_str())
            .map(|id| id.to_string())
            .unwrap_or_default()
    }

    fn failure(&self, code: &str, detail: &str) -> CliError {
        let reason = if detail.is_empty() || detail == code {
            code.to_owned()
        } else {
            format!("{code} ({detail})")
        };
        let id = self.id();
        let iface = self.iface;
        let hint = match code {
            "auth-failed" | "secrets-required" if self.is_eap_tls => {
                format!("Check the certificate and private key in `kestrel network show {id}`")
            }
            "auth-failed" | "secrets-required" => format!(
                "Retry with `kestrel connect {id} -d {iface} --ask-secret` or use --secret-stdin"
            ),
            "not-found" | "link-lost" => {
                format!("Check signal with `kestrel scan -d {iface} --watch`")
            }
            "l3-failed" => format!("Check IP settings in `kestrel network show {id}`"),
            _ => format!("Check `kestrel status {iface}`"),
        };
        CliError::runtime(format!(
            "{iface}: connection to {:?} failed: {reason}. {hint}",
            self.ssid
        ))
    }
}

async fn connect_and_wait(
    client: &Client,
    device: &DeviceProxy<'_>,
    target: ConnectionTarget<'_>,
    no_wait: bool,
    timeout: Duration,
    json: bool,
) -> CliResult<()> {
    let ConnectionTarget {
        path, iface, ssid, ..
    } = target;
    if no_wait {
        device
            .connect(&path.as_ref())
            .await
            .map_err(station_error)?;
        let payload = json!({
            "device": iface,
            "ssid": ssid,
            "profile": path.as_str(),
            "profile_id": target.id(),
            "state": "requested",
        });
        print(json, &payload, || {
            println!("{iface}: connecting to {ssid:?}");
        });
        return Ok(());
    }
    let progress = interactive(json);
    if progress {
        eprintln!("{iface}: connecting to {ssid:?}...");
    }
    let mut description = "starting the connection";
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            if progress {
                eprintln!("Stopped waiting. The request may continue. Check `kestrel status {iface}`.");
            }
            return Err(CliError::Interrupted);
        }
        result = tokio::time::timeout(timeout, wait_connected(device, &target, progress, &mut description)) => {
            result.map_err(|_| CliError::timeout(format!(
                "{iface}: timed out while {description} for {ssid:?}. The request may continue. Check `kestrel status {iface}`"
            )))??;
        }
    }
    // For managed profiles the controller enters connected only after IP setup.
    let fresh = DeviceProxy::builder(client.connection())
        .path(device.inner().path().to_owned())
        .cache_properties(zbus::proxy::CacheProperties::Yes)
        .build()
        .await?;
    if fresh.state().await? != "connected" || fresh.active_profile().await? != *path {
        return Err(CliError::runtime(format!(
            "connection to {ssid:?} changed before confirmation. Check `kestrel status {iface}`"
        )));
    }
    print_device_summary(client, &fresh, json).await
}

fn network_secret(args: &ConnectArgs, required: bool) -> CliResult<Option<Zeroizing<String>>> {
    if args.secret_stdin {
        return stdin_secret().map(Some);
    }
    if args.ask_secret {
        return prompt_secret().map(Some);
    }
    if !required {
        return Ok(None);
    }
    if std::io::stdin().is_terminal() {
        prompt_secret().map(Some)
    } else {
        Err(CliError::runtime(
            "this network needs a passphrase. Use --ask-secret or --secret-stdin in a script",
        ))
    }
}

fn connection_settings(args: &ConnectArgs, security: Option<ProfileSecurity>) -> ProfileSettings {
    let mut settings = HashMap::new();
    if let Some(security) = security {
        put_setting(&mut settings, "security", Variant::from(security.as_str()));
    }
    if let Some(name) = &args.name {
        put_setting(&mut settings, "name", Variant::from(name.as_str()));
    }
    if let Some(priority) = args.priority {
        put_setting(&mut settings, "priority", Variant::from(priority));
    }
    if args.hidden {
        put_setting(&mut settings, "hidden", Variant::from(true));
    }
    settings
}

async fn wait_connected(
    device: &DeviceProxy<'_>,
    target: &ConnectionTarget<'_>,
    progress: bool,
    description: &mut &'static str,
) -> CliResult<()> {
    let mut states = device.receive_state_changed().await;
    let mut profiles = device.receive_active_profile_changed().await;
    let mut failures = device.receive_last_failure_changed().await;
    device
        .connect(&target.path.as_ref())
        .await
        .map_err(station_error)?;
    let mut last_phase = String::new();
    loop {
        // Each property has its own signal. A switch from A to B can otherwise
        // look like B is connected while the cached State still refers to A.
        let (state, active, code, detail, _) =
            device.get_connection_status(&target.path.as_ref()).await?;
        if state == "disabled" {
            return Err(CliError::runtime(
                "wireless is disabled. Check `kestrel status` or run `kestrel on`",
            ));
        }
        if active == *target.path {
            // The live read can lead publication of the address snapshot.
            // Wait for both properties before fetching the final summary.
            if state == "connected"
                && device.state().await? == "connected"
                && device.active_profile().await? == *target.path
            {
                return Ok(());
            }
            if last_phase != state {
                *description = match state.as_str() {
                    "associating" => "joining the access point",
                    "configuring-l3" => "configuring IP addresses",
                    "reconnecting" => "restoring the link",
                    "waiting" => "waiting to retry",
                    _ => "connecting",
                };
                if progress {
                    print_phase(device, &state, description).await?;
                }
                last_phase = state;
            }
        } else {
            if !code.is_empty() {
                return Err(target.failure(&code, &detail));
            }
            return Err(CliError::runtime(format!(
                "connection to {:?} was cancelled or superseded. Check `kestrel status {}`",
                target.ssid, target.iface
            )));
        }
        tokio::select! {
            event = states.next() => {
                if event.is_none() {
                    return Err(CliError::runtime("device disappeared while waiting"));
                }
            }
            event = profiles.next() => {
                if event.is_none() {
                    return Err(CliError::runtime("device disappeared while waiting"));
                }
            }
            event = failures.next() => {
                if event.is_none() {
                    return Err(CliError::runtime("device disappeared while waiting"));
                }
            }
        }
    }
}

async fn print_phase(device: &DeviceProxy<'_>, state: &str, description: &str) -> CliResult<()> {
    match state {
        "associating" => eprintln!(
            "{description} (attempt {})...",
            device.attempt().await?.max(1)
        ),
        "waiting" => {
            let at = u128::from(device.retry_at_ms().await?);
            let seconds = at.saturating_sub(since_epoch().as_millis()).div_ceil(1000);
            let attempt = device.attempt().await?.saturating_add(1);
            let reason = device.last_failure_detail().await?;
            eprintln!(
                "{}. Retrying in {seconds}s (attempt {attempt})...",
                crate::common::terminal_text(&reason)
            );
        }
        _ => eprintln!("{description}..."),
    }
    Ok(())
}

async fn wait_autoconnect(
    device: &DeviceProxy<'_>,
    enabled: bool,
    timeout: Duration,
) -> CliResult<()> {
    let mut changes = device.receive_autoconnect_enabled_changed().await;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if device.autoconnect_enabled().await? == enabled {
            return Ok(());
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Err(CliError::Interrupted),
            () = tokio::time::sleep_until(deadline) => {
                return Err(CliError::timeout("timed out waiting for autoconnect state"));
            }
            event = changes.next() => {
                if event.is_none() {
                    return Err(CliError::runtime("device disappeared while waiting"));
                }
            }
        }
    }
}

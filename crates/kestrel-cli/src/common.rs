// SPDX-License-Identifier: LGPL-2.1-or-later

//! Shared CLI errors, device resolution, formatting, prompting, bounded I/O,
//! and object-lookup helpers.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use kestrel_api::client::{Client, DeviceProxy, DeviceResolutionError};
use kestrel_api::{ProfileSettings, SecretBundle};
use kestrel_model::{CertificatePem, ProfileSecurity};
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;
use zbus::{OwnedObjectPath, OwnedVariant, Variant};
use zeroize::Zeroizing;

pub(crate) type CliResult<T> = Result<T, CliError>;

/// Structured CLI error with semantic exit codes (ADR-0010).
#[derive(Debug)]
pub(crate) enum CliError {
    /// Runtime, D-Bus, validation, or authorization error (exit 1).
    Runtime(String),
    /// Operation timed out waiting for a terminal state (exit 124).
    Timeout(String),
    /// Interrupted by `Ctrl-C` while waiting for an operation (exit 130).
    Interrupted,
}

impl CliError {
    pub(crate) fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }

    pub(crate) fn timeout(message: impl Into<String>) -> Self {
        Self::Timeout(message.into())
    }

    pub(crate) fn exit_code(&self) -> ExitCode {
        match self {
            Self::Runtime(_) => ExitCode::from(1),
            Self::Timeout(_) => ExitCode::from(124),
            Self::Interrupted => ExitCode::from(130),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(message) | Self::Timeout(message) => f.write_str(&terminal_text(message)),
            Self::Interrupted => f.write_str("interrupted"),
        }
    }
}

impl From<zbus::Error> for CliError {
    fn from(error: zbus::Error) -> Self {
        match error {
            zbus::Error::MethodError(name, Some(message), _) if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod"
                && ["ListDevices", "RequestScan", "GetConnectionStatus"].iter().any(|method| message.contains(method)) => Self::Runtime(
                "the running Kestrel service lacks this method. Upgrade the daemon and CLI together and restart kestrel.service".into()
            ),
            zbus::Error::MethodError(name, Some(message), _) => {
                let short = name
                    .as_str()
                    .rsplit('.')
                    .next()
                    .unwrap_or(name.as_str())
                    .to_owned();
                Self::Runtime(format!("{short}: {message}"))
            }
            other => Self::Runtime(other.to_string()),
        }
    }
}

impl From<DeviceResolutionError> for CliError {
    fn from(error: DeviceResolutionError) -> Self {
        match error {
            DeviceResolutionError::Dbus(dbus) => Self::from(dbus),
            other => Self::Runtime(other.to_string()),
        }
    }
}

/// Resolves a wireless device from an explicit interface name, the unique
/// device advertising `required_capability`, or the administrator-configured
/// `[wireless].default_device` when multiple capable devices exist.
pub(crate) async fn resolve_device(
    client: &Client,
    explicit: Option<&str>,
    required_capability: Option<&str>,
) -> CliResult<(String, DeviceProxy<'static>)> {
    client
        .resolve_device(explicit, required_capability)
        .await
        .map_err(CliError::from)
}

pub(crate) fn print(json: bool, value: &Value, human: impl FnOnce()) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_default()
        );
    } else {
        human();
    }
}

pub(crate) fn dash_if_empty(value: &str) -> &str {
    if value.is_empty() { "-" } else { value }
}

pub(crate) fn json_str_or_dash<'a>(value: &'a Value, key: &str) -> &'a str {
    dash_if_empty(value[key].as_str().unwrap_or(""))
}

pub(crate) fn json_string_list(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// Escape control characters only for human-facing output. Keep names, matching
/// and structured data unchanged, including ordinary non-ASCII characters.
pub(crate) fn terminal_text(value: &str) -> Cow<'_, str> {
    fn needs_escape(ch: char) -> bool {
        ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }
    if !value.chars().any(needs_escape) {
        return Cow::Borrowed(value);
    }
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if needs_escape(ch) {
            escaped.extend(ch.escape_debug());
        } else {
            escaped.push(ch);
        }
    }
    Cow::Owned(escaped)
}

pub(crate) fn print_table(headers: &[&str], rows: &[Vec<String>], empty_notice: Option<&str>) {
    if rows.is_empty() {
        if let Some(notice) = empty_notice {
            eprintln!("{notice}");
        }
        return;
    }
    let header = headers.iter().map(|s| Cow::Borrowed(*s)).collect();
    let cells: Vec<Vec<Cow<'_, str>>> = std::iter::once(header)
        .chain(
            rows.iter()
                .map(|row| row.iter().map(|s| terminal_text(s)).collect()),
        )
        .collect();
    let mut widths = vec![0; headers.len()];
    for row in &cells {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    for row in &cells {
        println!("{}", render_row(row, &widths));
    }
}

fn render_row(cells: &[Cow<'_, str>], widths: &[usize]) -> String {
    let mut line = String::new();
    for (index, cell) in cells.iter().enumerate() {
        line.push_str(cell);
        if index + 1 < cells.len() {
            let width = widths.get(index).copied().unwrap_or(0);
            line.extend(std::iter::repeat_n(
                ' ',
                2 + width.saturating_sub(cell.width()),
            ));
        }
    }
    line.trim_end().to_owned()
}

pub(crate) fn format_age(at: u64) -> String {
    if at == 0 {
        return "-".to_owned();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let delta = now.saturating_sub(at);
    match delta {
        0..=9 => "just now".to_owned(),
        10..=59 => format!("{delta}s ago"),
        60..=3599 => format!("{}m ago", delta / 60),
        3600..=86_399 => format!("{}h ago", delta / 3600),
        _ => format!("{}d ago", delta / 86_400),
    }
}

pub(crate) fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub(crate) fn setting_string(settings: &ProfileSettings, key: &str) -> String {
    settings
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| String::try_from(value).ok())
        .unwrap_or_default()
}

pub(crate) fn setting_bool(settings: &ProfileSettings, key: &str) -> Option<bool> {
    settings
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| bool::try_from(value).ok())
}

pub(crate) fn setting_i32(settings: &ProfileSettings, key: &str) -> Option<i32> {
    settings
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| i32::try_from(value).ok())
}

pub(crate) fn profile_security(settings: &ProfileSettings) -> CliResult<ProfileSecurity> {
    let security = setting_string(settings, "security");
    ProfileSecurity::parse(&security).map_err(|error| CliError::runtime(error.to_string()))
}

pub(crate) fn profile_autoconnect(settings: &ProfileSettings) -> bool {
    setting_bool(settings, "autoconnect").unwrap_or(true)
}

fn prompt_secret_with(prompt: &str, label: &str) -> CliResult<Zeroizing<String>> {
    let secret = Zeroizing::new(
        rpassword::prompt_password(prompt)
            .map_err(|error| CliError::runtime(format!("cannot read {label}: {error}")))?,
    );
    if secret.is_empty() {
        return Err(CliError::runtime(format!("empty {label}")));
    }
    Ok(secret)
}

pub(crate) fn prompt_secret() -> CliResult<Zeroizing<String>> {
    prompt_secret_with("Passphrase: ", "passphrase")
}

pub(crate) fn prompt_optional(prompt: &str) -> CliResult<Option<Zeroizing<String>>> {
    let value = Zeroizing::new(
        rpassword::prompt_password(prompt)
            .map_err(|error| CliError::runtime(format!("cannot read input: {error}")))?,
    );
    Ok((!value.is_empty()).then_some(value))
}

pub(crate) fn stdin_secret_labeled(label: &str) -> CliResult<Zeroizing<String>> {
    let mut line = Zeroizing::new(String::new());
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| CliError::runtime(format!("cannot read {label}: {error}")))?;
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(CliError::runtime(format!(
            "empty {label} on standard input"
        )));
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

pub(crate) fn stdin_secret() -> CliResult<Zeroizing<String>> {
    stdin_secret_labeled("passphrase")
}

fn read_bounded_reader(reader: impl Read, max_bytes: usize, source: &str) -> CliResult<String> {
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|error| CliError::runtime(format!("cannot read {source}: {error}")))?;
    if buf.len() > max_bytes {
        return Err(CliError::runtime(format!(
            "{source} exceeds {max_bytes} bytes"
        )));
    }
    String::from_utf8(buf)
        .map_err(|error| CliError::runtime(format!("{source} is not valid UTF-8: {error}")))
}

pub(crate) fn read_bounded_file(path: &str, max_bytes: usize) -> CliResult<String> {
    let file = File::open(path)
        .map_err(|error| CliError::runtime(format!("cannot read {path}: {error}")))?;
    read_bounded_reader(file, max_bytes, path)
}

/// Builds the D-Bus secret bundle from an optional passphrase.
pub(crate) fn secret_bundle(passphrase: Option<&str>) -> SecretBundle {
    match passphrase {
        Some(value) if !value.is_empty() => {
            SecretBundle::from([("passphrase".to_owned(), value.to_owned())])
        }
        _ => SecretBundle::new(),
    }
}

/// Prompts for confirmation on stderr so stdout remains clean for pipelines.
fn confirm(prompt: &str) -> bool {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim(), "y" | "Y" | "yes" | "YES")
}

pub(crate) fn confirm_delete(prompt: &str, yes: bool) -> CliResult<bool> {
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(CliError::runtime("refusing to delete without --yes"));
    }
    Ok(confirm(prompt))
}

pub(crate) fn signal_text(signal: i16) -> String {
    if signal == 0 {
        "-".to_owned()
    } else {
        format!("{signal} dBm")
    }
}

pub(crate) fn link_has_l3(state: &str) -> bool {
    matches!(state, "configuring-l3" | "connected" | "reconnecting")
}

pub(crate) fn addresses_text(addresses: &[String]) -> String {
    if addresses.is_empty() {
        "-".to_owned()
    } else {
        addresses.join(", ")
    }
}

/// Formats a profile object path as a human-friendly label (`<name> (<short-id>)`)
/// without leaking D-Bus paths.
pub(crate) async fn format_profile_label(client: &Client, path: &str) -> String {
    if path.is_empty() || path == "/" {
        return "-".to_owned();
    }
    if let Ok(object_path) = OwnedObjectPath::try_from(path.to_owned())
        && let Ok(proxy) = client.profile(object_path).await
        && let (Ok(id), Ok(settings)) = (proxy.id().await, proxy.settings().await)
    {
        let name = setting_string(&settings, "name");
        let ssid = setting_string(&settings, "ssid");
        let label = if name.is_empty() { ssid } else { name };
        let short = short_id(&id);
        return if label.is_empty() {
            short
        } else {
            format!("{} ({short})", terminal_text(&label))
        };
    }
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

pub(crate) async fn device_json(client: &Client, device: &DeviceProxy<'_>) -> CliResult<Value> {
    let profile_path = device.active_profile().await?;
    let profile_str = profile_path.as_str().to_owned();
    let (profile_id, profile_name) = if profile_str == "/" {
        (String::new(), String::new())
    } else if let Ok(proxy) = client.profile(profile_path).await {
        let id = proxy.id().await.unwrap_or_default();
        let name = proxy
            .settings()
            .await
            .map(|settings| {
                let name = setting_string(&settings, "name");
                if name.is_empty() {
                    setting_string(&settings, "ssid")
                } else {
                    name
                }
            })
            .unwrap_or_default();
        (id, name)
    } else {
        (String::new(), String::new())
    };
    let needing_secrets: Vec<String> = device
        .profiles_needing_secrets()
        .await?
        .into_iter()
        .map(|path| path.as_str().to_owned())
        .collect();
    Ok(json!({
        "interface": device.interface().await?,
        "address": device.hardware_address().await?,
        "capabilities": device.capabilities().await?,
        "supported_security": device.supported_security().await?,
        "state": device.state().await?,
        "scanning": device.scanning().await?,
        "scan_generation": device.scan_generation().await?,
        "last_scan_time": device.last_scan_time().await?,
        "scan_failure": device.scan_failure().await?,
        "scan_failure_detail": device.scan_failure_detail().await?,
        "attempt": device.attempt().await?,
        "retry_at_ms": device.retry_at_ms().await?,
        "ssid": device.ssid().await?,
        "profile": profile_str,
        "profile_id": profile_id,
        "profile_name": profile_name,
        "bssid": device.bssid().await?,
        "frequency": device.frequency().await?,
        "security": device.security().await?,
        "signal": device.signal().await?,
        "addresses": device.addresses().await?,
        "gateways": device.gateways().await?,
        "dns": device.dns().await?,
        "l3_phase": device.l3_phase().await?,
        "online_state": device.online_state().await?,
        "last_failure": device.last_failure().await?,
        "last_failure_detail": device.last_failure_detail().await?,
        "autoconnect_enabled": device.autoconnect_enabled().await?,
        "profiles_needing_secrets": needing_secrets,
    }))
}

pub(crate) async fn print_device_summary(
    client: &Client,
    device: &DeviceProxy<'_>,
    json: bool,
) -> CliResult<()> {
    let value = device_json(client, device).await?;
    print(json, &value, || {
        let addresses = json_string_list(&value, "addresses");
        println!(
            "{}: {}  SSID {}  {}",
            value["interface"].as_str().unwrap_or(""),
            value["state"].as_str().unwrap_or(""),
            terminal_text(json_str_or_dash(&value, "ssid")),
            addresses_text(&addresses)
        );
    });
    Ok(())
}

fn id_matches(id: &str, query: &str) -> bool {
    id == query
        || id.replace('-', "") == query
        || (query.len() >= 8
            && query
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            && id.starts_with(query))
}

/// A saved profile match returned by [`matching_profiles`].
pub(crate) struct MatchedProfile {
    pub(crate) path: OwnedObjectPath,
    pub(crate) id: String,
    pub(crate) ssid: String,
    pub(crate) name: String,
    pub(crate) security: String,
    pub(crate) settings: ProfileSettings,
    pub(crate) has_secret: bool,
}

/// Finds all saved profiles matching `query` by id (or 8+ char prefix), name, or SSID.
pub(crate) async fn matching_profiles(
    client: &Client,
    query: &str,
) -> CliResult<Vec<MatchedProfile>> {
    let mut matches: Vec<MatchedProfile> = Vec::new();
    for profile in client.profile_snapshots().await? {
        let name = setting_string(&profile.settings, "name");
        let ssid = setting_string(&profile.settings, "ssid");
        if id_matches(&profile.id, query) || name == query || ssid == query {
            matches.push(MatchedProfile {
                path: profile.path,
                id: profile.id,
                ssid,
                name,
                security: setting_string(&profile.settings, "security"),
                settings: profile.settings,
                has_secret: profile.has_secret,
            });
        }
    }
    Ok(matches)
}

pub(crate) fn format_ambiguous_profiles(query: &str, matches: &[MatchedProfile]) -> String {
    let choices: Vec<String> = matches
        .iter()
        .map(|item| {
            let label = if item.name.is_empty() || item.name == item.ssid {
                item.ssid.clone()
            } else {
                format!("{} ({})", item.name, item.ssid)
            };
            format!("{} [{label}, {}]", short_id(&item.id), item.security)
        })
        .collect();
    format!(
        "{query:?} matches several saved networks ({}); specify the network id",
        choices.join("; ")
    )
}

/// Finds a unique saved network by id (including a unique 8+ character prefix),
/// name, or SSID. Ambiguity or missing match is an error.
pub(crate) async fn resolve_profile(client: &Client, query: &str) -> CliResult<OwnedObjectPath> {
    let mut matches = matching_profiles(client, query).await?;
    match matches.len() {
        1 => Ok(matches.remove(0).path),
        0 => Err(CliError::runtime(format!(
            "no saved network matches {query:?}"
        ))),
        _ => Err(CliError::runtime(format_ambiguous_profiles(
            query, &matches,
        ))),
    }
}

const MAX_CERT_PEM_BYTES: usize = 1024 * 1024;

/// Resolves a certificate argument from either a local PEM file path
/// (deduplicated by SHA-256 fingerprint or auto-imported into the daemon's
/// certificate store) or an already-imported certificate id, 8+ char prefix,
/// or name.
///
/// Returns `(object_path, newly_imported)` so callers can roll back newly
/// imported certificates if a subsequent mutation fails.
pub(crate) async fn resolve_or_import_certificate(
    client: &Client,
    arg: &str,
) -> CliResult<(OwnedObjectPath, bool)> {
    let path = Path::new(arg);
    if path.is_file() {
        let label = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("certificate")
            .to_owned();
        let raw_pem = read_bounded_file(arg, MAX_CERT_PEM_BYTES)?;
        let validated =
            CertificatePem::new(&raw_pem).map_err(|e| CliError::runtime(e.to_string()))?;
        let fingerprint = validated.fingerprint_sha256();
        for existing in client.certificates().await? {
            if existing.fingerprint_sha256().await? == fingerprint {
                return Ok((existing.inner().path().to_owned().into(), false));
            }
        }
        let imported = client
            .manager()
            .await?
            .import_certificate(&label, validated.as_str())
            .await
            .map_err(CliError::from)?;
        return Ok((imported, true));
    }
    let looks_like_path = arg.contains('/')
        || path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("pem")
                    || ext.eq_ignore_ascii_case("crt")
                    || ext.eq_ignore_ascii_case("cer")
            });
    if looks_like_path {
        return Err(CliError::runtime(format!(
            "certificate file not found: {arg}"
        )));
    }
    resolve_certificate(client, arg)
        .await
        .map(|existing| (existing, false))
}

pub(crate) fn put_setting(
    settings: &mut HashMap<String, OwnedVariant>,
    key: &str,
    value: Variant<'_>,
) {
    settings.insert(
        key.to_owned(),
        OwnedVariant::try_from(value).expect("plain value"),
    );
}

/// Finds a certificate by id, id prefix, or name.
async fn resolve_certificate(client: &Client, query: &str) -> CliResult<OwnedObjectPath> {
    let mut matches: Vec<OwnedObjectPath> = Vec::new();
    for certificate in client.certificates().await? {
        let id = certificate.id().await?;
        if id_matches(&id, query) || certificate.name().await? == query {
            let path: OwnedObjectPath = certificate.inner().path().to_owned().into();
            if !matches.contains(&path) {
                matches.push(path);
            }
        }
    }
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(CliError::runtime(format!(
            "no certificate matches {query:?}"
        ))),
        _ => Err(CliError::runtime(format!(
            "{query:?} matches several certificates; specify the certificate id"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_rows_escape_controls_and_align_by_display_width() {
        let raw = "家\n\t\u{1b}[2J\u{202e}";
        let escaped = terminal_text(raw);
        assert_eq!(escaped, r"家\n\t\u{1b}[2J\u{202e}");
        for name in ["家里", "Cafe", "e\u{301}", "👩‍💻"] {
            let line = render_row(&[terminal_text(name), Cow::Borrowed("open")], &[6, 4]);
            assert_eq!(line.strip_suffix("open").unwrap().width(), 8, "{line}");
        }
    }
}

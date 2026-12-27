// SPDX-License-Identifier: LGPL-2.1-or-later

//! `kestrel network` and `kestrel forget`: saved Wi-Fi network management.

use std::collections::HashMap;
use std::io::IsTerminal;

use kestrel_api::client::Client;
use kestrel_api::{ProfileSettings, SecretBundle};
use kestrel_model::{EapMethod, ProfileSecurity};
use serde_json::{Value, json};
use zbus::{OwnedObjectPath, Variant};
use zeroize::Zeroizing;

use crate::cli::{
    EapMode, Ipv6ModeArg, L3Mode, Network, NetworkAddArgs, NetworkEditArgs, Phase2Mode,
    SecurityMode,
};
use crate::common::{
    CliError, CliResult, confirm_delete, dash_if_empty, format_age, print, print_table,
    profile_autoconnect, prompt_optional, prompt_secret, put_setting, read_bounded_file,
    resolve_or_import_certificate, resolve_profile, setting_bool, setting_i32, setting_string,
    short_id, stdin_secret, stdin_secret_labeled,
};

const MAX_PRIVATE_KEY_BYTES: usize = 256 * 1024;

impl SecurityMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Owe => "owe",
            Self::WpaPersonal => "wpa-personal",
            Self::Wpa3Personal => "wpa3-personal",
            Self::WpaEnterprise => "wpa-enterprise",
            Self::Wpa3Enterprise => "wpa3-enterprise",
        }
    }

    pub(crate) const fn to_profile_security(self) -> ProfileSecurity {
        match self {
            Self::Open => ProfileSecurity::Open,
            Self::Owe => ProfileSecurity::Owe,
            Self::WpaPersonal => ProfileSecurity::WpaPersonal,
            Self::Wpa3Personal => ProfileSecurity::Wpa3Personal,
            Self::WpaEnterprise => ProfileSecurity::WpaEnterprise,
            Self::Wpa3Enterprise => ProfileSecurity::Wpa3Enterprise,
        }
    }
}

impl L3Mode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Dhcp => "dhcp",
            Self::Static => "static",
            Self::Unmanaged => "unmanaged",
        }
    }
}

impl Ipv6ModeArg {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Disabled => "disabled",
        }
    }
}

impl EapMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Tls => "tls",
            Self::Peap => "peap",
            Self::Ttls => "ttls",
            Self::Pwd => "pwd",
        }
    }

    pub(crate) const fn to_eap_method(self) -> EapMethod {
        match self {
            Self::Tls => EapMethod::Tls,
            Self::Peap => EapMethod::Peap,
            Self::Ttls => EapMethod::Ttls,
            Self::Pwd => EapMethod::Pwd,
        }
    }
}

impl Phase2Mode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Mschapv2 => "mschapv2",
            Self::Pap => "pap",
            Self::Chap => "chap",
            Self::Mschap => "mschap",
            Self::Gtc => "gtc",
        }
    }
}

pub(crate) async fn run(client: &Client, command: Network, json: bool) -> CliResult<()> {
    match command {
        Network::List => list(client, json).await,
        Network::Show { network } => show(client, &network, json).await,
        Network::Add(args) => add(client, args, json).await,
        Network::Edit(args) => edit(client, args, json).await,
        Network::Delete { network, yes } => forget(client, &network, yes, json).await,
    }
}

pub(crate) async fn forget(client: &Client, query: &str, yes: bool, json: bool) -> CliResult<()> {
    let path = resolve_profile(client, query).await?;
    let profile = client.profile(path).await?;
    let ssid = setting_string(&profile.settings().await?, "ssid");
    if !confirm_delete(&format!("Forget network {ssid:?}? [y/N] "), yes)? {
        print(
            json,
            &json!({"ssid": ssid, "deleted": false, "cancelled": true}),
            || eprintln!("cancelled"),
        );
        return Ok(());
    }
    profile.delete().await?;
    print(json, &json!({"ssid": ssid, "deleted": true}), || {
        println!("forgot network {ssid:?}");
    });
    Ok(())
}

async fn list(client: &Client, json: bool) -> CliResult<()> {
    let mut rows = Vec::new();
    for profile in client.profile_snapshots().await? {
        rows.push(profile_json(
            &profile.id,
            &profile.settings,
            profile.has_secret,
            profile.last_connected,
        )?);
    }
    rows.sort_by(|a, b| {
        b["priority"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["priority"].as_i64().unwrap_or(0))
            .then_with(|| {
                a["ssid"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["ssid"].as_str().unwrap_or(""))
            })
    });
    print(json, &Value::Array(rows.clone()), || {
        let table: Vec<Vec<String>> = rows
            .iter()
            .map(|row| {
                vec![
                    short_id(row["id"].as_str().unwrap_or("")),
                    row["ssid"].as_str().unwrap_or("").to_owned(),
                    row["name"].as_str().unwrap_or("").to_owned(),
                    row["security"].as_str().unwrap_or("").to_owned(),
                    row["priority"].to_string(),
                    format_age(row["last_connected"].as_u64().unwrap_or(0)),
                    if row["autoconnect"].as_bool() == Some(false) {
                        "off".to_owned()
                    } else {
                        "on".to_owned()
                    },
                    if row["has_secret"].as_bool() == Some(true) {
                        "yes".to_owned()
                    } else {
                        "-".to_owned()
                    },
                ]
            })
            .collect();
        print_table(
            &[
                "ID",
                "SSID",
                "NAME",
                "SECURITY",
                "PRI",
                "LAST USED",
                "AUTO",
                "SECRET",
            ],
            &table,
            Some("No saved networks."),
        );
    });
    Ok(())
}

async fn show(client: &Client, query: &str, json: bool) -> CliResult<()> {
    let path = resolve_profile(client, query).await?;
    let profile = client.profile(path).await?;
    let value = profile_json(
        &profile.id().await?,
        &profile.settings().await?,
        profile.has_secret().await?,
        profile.last_connected().await?,
    )?;
    print(json, &value, || print_profile(&value));
    Ok(())
}

async fn add(client: &Client, mut args: NetworkAddArgs, json: bool) -> CliResult<()> {
    let security = args.security.to_profile_security();
    let eap = args.eap.map(EapMode::to_eap_method);
    let secrets = read_secrets(
        &SecretInput {
            ask_secret: args.ask_secret,
            secret_stdin: args.secret_stdin,
            private_key_file: args.private_key_file.as_deref(),
            private_key_password_stdin: args.private_key_password_stdin,
        },
        security,
        eap,
    )?;
    let imported_certs =
        resolve_cert_slots(client, &mut args.ca_cert, &mut args.client_cert).await?;
    let result = async {
        let path = client
            .manager()
            .await?
            .add_profile(settings_from_add_args(&args), secrets)
            .await?;
        let id = client.profile(path).await?.id().await?;
        Ok::<String, CliError>(id)
    }
    .await;
    match result {
        Ok(id) => {
            print(json, &json!({"id": id}), || println!("{id}"));
            Ok(())
        }
        Err(error) => {
            rollback_imported_certs(client, &imported_certs).await;
            Err(error)
        }
    }
}

async fn edit(client: &Client, mut args: NetworkEditArgs, json: bool) -> CliResult<()> {
    let path = resolve_profile(client, &args.network).await?;
    let proxy = client.profile(path).await?;
    let existing_settings = proxy.settings().await?;
    let effective_security = match args.security {
        Some(mode) => mode.to_profile_security(),
        None => ProfileSecurity::parse(&setting_string(&existing_settings, "security"))
            .unwrap_or(ProfileSecurity::Open),
    };
    let effective_eap = if let Some(mode) = args.eap {
        Some(mode.to_eap_method())
    } else {
        let current = setting_string(&existing_settings, "enterprise.eap");
        if current.is_empty() {
            None
        } else {
            EapMethod::parse(&current).ok()
        }
    };

    let asked = args.secret_stdin
        || args.ask_secret
        || args.private_key_file.is_some()
        || args.private_key_password_stdin;
    let secrets = if asked {
        let prompt_security = if args.ask_secret || args.secret_stdin {
            effective_security
        } else {
            ProfileSecurity::Open
        };
        let bundle = read_secrets(
            &SecretInput {
                ask_secret: args.ask_secret,
                secret_stdin: args.secret_stdin,
                private_key_file: args.private_key_file.as_deref(),
                private_key_password_stdin: args.private_key_password_stdin,
            },
            prompt_security,
            effective_eap,
        )?;
        (!bundle.is_empty()).then_some(bundle)
    } else {
        None
    };

    let (action, value) = match (secrets, args.clear_secret) {
        (Some(bundle), _) => ("set", bundle),
        (None, true) => ("clear", SecretBundle::new()),
        (None, false) => ("keep", SecretBundle::new()),
    };
    let id = proxy.id().await?;
    let imported_certs =
        resolve_cert_slots(client, &mut args.ca_cert, &mut args.client_cert).await?;
    if let Err(error) = proxy
        .update(settings_from_edit_args(&args), action, value)
        .await
    {
        rollback_imported_certs(client, &imported_certs).await;
        return Err(CliError::from(error));
    }
    print(json, &json!({"id": id, "updated": true}), || {
        println!("updated network {}", short_id(&id));
    });
    Ok(())
}

struct SecretInput<'a> {
    ask_secret: bool,
    secret_stdin: bool,
    private_key_file: Option<&'a str>,
    private_key_password_stdin: bool,
}

fn read_secrets(
    input: &SecretInput<'_>,
    security: ProfileSecurity,
    eap: Option<EapMethod>,
) -> CliResult<SecretBundle> {
    let mut bundle = SecretBundle::new();
    let interactive = std::io::stdin().is_terminal();
    let needs_passphrase = security.needs_secret() && eap != Some(EapMethod::Tls);
    let passphrase = if input.secret_stdin {
        Some(stdin_secret()?)
    } else if input.ask_secret || (needs_passphrase && interactive) {
        Some(prompt_secret()?)
    } else {
        None
    };
    if let Some(passphrase) = passphrase {
        bundle.insert("passphrase".to_owned(), passphrase.as_str().to_owned());
    }
    if let Some(path) = input.private_key_file {
        let key = Zeroizing::new(read_bounded_file(path, MAX_PRIVATE_KEY_BYTES)?);
        if key.trim().is_empty() {
            return Err(CliError::runtime(format!("{path} is empty")));
        }
        bundle.insert("private_key".to_owned(), key.as_str().to_owned());
        let password = if input.private_key_password_stdin {
            Some(stdin_secret_labeled("private key passphrase")?)
        } else if interactive {
            prompt_optional("Private key passphrase (empty for none): ")?
        } else {
            None
        };
        if let Some(password) = password {
            bundle.insert(
                "private_key_password".to_owned(),
                password.as_str().to_owned(),
            );
        }
    }
    Ok(bundle)
}

async fn resolve_cert_slots(
    client: &Client,
    ca_cert: &mut Option<String>,
    client_cert: &mut Option<String>,
) -> CliResult<Vec<OwnedObjectPath>> {
    let mut newly_imported = Vec::new();
    for slot in [ca_cert, client_cert] {
        let Some(query) = slot.clone() else {
            continue;
        };
        match resolve_or_import_certificate(client, &query).await {
            Ok((path, imported)) => {
                if imported {
                    newly_imported.push(path.clone());
                }
                match client.certificate(path).await {
                    Ok(proxy) => match proxy.id().await {
                        Ok(id) => *slot = Some(id),
                        Err(error) => {
                            rollback_imported_certs(client, &newly_imported).await;
                            return Err(CliError::from(error));
                        }
                    },
                    Err(error) => {
                        rollback_imported_certs(client, &newly_imported).await;
                        return Err(CliError::from(error));
                    }
                }
            }
            Err(error) => {
                rollback_imported_certs(client, &newly_imported).await;
                return Err(error);
            }
        }
    }
    Ok(newly_imported)
}

async fn rollback_imported_certs(client: &Client, paths: &[OwnedObjectPath]) {
    for path in paths {
        if let Ok(proxy) = client.certificate(path.clone()).await {
            let _ = proxy.delete().await;
        }
    }
}

pub(crate) fn settings_from_add_args(args: &NetworkAddArgs) -> ProfileSettings {
    let mut settings: ProfileSettings = HashMap::new();
    put_setting(&mut settings, "ssid", Variant::from(args.ssid.as_str()));
    put_setting(
        &mut settings,
        "security",
        Variant::from(args.security.as_str()),
    );
    if let Some(value) = &args.name {
        put_setting(&mut settings, "name", Variant::from(value.as_str()));
    }
    if let Some(value) = args.priority {
        put_setting(&mut settings, "priority", Variant::from(value));
    }
    if args.hidden {
        put_setting(&mut settings, "hidden", Variant::from(true));
    }
    if args.no_autoconnect {
        put_setting(&mut settings, "autoconnect", Variant::from(false));
    }
    if let Some(value) = &args.bssid {
        put_setting(&mut settings, "bssid", Variant::from(value.as_str()));
    }
    apply_add_l3(args, &mut settings);
    apply_add_enterprise(args, &mut settings);
    settings
}

fn apply_add_l3(args: &NetworkAddArgs, settings: &mut ProfileSettings) {
    if let Some(value) = args.l3 {
        put_setting(settings, "l3", Variant::from(value.as_str()));
    }
    if let Some(value) = args.ipv6 {
        put_setting(settings, "ipv6", Variant::from(value.as_str()));
    }
    if !args.addresses.is_empty() {
        put_setting(settings, "addresses", Variant::from(args.addresses.clone()));
    }
    if let Some(value) = &args.gateway4 {
        put_setting(settings, "gateway4", Variant::from(value.as_str()));
    }
    if let Some(value) = &args.gateway6 {
        put_setting(settings, "gateway6", Variant::from(value.as_str()));
    }
    if !args.dns.is_empty() {
        put_setting(settings, "dns", Variant::from(args.dns.clone()));
    }
    if !args.domains.is_empty() {
        put_setting(settings, "domains", Variant::from(args.domains.clone()));
    }
}

fn apply_add_enterprise(args: &NetworkAddArgs, settings: &mut ProfileSettings) {
    if let Some(value) = args.eap {
        put_setting(settings, "enterprise.eap", Variant::from(value.as_str()));
    }
    if let Some(value) = &args.identity {
        put_setting(
            settings,
            "enterprise.identity",
            Variant::from(value.as_str()),
        );
    }
    if let Some(value) = &args.anonymous_identity {
        put_setting(
            settings,
            "enterprise.anonymous_identity",
            Variant::from(value.as_str()),
        );
    }
    if let Some(value) = args.phase2 {
        put_setting(settings, "enterprise.phase2", Variant::from(value.as_str()));
    }
    if let Some(value) = &args.ca_cert {
        put_setting(
            settings,
            "enterprise.ca_cert",
            Variant::from(value.as_str()),
        );
    }
    if args.system_ca {
        put_setting(settings, "enterprise.system_ca", Variant::from(true));
    }
    if let Some(value) = &args.client_cert {
        put_setting(
            settings,
            "enterprise.client_cert",
            Variant::from(value.as_str()),
        );
    }
    if let Some(value) = &args.domain_suffix_match {
        put_setting(
            settings,
            "enterprise.domain_suffix_match",
            Variant::from(value.as_str()),
        );
    }
    if !args.altsubject_match.is_empty() {
        put_setting(
            settings,
            "enterprise.altsubject_match",
            Variant::from(args.altsubject_match.clone()),
        );
    }
}

fn settings_from_edit_args(args: &NetworkEditArgs) -> ProfileSettings {
    let mut settings: ProfileSettings = HashMap::new();
    if let Some(value) = &args.ssid {
        put_setting(&mut settings, "ssid", Variant::from(value.as_str()));
    }
    if let Some(value) = args.security {
        put_setting(&mut settings, "security", Variant::from(value.as_str()));
    }
    if let Some(value) = &args.name {
        put_setting(&mut settings, "name", Variant::from(value.as_str()));
    }
    if let Some(value) = args.priority {
        put_setting(&mut settings, "priority", Variant::from(value));
    }
    if let Some(value) = args.hidden {
        put_setting(&mut settings, "hidden", Variant::from(value));
    }
    if let Some(value) = args.autoconnect {
        put_setting(&mut settings, "autoconnect", Variant::from(value));
    }
    if args.clear_bssid {
        put_setting(&mut settings, "bssid", Variant::from(""));
    } else if let Some(value) = &args.bssid {
        put_setting(&mut settings, "bssid", Variant::from(value.as_str()));
    }
    apply_edit_l3(args, &mut settings);
    apply_edit_enterprise(args, &mut settings);
    settings
}

fn apply_edit_l3(args: &NetworkEditArgs, settings: &mut ProfileSettings) {
    if let Some(value) = args.l3 {
        put_setting(settings, "l3", Variant::from(value.as_str()));
    }
    if let Some(value) = args.ipv6 {
        put_setting(settings, "ipv6", Variant::from(value.as_str()));
    }
    if !args.addresses.is_empty() {
        put_setting(settings, "addresses", Variant::from(args.addresses.clone()));
    }
    if args.clear_gateway4 {
        put_setting(settings, "gateway4", Variant::from(""));
    } else if let Some(value) = &args.gateway4 {
        put_setting(settings, "gateway4", Variant::from(value.as_str()));
    }
    if args.clear_gateway6 {
        put_setting(settings, "gateway6", Variant::from(""));
    } else if let Some(value) = &args.gateway6 {
        put_setting(settings, "gateway6", Variant::from(value.as_str()));
    }
    if args.clear_dns {
        put_setting(settings, "dns", Variant::from(Vec::<String>::new()));
    } else if !args.dns.is_empty() {
        put_setting(settings, "dns", Variant::from(args.dns.clone()));
    }
    if args.clear_domains {
        put_setting(settings, "domains", Variant::from(Vec::<String>::new()));
    } else if !args.domains.is_empty() {
        put_setting(settings, "domains", Variant::from(args.domains.clone()));
    }
}

fn apply_edit_enterprise(args: &NetworkEditArgs, settings: &mut ProfileSettings) {
    if let Some(value) = args.eap {
        put_setting(settings, "enterprise.eap", Variant::from(value.as_str()));
    }
    if let Some(value) = &args.identity {
        put_setting(
            settings,
            "enterprise.identity",
            Variant::from(value.as_str()),
        );
    }
    if args.clear_anonymous_identity {
        put_setting(settings, "enterprise.anonymous_identity", Variant::from(""));
    } else if let Some(value) = &args.anonymous_identity {
        put_setting(
            settings,
            "enterprise.anonymous_identity",
            Variant::from(value.as_str()),
        );
    }
    if args.clear_phase2 {
        put_setting(settings, "enterprise.phase2", Variant::from(""));
    } else if let Some(value) = args.phase2 {
        put_setting(settings, "enterprise.phase2", Variant::from(value.as_str()));
    }
    if args.clear_ca_cert {
        put_setting(settings, "enterprise.ca_cert", Variant::from(""));
    } else if let Some(value) = &args.ca_cert {
        put_setting(
            settings,
            "enterprise.ca_cert",
            Variant::from(value.as_str()),
        );
    }
    if let Some(value) = args.system_ca {
        put_setting(settings, "enterprise.system_ca", Variant::from(value));
    }
    if args.clear_client_cert {
        put_setting(settings, "enterprise.client_cert", Variant::from(""));
    } else if let Some(value) = &args.client_cert {
        put_setting(
            settings,
            "enterprise.client_cert",
            Variant::from(value.as_str()),
        );
    }
    if args.clear_domain_suffix_match {
        put_setting(
            settings,
            "enterprise.domain_suffix_match",
            Variant::from(""),
        );
    } else if let Some(value) = &args.domain_suffix_match {
        put_setting(
            settings,
            "enterprise.domain_suffix_match",
            Variant::from(value.as_str()),
        );
    }
    if args.clear_altsubject_match {
        put_setting(
            settings,
            "enterprise.altsubject_match",
            Variant::from(Vec::<String>::new()),
        );
    } else if !args.altsubject_match.is_empty() {
        put_setting(
            settings,
            "enterprise.altsubject_match",
            Variant::from(args.altsubject_match.clone()),
        );
    }
}

fn profile_json(
    id: &str,
    settings: &ProfileSettings,
    has_secret: bool,
    last_connected: u64,
) -> CliResult<Value> {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(id));
    let mut keys: Vec<&String> = settings.keys().collect();
    keys.sort();
    for key in keys {
        let value = settings[key]
            .try_clone()
            .map_err(|error| CliError::runtime(error.to_string()))?;
        let value = match &*value {
            Variant::Str(value) => json!(value.as_str()),
            Variant::Bool(value) => json!(value),
            Variant::I32(value) => json!(value),
            Variant::Array(_) => json!(Vec::<String>::try_from(value).unwrap_or_default()),
            other => json!(other.to_string()),
        };
        map.insert(key.clone(), value);
    }
    map.insert("has_secret".into(), json!(has_secret));
    map.insert("last_connected".into(), json!(last_connected));
    map.insert("autoconnect".into(), json!(profile_autoconnect(settings)));
    map.insert(
        "hidden".into(),
        json!(setting_bool(settings, "hidden").unwrap_or(false)),
    );
    map.insert("ssid".into(), json!(setting_string(settings, "ssid")));
    map.insert("name".into(), json!(setting_string(settings, "name")));
    map.insert(
        "security".into(),
        json!(setting_string(settings, "security")),
    );
    map.insert(
        "priority".into(),
        json!(setting_i32(settings, "priority").unwrap_or(0)),
    );
    Ok(Value::Object(map))
}

fn print_profile(value: &Value) {
    println!("ID: {}", value["id"].as_str().unwrap_or(""));
    println!(
        "SSID: {}",
        crate::common::terminal_text(value["ssid"].as_str().unwrap_or(""))
    );
    println!(
        "Name: {}",
        crate::common::terminal_text(value["name"].as_str().unwrap_or(""))
    );
    println!("Security: {}", value["security"].as_str().unwrap_or(""));
    println!("Priority: {}", value["priority"]);
    println!(
        "Autoconnect: {}",
        if value["autoconnect"].as_bool() == Some(false) {
            "off"
        } else {
            "on"
        }
    );
    println!(
        "Hidden: {}",
        if value["hidden"].as_bool() == Some(true) {
            "yes"
        } else {
            "no"
        }
    );
    println!(
        "BSSID: {}",
        dash_if_empty(value["bssid"].as_str().unwrap_or(""))
    );
    println!("L3: {}", value["l3"].as_str().unwrap_or("dhcp"));
    print_l3_fields(value);
    print_enterprise_fields(value);
    println!(
        "Last connected: {} ({})",
        value["last_connected"],
        format_age(value["last_connected"].as_u64().unwrap_or(0))
    );
    println!(
        "Secret: {}",
        if value["has_secret"].as_bool() == Some(true) {
            "yes"
        } else {
            "no"
        }
    );
}

fn print_l3_fields(value: &Value) {
    for (label, key) in [
        ("IPv6", "ipv6"),
        ("Addresses", "addresses"),
        ("Gateway4", "gateway4"),
        ("Gateway6", "gateway6"),
        ("DNS", "dns"),
        ("Domains", "domains"),
    ] {
        let text = match &value[key] {
            Value::String(text) => text.clone(),
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        if !text.is_empty() {
            println!("{label}: {text}");
        }
    }
}

fn print_enterprise_fields(value: &Value) {
    let Some(eap) = value["enterprise.eap"].as_str() else {
        return;
    };
    if eap.is_empty() {
        return;
    }
    println!("Enterprise: EAP-{}", eap.to_ascii_uppercase());
    for (label, key) in [
        ("Identity", "enterprise.identity"),
        ("Anonymous identity", "enterprise.anonymous_identity"),
        ("Phase2", "enterprise.phase2"),
        ("CA certificate", "enterprise.ca_cert"),
        ("Client certificate", "enterprise.client_cert"),
        ("Domain suffix match", "enterprise.domain_suffix_match"),
    ] {
        let text = value[key].as_str().unwrap_or("");
        if !text.is_empty() {
            println!("{label}: {text}");
        }
    }
    if value["enterprise.system_ca"].as_bool() == Some(true) {
        println!("CA: system trust store");
    }
    let alt: Vec<&str> = value["enterprise.altsubject_match"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !alt.is_empty() {
        println!("SubjectAltName match: {}", alt.join(", "));
    }
}

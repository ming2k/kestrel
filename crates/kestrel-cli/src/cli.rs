// SPDX-License-Identifier: LGPL-2.1-or-later

//! Pure `clap` command-line schema for `kestrel`.
//!
//! Kept free of runtime dependencies so `build.rs` can compile it directly to
//! generate shell completion scripts without invoking the runtime binary.

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "kestrel",
    version,
    about = "Control Linux wireless networking via Kestrel"
)]
pub(crate) struct Cli {
    /// Target D-Bus (`system`, `session`, or a D-Bus address).
    #[arg(long, global = true, env = "KESTREL_BUS", default_value = "system")]
    pub(crate) bus: String,

    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub(crate) json: bool,

    #[command(subcommand)]
    pub(crate) command: Command,
}

/// Optional `-d / --device` flag shared across single-device commands.
#[derive(Debug, Default, Clone, Args)]
pub(crate) struct DeviceOpt {
    /// Wireless interface name (auto-selected when unique or configured via `[wireless].default_device`).
    #[arg(
        short = 'd',
        long = "device",
        env = "KESTREL_DEVICE",
        value_name = "IFACE"
    )]
    pub(crate) device: Option<String>,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Command {
    /// Show wireless overview or detailed status of one device.
    Status {
        /// Optional wireless interface name for detailed single-device status.
        device: Option<String>,
        /// Redraw once a second until interrupted.
        #[arg(short = 'w', long, conflicts_with = "json")]
        watch: bool,
    },
    /// Scan for visible Wi-Fi networks (or print cached results with `--cached`).
    Scan(ScanArgs),
    /// Connect to a saved network or new SSID (omit target to resume autoconnect).
    Connect(ConnectArgs),
    /// Disconnect and hold autoconnect until `kestrel connect`.
    Disconnect {
        #[command(flatten)]
        device: DeviceOpt,
        /// Return immediately after the request is accepted.
        #[arg(long)]
        no_wait: bool,
        /// Seconds to wait for the link to become idle.
        #[arg(short = 't', long, default_value_t = 15)]
        timeout: u64,
    },
    /// Forget a saved network and its sealed secret.
    Forget {
        /// Saved network UUID, 8+ char prefix, name, or SSID.
        network: String,
        /// Do not ask for confirmation.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Enable wireless networking persistently.
    On,
    /// Disable wireless networking persistently (stops station, hotspot, and P2P).
    Off,
    /// Manage saved Wi-Fi networks.
    #[command(subcommand)]
    Network(Network),
    /// Show hotspot status, or turn a SoftAP hotspot on/off.
    Hotspot(HotspotArgs),
}

#[derive(Debug, Args)]
pub(crate) struct ScanArgs {
    #[command(flatten)]
    pub(crate) device: DeviceOpt,
    /// Show every BSS instead of the strongest per SSID and security mode.
    #[arg(short = 'a', long)]
    pub(crate) all: bool,
    /// Print the latest cached scan results without triggering a new scan.
    #[arg(long)]
    pub(crate) cached: bool,
    /// Show cached results, refresh now and follow changes until interrupted.
    #[arg(short = 'w', long, conflicts_with_all = ["cached", "json"])]
    pub(crate) watch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum PersonalSecurityMode {
    Open,
    Owe,
    WpaPersonal,
    Wpa3Personal,
}

#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct ConnectArgs {
    /// Saved network (id, id prefix, name, or SSID) or new SSID to join.
    /// Omit to resume autoconnect on the device.
    pub(crate) target: Option<String>,
    #[command(flatten)]
    pub(crate) device: DeviceOpt,
    /// Security mode for a new network (inferred from scan when omitted).
    #[arg(long, value_enum)]
    pub(crate) security: Option<PersonalSecurityMode>,
    /// Human-readable label for a created or updated network.
    #[arg(long)]
    pub(crate) name: Option<String>,
    /// Autoconnect priority (higher wins; allows negative values).
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) priority: Option<i32>,
    /// The network does not broadcast its SSID; requires `--security`.
    #[arg(long)]
    pub(crate) hidden: bool,
    /// Prompt for a passphrase even if the network already stores one.
    #[arg(long, conflicts_with = "secret_stdin")]
    pub(crate) ask_secret: bool,
    /// Read the passphrase from the first line of standard input.
    #[arg(long)]
    pub(crate) secret_stdin: bool,
    /// Return immediately after the request is accepted.
    #[arg(long)]
    pub(crate) no_wait: bool,
    /// Seconds to wait for discovery and connection, excluding passphrase input.
    #[arg(short = 't', long, default_value_t = 30)]
    pub(crate) timeout: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum SecurityMode {
    Open,
    Owe,
    WpaPersonal,
    Wpa3Personal,
    WpaEnterprise,
    Wpa3Enterprise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum L3Mode {
    Dhcp,
    Static,
    Unmanaged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Ipv6ModeArg {
    Auto,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum EapMode {
    Tls,
    Peap,
    Ttls,
    Pwd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Phase2Mode {
    Mschapv2,
    Pap,
    Chap,
    Mschap,
    Gtc,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Network {
    /// List saved networks, highest priority first.
    List,
    /// Show one saved network.
    Show {
        /// Saved network UUID, 8+ char prefix, name, or SSID.
        network: String,
    },
    /// Create a saved network.
    Add(NetworkAddArgs),
    /// Modify a saved network.
    Edit(NetworkEditArgs),
    /// Delete a saved network and its sealed secret.
    Delete {
        /// Saved network UUID, 8+ char prefix, name, or SSID.
        network: String,
        /// Do not ask for confirmation.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct NetworkAddArgs {
    /// Network SSID (1-32 UTF-8 bytes).
    pub(crate) ssid: String,
    /// Security mode.
    #[arg(long, value_enum)]
    pub(crate) security: SecurityMode,

    /// Human-readable label shown in listings.
    #[arg(long, help_heading = "General Options")]
    pub(crate) name: Option<String>,
    /// Autoconnect priority (higher wins; allows negative values).
    #[arg(long, allow_hyphen_values = true, help_heading = "General Options")]
    pub(crate) priority: Option<i32>,
    /// Mark the network as hidden (non-broadcasting SSID).
    #[arg(long, help_heading = "General Options")]
    pub(crate) hidden: bool,
    /// Disable automatic connection to this network.
    #[arg(long, help_heading = "General Options")]
    pub(crate) no_autoconnect: bool,
    /// Pin to a specific access point BSSID.
    #[arg(long, help_heading = "General Options")]
    pub(crate) bssid: Option<String>,

    /// Layer-3 address configuration mode.
    #[arg(long, value_enum, help_heading = "L3 / IP Options")]
    pub(crate) l3: Option<L3Mode>,
    /// IPv6 mode (with `--l3 dhcp`).
    #[arg(long, value_enum, help_heading = "L3 / IP Options")]
    pub(crate) ipv6: Option<Ipv6ModeArg>,
    /// Static CIDR address (repeatable, with `--l3 static`).
    #[arg(long = "address", help_heading = "L3 / IP Options")]
    pub(crate) addresses: Vec<String>,
    /// Static IPv4 default gateway.
    #[arg(long, help_heading = "L3 / IP Options")]
    pub(crate) gateway4: Option<String>,
    /// Static IPv6 default gateway.
    #[arg(long, help_heading = "L3 / IP Options")]
    pub(crate) gateway6: Option<String>,
    /// Static DNS server IP (repeatable).
    #[arg(long = "dns", help_heading = "L3 / IP Options")]
    pub(crate) dns: Vec<String>,
    /// Static DNS search domain (repeatable).
    #[arg(long = "domain", help_heading = "L3 / IP Options")]
    pub(crate) domains: Vec<String>,

    /// 802.1X outer EAP method.
    #[arg(long, value_enum, help_heading = "802.1X Enterprise Options")]
    pub(crate) eap: Option<EapMode>,
    /// 802.1X outer identity (usually `user` or `user@realm`).
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) identity: Option<String>,
    /// Optional outer identity sent before inner authentication.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) anonymous_identity: Option<String>,
    /// Inner authentication method for PEAP/TTLS.
    #[arg(long, value_enum, help_heading = "802.1X Enterprise Options")]
    pub(crate) phase2: Option<Phase2Mode>,
    /// CA certificate PEM file path (auto-imported) or imported certificate id/name.
    #[arg(
        long,
        conflicts_with = "system_ca",
        help_heading = "802.1X Enterprise Options"
    )]
    pub(crate) ca_cert: Option<String>,
    /// Trust the host system CA store for server verification.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) system_ca: bool,
    /// Client certificate PEM file path (auto-imported) or imported certificate id/name (EAP-TLS).
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) client_cert: Option<String>,
    /// Required server certificate domain suffix.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) domain_suffix_match: Option<String>,
    /// Accepted RADIUS `SubjectAltName` patterns (repeatable).
    #[arg(long = "altsubject-match", help_heading = "802.1X Enterprise Options")]
    pub(crate) altsubject_match: Vec<String>,

    /// Prompt for passphrase interactively on the terminal.
    #[arg(long, conflicts_with = "secret_stdin", help_heading = "Credentials")]
    pub(crate) ask_secret: bool,
    /// Read passphrase from the first line of standard input.
    #[arg(long, help_heading = "Credentials")]
    pub(crate) secret_stdin: bool,
    /// Local PEM private key file for EAP-TLS (max 256 KiB; sealed via systemd-creds).
    #[arg(long, help_heading = "Credentials")]
    pub(crate) private_key_file: Option<String>,
    /// Read the private key's passphrase from the first line of standard input.
    #[arg(
        long,
        requires = "private_key_file",
        conflicts_with = "secret_stdin",
        help_heading = "Credentials"
    )]
    pub(crate) private_key_password_stdin: bool,
}

#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct NetworkEditArgs {
    /// Saved network UUID, 8+ char prefix, name, or SSID.
    pub(crate) network: String,

    /// Change the network SSID (1-32 UTF-8 bytes).
    #[arg(long, help_heading = "General Options")]
    pub(crate) ssid: Option<String>,
    /// Change the security mode (clears any kept secret).
    #[arg(long, value_enum, help_heading = "General Options")]
    pub(crate) security: Option<SecurityMode>,
    /// Change the human-readable label.
    #[arg(long, help_heading = "General Options")]
    pub(crate) name: Option<String>,
    /// Change autoconnect priority (higher wins; allows negative values).
    #[arg(long, allow_hyphen_values = true, help_heading = "General Options")]
    pub(crate) priority: Option<i32>,
    /// Mark or unmark the network as hidden (`true` or `false`).
    #[arg(long, value_name = "BOOL", help_heading = "General Options")]
    pub(crate) hidden: Option<bool>,
    /// Enable or disable autoconnect for this network (`true` or `false`).
    #[arg(long, value_name = "BOOL", help_heading = "General Options")]
    pub(crate) autoconnect: Option<bool>,
    /// Pin to a specific access point BSSID.
    #[arg(long, conflicts_with = "clear_bssid", help_heading = "General Options")]
    pub(crate) bssid: Option<String>,
    /// Remove any pinned BSSID.
    #[arg(long, help_heading = "General Options")]
    pub(crate) clear_bssid: bool,

    /// Change the Layer-3 address configuration mode.
    #[arg(long, value_enum, help_heading = "L3 / IP Options")]
    pub(crate) l3: Option<L3Mode>,
    /// Change the IPv6 mode (with `--l3 dhcp`).
    #[arg(long, value_enum, help_heading = "L3 / IP Options")]
    pub(crate) ipv6: Option<Ipv6ModeArg>,
    /// Replace static CIDR addresses (repeatable, with `--l3 static`).
    #[arg(long = "address", help_heading = "L3 / IP Options")]
    pub(crate) addresses: Vec<String>,
    /// Set static IPv4 default gateway.
    #[arg(
        long,
        conflicts_with = "clear_gateway4",
        help_heading = "L3 / IP Options"
    )]
    pub(crate) gateway4: Option<String>,
    /// Clear static IPv4 default gateway.
    #[arg(long, help_heading = "L3 / IP Options")]
    pub(crate) clear_gateway4: bool,
    /// Set static IPv6 default gateway.
    #[arg(
        long,
        conflicts_with = "clear_gateway6",
        help_heading = "L3 / IP Options"
    )]
    pub(crate) gateway6: Option<String>,
    /// Clear static IPv6 default gateway.
    #[arg(long, help_heading = "L3 / IP Options")]
    pub(crate) clear_gateway6: bool,
    /// Replace static DNS servers (repeatable).
    #[arg(
        long = "dns",
        conflicts_with = "clear_dns",
        help_heading = "L3 / IP Options"
    )]
    pub(crate) dns: Vec<String>,
    /// Clear static DNS servers.
    #[arg(long, help_heading = "L3 / IP Options")]
    pub(crate) clear_dns: bool,
    /// Replace static DNS search domains (repeatable).
    #[arg(
        long = "domain",
        conflicts_with = "clear_domains",
        help_heading = "L3 / IP Options"
    )]
    pub(crate) domains: Vec<String>,
    /// Clear static DNS search domains.
    #[arg(long, help_heading = "L3 / IP Options")]
    pub(crate) clear_domains: bool,

    /// Change the 802.1X outer EAP method (clears any kept secret).
    #[arg(long, value_enum, help_heading = "802.1X Enterprise Options")]
    pub(crate) eap: Option<EapMode>,
    /// Change the 802.1X outer identity.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) identity: Option<String>,
    /// Set the optional outer anonymous identity.
    #[arg(
        long,
        conflicts_with = "clear_anonymous_identity",
        help_heading = "802.1X Enterprise Options"
    )]
    pub(crate) anonymous_identity: Option<String>,
    /// Clear the anonymous identity.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) clear_anonymous_identity: bool,
    /// Set the inner authentication method for PEAP/TTLS.
    #[arg(
        long,
        value_enum,
        conflicts_with = "clear_phase2",
        help_heading = "802.1X Enterprise Options"
    )]
    pub(crate) phase2: Option<Phase2Mode>,
    /// Clear the inner authentication method.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) clear_phase2: bool,
    /// Set the CA certificate from a PEM file path (auto-imported) or imported id/name.
    #[arg(
        long,
        conflicts_with = "clear_ca_cert",
        help_heading = "802.1X Enterprise Options"
    )]
    pub(crate) ca_cert: Option<String>,
    /// Clear the CA certificate reference.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) clear_ca_cert: bool,
    /// Enable or disable trusting the host system CA store (`true` or `false`).
    #[arg(long, value_name = "BOOL", help_heading = "802.1X Enterprise Options")]
    pub(crate) system_ca: Option<bool>,
    /// Set the client certificate from a PEM file path (auto-imported) or imported id/name.
    #[arg(
        long,
        conflicts_with = "clear_client_cert",
        help_heading = "802.1X Enterprise Options"
    )]
    pub(crate) client_cert: Option<String>,
    /// Clear the client certificate reference.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) clear_client_cert: bool,
    /// Set the required server certificate domain suffix.
    #[arg(
        long,
        conflicts_with = "clear_domain_suffix_match",
        help_heading = "802.1X Enterprise Options"
    )]
    pub(crate) domain_suffix_match: Option<String>,
    /// Clear the server certificate domain suffix match.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) clear_domain_suffix_match: bool,
    /// Replace accepted RADIUS `SubjectAltName` patterns (repeatable).
    #[arg(
        long = "altsubject-match",
        conflicts_with = "clear_altsubject_match",
        help_heading = "802.1X Enterprise Options"
    )]
    pub(crate) altsubject_match: Vec<String>,
    /// Clear accepted RADIUS `SubjectAltName` patterns.
    #[arg(long, help_heading = "802.1X Enterprise Options")]
    pub(crate) clear_altsubject_match: bool,

    /// Prompt for a new passphrase interactively on the terminal.
    #[arg(
        long,
        conflicts_with_all = ["secret_stdin", "clear_secret"],
        help_heading = "Credentials"
    )]
    pub(crate) ask_secret: bool,
    /// Read a new passphrase from the first line of standard input.
    #[arg(long, conflicts_with = "clear_secret", help_heading = "Credentials")]
    pub(crate) secret_stdin: bool,
    /// Replace the EAP-TLS private key from a local PEM file (max 256 KiB).
    #[arg(long, conflicts_with = "clear_secret", help_heading = "Credentials")]
    pub(crate) private_key_file: Option<String>,
    /// Read the private key's passphrase from the first line of standard input.
    #[arg(
        long,
        requires = "private_key_file",
        conflicts_with_all = ["secret_stdin", "clear_secret"],
        help_heading = "Credentials"
    )]
    pub(crate) private_key_password_stdin: bool,
    /// Remove the stored secret bundle.
    #[arg(long, help_heading = "Credentials")]
    pub(crate) clear_secret: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum HotspotSecurityMode {
    Open,
    WpaPersonal,
    Wpa3Personal,
}

#[derive(Debug, Args)]
pub(crate) struct HotspotArgs {
    /// Wireless interface name (auto-selected when unique or configured via `[wireless].default_device`).
    #[arg(
        short = 'd',
        long = "device",
        env = "KESTREL_DEVICE",
        value_name = "IFACE",
        global = true
    )]
    pub(crate) device: Option<String>,
    #[command(subcommand)]
    pub(crate) command: Option<HotspotCommand>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum HotspotCommand {
    /// Turn on a SoftAP hotspot.
    On(HotspotOnArgs),
    /// Turn off the hotspot and restore station orchestration.
    Off {
        /// Return immediately after the request is accepted.
        #[arg(long)]
        no_wait: bool,
        /// Seconds to wait for the hotspot to stop.
        #[arg(short = 't', long, default_value_t = 15)]
        timeout: u64,
    },
}

#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct HotspotOnArgs {
    /// Hotspot SSID (1-32 UTF-8 bytes).
    pub(crate) ssid: String,
    /// Security mode.
    #[arg(long, value_enum, default_value_t = HotspotSecurityMode::WpaPersonal)]
    pub(crate) security: HotspotSecurityMode,
    /// Operating channel in MHz; omit to let the backend choose.
    #[arg(short = 'f', long)]
    pub(crate) frequency: Option<u32>,
    /// Do not broadcast the SSID.
    #[arg(long)]
    pub(crate) hidden: bool,
    /// Prompt for the passphrase on the terminal.
    #[arg(long, conflicts_with = "secret_stdin")]
    pub(crate) ask_secret: bool,
    /// Read the passphrase from the first line of standard input.
    #[arg(long)]
    pub(crate) secret_stdin: bool,
    /// Return immediately after the request is accepted.
    #[arg(long)]
    pub(crate) no_wait: bool,
    /// Seconds to wait for the hotspot to become active.
    #[arg(short = 't', long, default_value_t = 30)]
    pub(crate) timeout: u64,
}

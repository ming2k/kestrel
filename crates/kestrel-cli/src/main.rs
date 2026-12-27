// SPDX-License-Identifier: LGPL-2.1-or-later

//! `kestrel`: the command-line client for the Kestrel wireless orchestrator.
//!
//! It is deliberately a thin, task-oriented consumer of the public D-Bus API:
//! scanning, association, saved networks, secrets, and policy all live in
//! `kestrel-daemon`. Secrets are never accepted via `argv`.

mod cli;
mod common;
mod hotspot;
mod network;
mod polkit;
mod station;
mod status;

use std::process::ExitCode;

use clap::{CommandFactory, Parser, error::ErrorKind};
use kestrel_api::client::Client;

use crate::cli::{Cli, Command, HotspotCommand, Network};
use crate::common::{CliError, CliResult};

impl Cli {
    fn parse_checked_from(
        args: impl IntoIterator<Item = impl Into<std::ffi::OsString> + Clone>,
    ) -> Result<Self, clap::Error> {
        let cli = Self::try_parse_from(args)?;
        // clap checks subcommand conflicts before propagating global flags
        // that appeared before the subcommand, e.g. `--json scan --watch`.
        if cli.json
            && matches!(
                cli.command,
                Command::Scan(cli::ScanArgs { watch: true, .. })
                    | Command::Status { watch: true, .. }
            )
        {
            return Err(Self::command().error(
                ErrorKind::ArgumentConflict,
                "the argument '--json' cannot be used with '--watch'",
            ));
        }
        Ok(cli)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse_checked_from(std::env::args_os()).unwrap_or_else(|error| error.exit());
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if !matches!(error, CliError::Interrupted) {
                eprintln!("kestrel: {error}");
            }
            error.exit_code()
        }
    }
}

fn required_polkit_actions(command: &Command) -> &'static [kestrel_api::Action] {
    use kestrel_api::Action;

    match command {
        Command::Status { .. }
        | Command::Scan(cli::ScanArgs { cached: true, .. })
        | Command::Network(Network::List | Network::Show { .. })
        | Command::Hotspot(cli::HotspotArgs { command: None, .. }) => &[],

        Command::On | Command::Off => &[Action::ToggleWireless],

        Command::Scan(cli::ScanArgs { cached: false, .. })
        | Command::Connect(_)
        | Command::Disconnect { .. } => &[Action::Connect],

        Command::Forget { .. }
        | Command::Network(Network::Add(_) | Network::Edit(_) | Network::Delete { .. }) => {
            &[Action::ModifyProfiles]
        }

        Command::Hotspot(cli::HotspotArgs {
            command: Some(HotspotCommand::On(_) | HotspotCommand::Off { .. }),
            ..
        }) => &[Action::Hotspot],
    }
}

async fn run(cli: Cli) -> CliResult<()> {
    let connection = kestrel_api::bus::connect(&cli.bus)
        .await
        .map_err(|e| CliError::runtime(format!("cannot connect to the {} bus: {e}", cli.bus)))?;
    let client = Client::new(connection).await?;
    let mut polkit_guard = polkit::PolkitGuard::default();
    polkit_guard
        .ensure_authorized(
            client.connection(),
            &cli.bus,
            required_polkit_actions(&cli.command),
        )
        .await?;
    let json = cli.json;
    match cli.command {
        Command::Status { device, watch } => {
            status::status(&client, device.as_deref(), json, watch).await
        }
        Command::On => status::set_wireless(&client, true, json).await,
        Command::Off => status::set_wireless(&client, false, json).await,
        Command::Scan(args) => station::scan(&client, &args, json).await,
        Command::Connect(args) => {
            station::connect(&client, &cli.bus, &mut polkit_guard, args, json).await
        }
        Command::Disconnect {
            device,
            no_wait,
            timeout,
        } => station::disconnect(&client, device.device.as_deref(), no_wait, timeout, json).await,
        Command::Forget { network, yes } => network::forget(&client, &network, yes, json).await,
        Command::Network(command) => network::run(&client, command, json).await,
        Command::Hotspot(args) => hotspot::run(&client, args, json).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{EapMode, HotspotSecurityMode, L3Mode, SecurityMode};

    #[test]
    fn parses_connect_with_target_without_target_and_with_device() {
        let implicit = Cli::try_parse_from([
            "kestrel",
            "--bus",
            "session",
            "--json",
            "connect",
            "my-ssid",
            "--secret-stdin",
            "-t",
            "15",
        ])
        .unwrap();
        assert_eq!(implicit.bus, "session");
        assert!(implicit.json);
        match implicit.command {
            Command::Connect(args) => {
                assert_eq!(args.target.as_deref(), Some("my-ssid"));
                assert_eq!(args.device.device, None);
                assert!(args.secret_stdin);
                assert!(!args.no_wait);
                assert_eq!(args.timeout, 15);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let resume = Cli::try_parse_from(["kestrel", "connect", "-d", "wlan1"]).unwrap();
        match resume.command {
            Command::Connect(args) => {
                assert_eq!(args.target, None);
                assert_eq!(args.device.device.as_deref(), Some("wlan1"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn scan_watch_is_interactive_and_refreshes() {
        let cmd = Cli::parse_checked_from(["kestrel", "scan", "-wa"]).unwrap();
        assert!(matches!(
            cmd.command,
            Command::Scan(cli::ScanArgs {
                watch: true,
                all: true,
                ..
            })
        ));
        assert!(Cli::parse_checked_from(["kestrel", "scan", "--cached", "--watch"]).is_err());
    }

    #[test]
    fn watch_rejects_json_on_either_side_of_the_subcommand() {
        for command in ["scan", "status"] {
            for args in [
                ["kestrel", "--json", command, "-w"],
                ["kestrel", command, "--watch", "--json"],
            ] {
                let error = Cli::parse_checked_from(args).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
                assert_eq!(error.exit_code(), 2);
            }
        }
    }

    #[test]
    fn parses_status_watch_and_on_off() {
        let overview = Cli::try_parse_from(["kestrel", "status", "-w"]).unwrap();
        assert!(matches!(
            overview.command,
            Command::Status {
                device: None,
                watch: true
            }
        ));

        let single = Cli::try_parse_from(["kestrel", "status", "wlan0", "--watch"]).unwrap();
        assert!(matches!(
            single.command,
            Command::Status {
                device: Some(ref d),
                watch: true
            } if d == "wlan0"
        ));

        assert!(Cli::try_parse_from(["kestrel", "status", "--json", "--watch"]).is_err());
        assert!(matches!(
            Cli::try_parse_from(["kestrel", "on"]).unwrap().command,
            Command::On
        ));
        assert!(matches!(
            Cli::try_parse_from(["kestrel", "off"]).unwrap().command,
            Command::Off
        ));
    }

    #[test]
    fn parses_hotspot_status_on_and_off() {
        let status = Cli::try_parse_from(["kestrel", "hotspot"]).unwrap();
        assert!(matches!(
            status.command,
            Command::Hotspot(cli::HotspotArgs {
                device: None,
                command: None
            })
        ));

        let status_dev = Cli::try_parse_from(["kestrel", "hotspot", "-d", "wlan0"]).unwrap();
        assert!(matches!(
            status_dev.command,
            Command::Hotspot(cli::HotspotArgs {
                device: Some(ref d),
                command: None
            }) if d == "wlan0"
        ));

        let on = Cli::try_parse_from([
            "kestrel",
            "hotspot",
            "on",
            "my-ap",
            "--security",
            "open",
            "-f",
            "2437",
            "--no-wait",
        ])
        .unwrap();
        match on.command {
            Command::Hotspot(cli::HotspotArgs {
                command: Some(HotspotCommand::On(args)),
                ..
            }) => {
                assert_eq!(args.ssid, "my-ap");
                assert_eq!(args.security, HotspotSecurityMode::Open);
                assert_eq!(args.frequency, Some(2437));
                assert!(args.no_wait);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let off = Cli::try_parse_from(["kestrel", "hotspot", "off", "-d", "wlan0"]).unwrap();
        assert!(matches!(
            off.command,
            Command::Hotspot(cli::HotspotArgs {
                device: Some(ref d),
                command: Some(HotspotCommand::Off {
                    no_wait: false,
                    timeout: 15,
                }),
            }) if d == "wlan0"
        ));
    }

    #[test]
    fn parses_network_add_edit_and_forget() {
        let add = Cli::try_parse_from([
            "kestrel",
            "network",
            "add",
            "CorpNet",
            "--security",
            "wpa-enterprise",
            "--eap",
            "peap",
            "--identity",
            "alice@example.com",
            "--ca-cert",
            "./corp-ca.pem",
            "--l3",
            "dhcp",
            "--no-autoconnect",
        ])
        .unwrap();
        match add.command {
            Command::Network(Network::Add(args)) => {
                assert_eq!(args.ssid, "CorpNet");
                assert_eq!(args.security, SecurityMode::WpaEnterprise);
                assert_eq!(args.eap, Some(EapMode::Peap));
                assert_eq!(args.ca_cert.as_deref(), Some("./corp-ca.pem"));
                assert_eq!(args.l3, Some(L3Mode::Dhcp));
                assert!(args.no_autoconnect);
                let settings = network::settings_from_add_args(&args);
                assert_eq!(common::setting_string(&settings, "ssid"), "CorpNet");
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let forget = Cli::try_parse_from(["kestrel", "forget", "CorpNet", "-y"]).unwrap();
        assert!(matches!(
            forget.command,
            Command::Forget {
                ref network,
                yes: true
            } if network == "CorpNet"
        ));
    }

    #[test]
    fn rejects_removed_legacy_commands() {
        for legacy in [
            vec!["kestrel", "wifi", "scan"],
            vec!["kestrel", "radio", "off"],
            vec!["kestrel", "profile", "list"],
            vec!["kestrel", "certificate", "list"],
            vec!["kestrel", "cert", "list"],
            vec!["kestrel", "p2p", "peer", "list"],
            vec!["kestrel", "agent"],
            vec!["kestrel", "monitor"],
            vec!["kestrel", "completions", "bash"],
            vec!["kestrel", "hotspot", "start", "ap"],
            vec!["kestrel", "hotspot", "stop"],
            vec!["kestrel", "hotspot", "status"],
            vec!["kestrel", "history"],
        ] {
            assert!(
                Cli::try_parse_from(&legacy).is_err(),
                "legacy command should be rejected: {legacy:?}"
            );
        }
    }

    #[test]
    fn polkit_actions_match_command_intent() {
        use kestrel_api::Action;

        let parse = |args: &[&str]| Cli::try_parse_from(args).unwrap().command;
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "status"])),
            &[] as &[Action]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "scan", "--cached"])),
            &[] as &[Action]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "network", "list"])),
            &[] as &[Action]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "hotspot"])),
            &[] as &[Action]
        );

        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "on"])),
            &[Action::ToggleWireless]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "off"])),
            &[Action::ToggleWireless]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "scan"])),
            &[Action::Connect]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "connect"])),
            &[Action::Connect]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "disconnect"])),
            &[Action::Connect]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "forget", "home", "-y"])),
            &[Action::ModifyProfiles]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "hotspot", "on", "ap"])),
            &[Action::Hotspot]
        );
        assert_eq!(
            required_polkit_actions(&parse(&["kestrel", "hotspot", "off"])),
            &[Action::Hotspot]
        );
    }
}

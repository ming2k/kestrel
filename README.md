# Kestrel

Kestrel is a lightweight **control-plane orchestrator** for Linux wireless
networking. It sits between the system's network daemons and whatever wants
to drive them: a desktop shell, a settings panel, a casting service, a CLI.

- It is **not** a network manager. It never assigns addresses, runs DHCP,
  edits routes, or writes resolver configuration. It declares what a link
  should be, and **systemd-networkd** (with systemd-resolved) does it.
- It uses **`wpa_supplicant`** for station connections, Wi-Fi Direct and
  hotspots. The controller owns wireless policy and delegates link operations
  through typed ports.
- It **owns its state**: saved networks, priorities, autoconnect policy,
  and credentials (encrypted at rest with `systemd-creds`).
- It **orchestrates Wi-Fi Direct** end to end: discovery, WPS, GO
  negotiation or an autonomous group, and then L3 by the negotiated role.
  As Group Owner it serves a subnet with a DHCP server; as client it runs a
  DHCP client. On any exit it tears everything down. Groups can be saved and
  reconnected without WPS.
- It **runs a hotspot (SoftAP)** on an AP-capable device and hands the radio
  back to the station when it stops. L3 stays with networkd; there is no
  netlink socket, no NAT code, and no capability.
- It **handles 802.1X**: public certificates are imported into its own
  store, private keys are sealed with `systemd-creds`, and
  `wpa_supplicant` receives them as in-memory blobs.

Status: **v0.0.11.** Station, P2P, SoftAP, and 802.1X paths are implemented,
supervised for production deployment (`WatchdogSec=30s`, fail-fast bus fault
recovery, bounded signal monitors), and tested end to end against the real
systemd-networkd. Real-radio validation is the open gate: see
[docs/dev/guides/hardware-validation.md](docs/dev/guides/hardware-validation.md).

## Layout

| Crate | Role |
|---|---|
| `kestrel-model` | Validated value types: SSIDs, profiles, secrets (zeroized, redacted), P2P types, certificates, enterprise EAP, hotspot, failure codes. No I/O. |
| `kestrel-machines` | Pure sans-IO state machines (station + candidate policy, P2P session, hotspot). No async, no I/O. |
| `kestrel-ports` | Southbound and northbound traits: `WlanProvider`, `P2pProvider`, `ApProvider`, `L3Provider`, `Agent`, `ProfileRepository`, `SecretStore`, `CertStore`, `P2pGroupStore`, `StateStore`. |
| `kestrel-catalog` | Persisted profile, credential, certificate, and persistent P2P group catalog with referential integrity and events. |
| `kestrel-controller` | Live radio controller: drives `kestrel-machines` against ports and catalog, allocates shared L3 subnets, runs per-entity FIFO executors, and sweeps leftovers at start and stop. |
| `kestrel-store` | Profile, certificate, and persistent-group directories (atomic, 0600) and the `systemd-creds` secret store. |
| `kestrel-wlan-wpa` | `wpa_supplicant` adapter (station, P2P, SoftAP, 802.1X blobs; signal-driven), plus a fake for tests. |
| `kestrel-l3-networkd` | systemd-networkd adapter: runtime `.network` units plus `Reload` and `Describe`. |
| `kestrel-api` | `com.hihusky.Kestrel` D-Bus server (ObjectManager, polkit, agents) and typed client. |
| `kestrel-daemon` | `kestrel-daemon`: settings and composition root. |
| `kestrel-cli` | `kestrel`: a task-oriented consumer of the public API. |
| `kestrel-testkit` | In-memory fakes of every port. |
| `kestrel-e2e` | Lab: real `kestrel-daemon`, `kestrel`, and systemd-networkd in an unprivileged namespace. |
| `kestrel-tests` (`tests/`) | Workspace-level CLI, API, and multi-subsystem integration suites. |

## Documentation

Start at the **[Documentation Hub](docs/index.md)**, or jump directly to a section:

- **[Getting Started](docs/tutorials/getting-started.md)**: build Kestrel, verify with the unprivileged e2e lab, install system files, and join your first Wi-Fi network.
- **[How-To Guides](docs/how-to/index.md)**:
  - [Install, Migrate, and Uninstall](docs/how-to/install-and-migrate.md) (systemd, `wpa_supplicant`, NetworkManager migration, `.network.d/` drop-ins, rollback)
  - [Wi-Fi and Network Profiles](docs/how-to/wifi-and-profiles.md) (daily Wi-Fi, priorities, static IP/DNS, unmanaged L3)
  - [802.1X Enterprise Wi-Fi and Certificates](docs/how-to/enterprise-8021x.md) (PEAP, TTLS, EAP-TLS, EAP-PWD, certificate store)
  - [Run a Hotspot (SoftAP)](docs/how-to/hotspot.md)
  - [Wi-Fi Direct (P2P) and Miracast](docs/how-to/p2p-and-miracast.md)
  - [Scripting, Agents, and Polkit](docs/how-to/scripting-and-agents.md)
  - [Troubleshooting](docs/how-to/troubleshooting.md)
- **[Reference](docs/reference/index.md)**: [CLI & Daemon Commands](docs/reference/commands.md), [Configuration & Storage](docs/reference/configuration.md), [Failures, Errors, and Capabilities](docs/reference/failures-and-errors.md), [State Model](docs/reference/state-model.md), and [D-Bus API](docs/reference/dbus-api.md).
- **[Explanation](docs/explanation/index.md)**: [Architecture Overview](docs/explanation/architecture-overview.md), [Ownership & Crash Safety](docs/explanation/ownership-and-crash-safety.md), and [Power & rfkill](docs/explanation/power-and-rfkill.md).
- **[Architecture & ADRs](ARCHITECTURE.md)**: system design and [Architecture Decision Records](docs/adr/README.md).
- **[Contributor Docs](docs/dev/subsystems.md)**: [Subsystem Architecture](docs/dev/subsystems.md), [Build & Run](docs/dev/guides/build-and-run.md), [Testing](docs/dev/guides/testing.md), and [Hardware Validation](docs/dev/guides/hardware-validation.md).

## Build and test

```sh
cargo build
make test                                 # rebuild the CLI and run workspace tests
./crates/kestrel-e2e/run.sh               # end to end against real systemd-networkd
./scripts/check-system-files.sh           # data/ files against real systemd and dbus tools
```

The e2e lab needs `unshare --map-auto` (subordinate IDs for your user),
`nsenter`, `dbus-daemon`, `iproute2`, systemd-networkd with its
`systemd-network` user, and `systemd-creds --user`. It needs no root.

## Install

Build and install the binaries, systemd unit, tmpfiles snippet, D-Bus and
polkit policies, example configuration, and documentation with `Makefile`
(honors `PREFIX` and `DESTDIR`):

```sh
make build
sudo make install
sudo systemd-tmpfiles --create kestrel.conf   # /run/systemd/network
sudo systemd-creds setup                      # credential host key, once
sudo systemctl reload dbus
sudo systemctl enable --now kestrel           # also enables D-Bus activation
```

Prerequisites (see [Install, Migrate, and Uninstall](docs/how-to/install-and-migrate.md) for full details and rollback):
- `kestrel.service` declares `Conflicts=NetworkManager.service connman.service`; disable them before enabling Kestrel.
- `systemd-networkd` and `systemd-resolved` running.
- `wpa_supplicant` with D-Bus control (`wpa_supplicant -u`) and no saved networks.
- Optional administrator `.network.d/` drop-ins for `<link>` go in `/etc/systemd/network/10-kestrel-<link>.network.d/*.conf`.

The unit runs `kestrel-daemon` as root with **no capabilities**, a syscall
allow-list, `AF_UNIX` sockets only, and a read-only system except
`/var/lib/kestrel` and `/run/systemd/network`. `systemd-analyze security`
rates its exposure 1.3. `scripts/check-system-files.sh`
checks the unit, activation, policies and tmpfiles. With a user service
manager it also exercises the daemon under the supported sandbox options.
Verify the packaged [P2P channel policy](docs/adr/0013-p2p-client-channels.md)
on the target radio before deployment.

## Use

Upgrade the daemon and CLI together and restart `kestrel.service` when
a brief interruption is acceptable. The latest CLI uses new methods on
the existing [D-Bus API](docs/reference/dbus-api.md).

```sh
kestrel status
kestrel status wlp0s20f3               # detailed view for one device (supports -w/--watch)
kestrel scan                           # auto-selects the unique wireless device (or -d <iface>)

kestrel scan --watch                   # show cached results, refresh, then follow changes
kestrel scan --cached --all            # inspect every cached AP without a radio scan

# Join a saved network directly. For a new SSID, infer security from
# fresh results, prompt when needed and wait for IP configuration.
kestrel connect home

# Disconnect (disables autoconnect), resume autoconnect, forget, or toggle wireless.
kestrel disconnect
kestrel connect                        # resume autoconnect
kestrel forget home
kestrel off
kestrel on

# Manage saved networks (including static IP/DNS and 802.1X enterprise with auto-imported PEM certs).
kestrel network list
kestrel network show home
kestrel network add CorpWiFi --security wpa-enterprise --eap peap \
    --identity alice@corp.example --ca-cert ./corp-ca.pem --ask-secret

# SoftAP hotspot: station hands over and resumes when turned off.
kestrel hotspot on kestrel-ap
kestrel hotspot
kestrel hotspot off
```

Single-device commands auto-select the unique capable wireless interface; on
multi-radio hosts pass `-d <iface>`, set `KESTREL_DEVICE`, or configure
`[wireless].default_device` in `/etc/kestrel/kestrel.toml`.

State-transition commands (`connect`, `disconnect`, `hotspot on`, `hotspot off`)
wait for the terminal state by default; pass `--no-wait` for asynchronous scripts.
Use `--json` for one-shot commands. Secrets are read from a no-echo prompt
or from stdin (`--secret-stdin`, `--private-key-password-stdin`), never from argv.
Shell completions (`bash`, `zsh`, `fish`) are generated at build time and installed
by `make install`. Wi-Fi Direct / P2P, certificate store management, and interactive
agent registration are exposed on D-Bus (`com.hihusky.Kestrel`) for desktop shells
and casting services.
`kestrel-daemon` logs to stderr: plain lines under systemd (the journal
stamps them), coloured on a terminal. `KESTREL_LOG` sets the filter (default
`info`).

## License

LGPL-2.1-or-later. See [LICENSE](LICENSE).

[Project governance](docs/governance.md)

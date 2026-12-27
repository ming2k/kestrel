# CLI & Daemon Reference

Authoritative command, option, default, constraint, exit-code, and environment-variable reference for `kestrel-daemon` and `kestrel` (see [ADR-0010](../adr/0010-cli-grammar-and-interaction-contract.md)).

---

## 1. `kestrel-daemon`

```text
kestrel-daemon [--config <PATH>] [--bus <BUS>]
```

| Flag | Env Var | Default | Description |
| :--- | :--- | :--- | :--- |
| `--config <PATH>` | `KESTREL_CONFIG` | `/etc/kestrel/kestrel.toml` | Read-only administrator settings file. A missing file uses built-in defaults. |
| `--bus <BUS>` | `KESTREL_BUS` | `system` | D-Bus bus for the API and backends (`system`, `session`, or a D-Bus address such as `unix:path=...`). |

### Logging & Signals

- `KESTREL_LOG` controls the `tracing` filter expression (default `info`, e.g., `KESTREL_LOG=debug` or `KESTREL_LOG=kestrel_controller=debug,info`).
- Logs go to `stderr`. When `JOURNAL_STREAM` is set (under systemd), timestamps and ANSI color codes are omitted; on a terminal, ANSI colors are enabled.
- Handles `SIGTERM` and `SIGINT` by notifying systemd (`STOPPING=1`), stopping the D-Bus server, tearing down active links/sessions/hotspots, and running backend sweeps before exiting `0`.
- Installed at `/usr/libexec/kestrel-daemon` and managed by `kestrel.service`.

---

## 2. `kestrel` (CLI Client)

Shell completions (`bash`, `zsh`, `fish`) are generated automatically at build time (`crates/kestrel-cli/build.rs`) and installed by `make install` into the system completion directories.

### Global Flags, Device Resolution, and Exit Codes

| Flag | Env Var | Default | Description |
| :--- | :--- | :--- | :--- |
| `--bus <BUS>` | `KESTREL_BUS` | `system` | Target D-Bus (`system`, `session`, or a D-Bus address). |
| `--json` | — | `false` | Emit machine-readable JSON output where supported. |
| `--version` / `-V` | — | — | Print version and exit. |
| `--help` / `-h` | — | — | Print help for the command or subcommand. |

#### Device Selection (`-d, --device <IFACE>` / `KESTREL_DEVICE` / `[wireless].default_device`)

All single-device subcommands accept `-d, --device <IFACE>` (defaulting to `KESTREL_DEVICE` when set). When omitted:

1. If exactly one device advertises the required capability (`station` for station commands, `access-point` for `hotspot`), it is selected automatically.
2. If no capable device exists, `kestrel` exits `1` with an error.
3. If two or more capable devices exist and the administrator configured `[wireless].default_device` in `/etc/kestrel/kestrel.toml` (and that interface is present with the required capability), it is selected automatically.
4. Otherwise, `kestrel` refuses to guess and lists the candidate interface names.

#### Output Streams, Secrets, and Exit Codes

- Structured data, tables, and JSON go to `stdout`; prompts, scan progress, empty-list notices, and errors go to `stderr`.
- Secrets, passphrases, and private-key passphrases are never accepted in `argv`; they are read from a no-echo terminal prompt or from the first line of `stdin`.
- Exit codes:
  - `0`: success
  - `1`: runtime, validation, authorization, or D-Bus error (`kestrel: <ErrorName>: <message>` on `stderr`)
  - `2`: CLI argument usage error
  - `124`: wait timeout elapsed
  - `130`: interrupted by `Ctrl-C` while waiting

---

### Core Commands

| Command | Description |
| :--- | :--- |
| `kestrel status [DEVICE] [-w, --watch]` | Overview of wireless state, hardware rfkill, online state, default device, and all devices, or detailed status of one `DEVICE`. `--watch` redraws once per second until `Ctrl-C` and cannot be combined with `--json`. |
| `kestrel scan [-d <IFACE>] [-a, --all] [--cached] [-w, --watch]` | Refresh once, read the cache with `--cached`, or display cached results and follow live changes with `--watch`. Watch refreshes every 30 seconds and conflicts with `--cached` and `--json`. By default the strongest AP for each SSID and compatible security mode is shown. `--all` shows every BSS. |
| `kestrel connect [TARGET] [-d <IFACE>] [OPTIONS]` | Connect to a saved network (by UUID, 8+ char prefix, name, or SSID) or, if no saved network matches, infer security from a successful scan less than 30 seconds old or scan on demand, save it, and connect. Waits for `connected` by default. Omit `TARGET` to resume autoconnect after `disconnect` (supports `--json`). |
| `kestrel disconnect [-d <IFACE>] [--no-wait] [-t, --timeout <15>]` | Disconnect and disable autoconnect (`AutoconnectEnabled = false`) until `kestrel connect`. Waits until idle by default (supports `--json`). |
| `kestrel forget <NETWORK> [-y, --yes]` | Delete a saved network and its sealed secret; disconnects if active. `-y`/`--yes` skips confirmation (supports `--json`). |
| `kestrel on` | Enable wireless networking persistently (`WirelessEnabled = true` in `state.toml`; supports `--json`). |
| `kestrel off` | Disable wireless networking persistently (`WirelessEnabled = false` in `state.toml`; stops station, hotspot, and P2P; supports `--json`). |

#### `connect` Options

| Option | Default / Constraints | Description |
| :--- | :--- | :--- |
| `-d, --device <IFACE>` | Auto / `KESTREL_DEVICE` | Target wireless interface. |
| `--security <MODE>` | Inferred from scan | `open`, `owe`, `wpa-personal`, or `wpa3-personal` (use `network add` for 802.1X enterprise). |
| `--name <NAME>` | — | Human-readable label. |
| `--priority <I32>` | `0` | Autoconnect priority (allows negative integers; higher wins). |
| `--hidden` | `false` | Hidden SSID; requires `--security` for new networks. |
| `--ask-secret` | `false` | Prompt for passphrase even if one is already stored. Conflicts with `--secret-stdin`. |
| `--secret-stdin` | `false` | Read passphrase from first line of `stdin`. |
| `--no-wait` | `false` | Return immediately after the request is accepted instead of waiting for `connected`. |
| `-t, --timeout <SECONDS>` | `30` | Shared time budget for discovery and waiting for `connected`. Time entering credentials is excluded. |

If a new SSID advertises incompatible security modes, check `scan --all`
and specify `--security` explicitly. A rejected credential prompts for a
replacement on a terminal. For scripts, supply `--secret-stdin`.
Connection progress and retry estimates go to the terminal on stderr.
A timeout or Ctrl-C ends the wait. A submitted request can continue.
`connect --no-wait` and `disconnect --no-wait` report `requested` in JSON.
Use `status <DEVICE>` to check the outcome.

---

### `kestrel network`

| Command | Description |
| :--- | :--- |
| `network list` | List saved networks sorted by highest priority first, then SSID (supports `--json`). |
| `network show <NETWORK>` | Show full non-secret details of a saved network by UUID, 8+ char prefix, name, or SSID (supports `--json`). |
| `network add <SSID> --security <MODE> [OPTIONS]` | Create a saved network (`--json` outputs `{"id": "..."}`). |
| `network edit <NETWORK> [OPTIONS]` | Update a saved network. Changing `--security` or `--eap` clears a kept secret. Supports `--clear-<field>` flags (supports `--json`). |
| `network delete <NETWORK> [-y, --yes]` | Delete a saved network and its sealed secret (same as `kestrel forget`; supports `--json`). |

#### General Options (`network add` / `network edit`)

| Option | Commands | Values / Notes |
| :--- | :--- | :--- |
| `<SSID>` / `--ssid <SSID>` | `add` (positional) / `edit` (flag) | 1–32 UTF-8 bytes. |
| `--security <MODE>` | `add` (required) / `edit` | `open`, `owe`, `wpa-personal`, `wpa3-personal`, `wpa-enterprise`, `wpa3-enterprise`. |
| `--name <NAME>` | `add`, `edit` | Optional human-readable label. |
| `--priority <I32>` | `add`, `edit` | Autoconnect priority (allows negative values; higher wins). |
| `--hidden` / `--hidden <BOOL>` | `add` (flag) / `edit` (`true\|false`) | Hidden SSID setting. |
| `--no-autoconnect` / `--autoconnect <BOOL>` | `add` (flag) / `edit` (`true\|false`) | Autoconnect setting (defaults to enabled on `add`). |
| `--bssid <MAC>` / `--clear-bssid` | `add`, `edit` / `edit` | Pin to a specific access point MAC; `--clear-bssid` removes the pin. |

#### L3 / IP Options (`network add` / `network edit`)

| Option | Values / Notes |
| :--- | :--- |
| `--l3 <MODE>` | `dhcp`, `static`, or `unmanaged`. |
| `--ipv6 <MODE>` | `auto` or `disabled` (applies with `--l3 dhcp`). |
| `--address <CIDR>` | Static IPv4/IPv6 CIDR address (repeatable; with `--l3 static`). |
| `--gateway4 <IP>` / `--clear-gateway4` | Static IPv4 default gateway (`--clear-gateway4` on `edit`). |
| `--gateway6 <IP>` / `--clear-gateway6` | Static IPv6 default gateway (`--clear-gateway6` on `edit`). |
| `--dns <IP>` / `--clear-dns` | Static DNS servers (repeatable; `--clear-dns` on `edit`). |
| `--domain <NAME>` / `--clear-domains` | Static DNS search domains (repeatable; `--clear-domains` on `edit`). |

#### 802.1X Enterprise Options (`network add` / `network edit`)

| Option | Values / Notes |
| :--- | :--- |
| `--eap <METHOD>` | `tls`, `peap`, `ttls`, or `pwd`. |
| `--identity <NAME>` | Outer EAP identity (for example `user@realm`). |
| `--anonymous-identity <NAME>` / `--clear-anonymous-identity` | Optional outer identity sent before inner authentication. |
| `--phase2 <METHOD>` / `--clear-phase2` | Inner authentication for PEAP/TTLS: `mschapv2`, `pap`, `chap`, `mschap`, or `gtc`. |
| `--ca-cert <PATH\|CERT>` / `--clear-ca-cert` | Local PEM file path (auto-imported into the daemon certificate store) or already-imported certificate UUID/prefix/name. Mutually exclusive with `--system-ca` on `add`. |
| `--system-ca` / `--system-ca <BOOL>` | Trust the host CA store (pure flag on `add`; explicit `true\|false` on `edit`). |
| `--client-cert <PATH\|CERT>` / `--clear-client-cert` | Local PEM file path (auto-imported) or imported client certificate UUID/prefix/name for EAP-TLS. |
| `--domain-suffix-match <DOMAIN>` / `--clear-domain-suffix-match` | Required RADIUS server certificate domain suffix. |
| `--altsubject-match <PATTERN>` / `--clear-altsubject-match` | Accepted RADIUS `SubjectAltName` patterns (repeatable). |

#### Credentials (`network add` / `network edit`)

| Option | Values / Notes |
| :--- | :--- |
| `--ask-secret` / `--secret-stdin` | Provide passphrase interactively or via `stdin` (mutually exclusive). |
| `--private-key-file <PATH>` | Local PEM private key file for EAP-TLS (max 256 KiB); sent over D-Bus as a sealed secret, never stored in `/var/lib/kestrel/certs/`. |
| `--private-key-password-stdin` | Read encrypted private key's passphrase from first line of `stdin`. Requires `--private-key-file`; conflicts with `--secret-stdin`. |
| `--clear-secret` (`edit` only) | Remove the stored secret bundle. Conflicts with all credential input flags. |

---

### `kestrel hotspot`

| Command | Description |
| :--- | :--- |
| `hotspot [-d <IFACE>]` | Show hotspot status for every AP-capable device (table / JSON array), or detailed status for one device with `-d` (key-value / JSON object). |
| `hotspot on <SSID> [-d <IFACE>] [OPTIONS]` | Turn on a SoftAP hotspot and wait for `active` by default (supports `--json`). |
| `hotspot off [-d <IFACE>] [--no-wait] [-t, --timeout <15>]` | Turn off the hotspot, wait for `stopped` by default, and restore station orchestration (supports `--json`). |

#### `hotspot on` Options

| Option | Default | Description |
| :--- | :--- | :--- |
| `-d, --device <IFACE>` | Auto / `KESTREL_DEVICE` | Target AP-capable wireless interface. |
| `--security <MODE>` | `wpa-personal` | `open`, `wpa-personal` (WPA2-PSK), or `wpa3-personal` (SAE only). |
| `-f, --frequency <MHZ>` | Backend automatic | Operating channel frequency in MHz. |
| `--hidden` | `false` | Do not broadcast the SSID. |
| `--ask-secret` | `false` | Prompt for passphrase interactively (automatic on a TTY when security is not `open`). Conflicts with `--secret-stdin`. |
| `--secret-stdin` | `false` | Read passphrase from first line of `stdin` (required in non-interactive scripts when security is not `open`). |
| `--no-wait` | `false` | Return immediately after `Start` is accepted instead of waiting for `active`. |
| `-t, --timeout <SECONDS>` | `30` | Seconds to wait for `active` when `--no-wait` is not set. |

`hotspot --json` objects contain: `device`, `state`, `ssid`, `security`, `frequency`, `gateway`, `leases`, `connected_clients`, `failure`, and `failure_detail`.

---

## 3. D-Bus-Only Control-Plane Capabilities

The following capabilities live in `kestrel-daemon` and `com.hihusky.Kestrel` for desktop shells, casting services, and system diagnostics rather than the human CLI (see [D-Bus API Reference](dbus-api.md)):

- **Wi-Fi Direct / P2P & Miracast**: `com.hihusky.Kestrel.P2P`, `com.hihusky.Kestrel.Session`, `com.hihusky.Kestrel.P2pGroup`.
- **Certificate Store Lifecycle**: `Manager.ImportCertificate` / `com.hihusky.Kestrel.Certificate` (auto-imported by `kestrel network add/edit` when given PEM file paths).
- **Interactive D-Bus Agents**: `Manager.RegisterAgent` / `com.hihusky.Kestrel.Agent`.
- **Event & Log Monitoring**: use `journalctl -u kestrel -f` for daemon logs or `busctl monitor com.hihusky.Kestrel` for raw D-Bus signals.

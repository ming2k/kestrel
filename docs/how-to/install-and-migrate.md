# Install, Migrate, and Uninstall

This guide covers installing Kestrel onto a Linux system, preparing `systemd-networkd` and an L2 wireless daemon (`wpa_supplicant`), migrating off NetworkManager or ConnMan, customizing networkd drop-ins, and uninstalling cleanly.

---

## 1. System Requirements

| Component | Requirement | Notes |
| :--- | :--- | :--- |
| **Rust toolchain** | 1.89+ (Edition 2024) | Build-time only. The repository pins the development toolchain in `rust-toolchain.toml`. |
| **systemd / networkd** | `systemd-networkd`, `systemd-resolved`, `systemd-creds` | `DHCPServer.PersistLeases=runtime` requires systemd ≥ 257 (older versions ignore the key). Hotspot NAT masquerading (`IPMasquerade=ipv4`) on systemd 256+ also requires uplink forwarding. |
| **D-Bus & polkit** | `dbus`, `polkit` | System bus runs `com.hihusky.Kestrel`; polkit authorizes mutating calls. |
| **L2 wireless daemon** | `wpa_supplicant` (D-Bus `-u`) | Exclusive control of wireless interfaces is required. |

---

## 2. Build and Install

Build and install all binaries, system units, D-Bus/polkit policies, configuration templates, and documentation using the `Makefile`:

```sh
make build
sudo make install
```

For distro packaging or staged installs, `Makefile` honors `PREFIX` (default `/usr`) and `DESTDIR`:

```sh
make install PREFIX=/usr DESTDIR=/tmp/kestrel-stage
```

### Installed Files

| Source | Destination | Purpose |
| :--- | :--- | :--- |
| `target/release/kestrel` | `/usr/bin/kestrel` | CLI client |
| `target/release/kestrel-daemon` | `/usr/libexec/kestrel-daemon` | Orchestrator daemon |
| `data/wpa-client.conf` | `/usr/share/kestrel/wpa-client.conf` | Read-only client channel policy for new supplicant interfaces |
| `data/kestrel.service` | `/usr/lib/systemd/system/kestrel.service` | Hardened systemd unit (`Type=notify`, D-Bus alias) |
| `data/kestrel.tmpfiles.conf` | `/usr/lib/tmpfiles.d/kestrel.conf` | Creates `/run/systemd/network` at boot |
| `data/com.hihusky.Kestrel.conf` | `/usr/share/dbus-1/system.d/com.hihusky.Kestrel.conf` | D-Bus system bus policy |
| `data/com.hihusky.Kestrel.service` | `/usr/share/dbus-1/system-services/com.hihusky.Kestrel.service` | D-Bus activation descriptor |
| `data/com.hihusky.kestrel.policy` | `/usr/share/polkit-1/actions/com.hihusky.kestrel.policy` | Polkit authorization defaults |
| `config.example.toml` | `/etc/kestrel/kestrel.toml.example` | Administrator configuration template |
| `target/completions/{kestrel.bash,_kestrel,kestrel.fish}` (generated at build time by `build.rs`) | `/usr/share/bash-completion/completions/kestrel`, `/usr/share/zsh/site-functions/_kestrel`, `/usr/share/fish/vendor_completions.d/kestrel.fish` | Shell completion scripts |
| `LICENSE`, `README.md`, `ARCHITECTURE.md`, `docs/` | `/usr/share/doc/kestrel/` | Installed documentation |

---

## 3. Initialize Runtime Directories and Credential Key

Run once after installation:

```sh
sudo systemd-tmpfiles --create kestrel.conf
sudo systemd-creds setup
```

- `systemd-tmpfiles --create kestrel.conf` ensures `/run/systemd/network` exists before `kestrel-daemon` starts (`kestrel.service` runs under `ProtectSystem=strict` and cannot create the directory itself).
- `systemd-creds setup` initializes `/var/lib/systemd/credential.secret` (or binds to TPM2 where available) so Kestrel can seal Wi-Fi passphrases, 802.1X private keys, and persistent P2P PSKs at rest.

---

## 4. Configure wpa_supplicant

Kestrel connects to `fi.w1.wpa_supplicant1` on the system bus. The service
requests `wpa_supplicant.service` at startup and can attach when the bus name
appears later. Check [wireless capabilities](../reference/failures-and-errors.md#4-backend-capability-matrix)
for driver requirements.

When supplicant starts without interfaces, Kestrel passes `$PREFIX/share/kestrel/wpa-client.conf` to `CreateInterface`. This enables consideration of client-only P2P channels. Existing interfaces retain their settings across Kestrel restarts. A missing file uses provider defaults. If supplicant returns `UnknownError`, Kestrel logs a warning and retries once without the file.

Run the stock D-Bus service with no saved networks for managed interfaces.

```sh
sudo systemctl enable --now wpa_supplicant
```

For a custom service, use `wpa_supplicant -u -i <iface> -c /dev/null` or
an empty configuration without `network={...}` blocks. Kestrel tags every
network it creates with `id_str="kestrel"`.

### Wi-Fi Direct across sleep

For dedicated P2P Devices, arrange for the host to send the supplicant's
global `SUSPEND` and `RESUME` commands around each sleep operation.
The Wright package supplies this integration. Keep a single sender.
The standard D-Bus API still handles all wireless operations by Kestrel.

On Wright, inspect the effective units and check the live socket as root.

```sh
systemctl cat wpa_supplicant.service systemd-suspend.service
sudo stat -c '%U %a %n' /run/wpa-supplicant-private /run/wpa-supplicant-private/global
sudo wpa_cli -g /run/wpa-supplicant-private/global ping
```

Expect root ownership, mode 700 on both paths, and `PONG`. A package
upgrade reloads unit files but an existing process keeps its old arguments.
Activate the new service at a planned reboot. Check custom service
overrides for a missing `-g` argument. Keep the global control path
private even when other tools use per-interface control sockets.
For other hosts, see [ADR 0017](../adr/0017-supplicant-sleep-notifications.md)
and the [post-wake checks](p2p-and-miracast.md#2-discover-peers-and-advertise-wfd-subelements).

---

## 5. Migrate From NetworkManager or ConnMan

`kestrel.service` declares `Conflicts=NetworkManager.service connman.service` because wireless interfaces cannot be safely managed by two control planes at once.

Perform these steps from a local console or an independent wired connection:

1. Check whether existing `.network` files in `/etc/systemd/network/` match your wireless interface with a lexical prefix lower than `10-` (for example `05-wireless.network`). Rename or remove conflicting rules so Kestrel's runtime unit `10-kestrel-<link>.network` takes precedence.
2. Disable the old network manager:

   ```sh
   sudo systemctl disable --now NetworkManager
   # or, if using ConnMan:
   # sudo systemctl disable --now connman
   ```

3. Enable `systemd-networkd` and `systemd-resolved` (and confirm `/etc/resolv.conf` points to `systemd-resolved`, typically `/run/systemd/resolve/stub-resolv.conf`):

   ```sh
   sudo systemctl enable --now systemd-networkd systemd-resolved
   ```

   If your machine also has a wired Ethernet interface previously managed by NetworkManager, ensure you have a `.network` file for it in `/etc/systemd/network/` (for example `20-wired.network` matching `[Match] Name=en*` with `[Network] DHCP=yes`).

4. Reload D-Bus and start Kestrel:

   ```sh
   sudo systemctl reload dbus
   sudo systemctl enable --now kestrel
   ```

5. Confirm Kestrel is active and healthy:

   ```sh
   systemctl status kestrel
   kestrel status
   ```

---

## 6. Administrator `.network.d/` Drop-Ins

Kestrel writes runtime units to `/run/systemd/network/10-kestrel-<link>.network`. To layer custom `systemd-networkd` directives (such as `RoutingPolicyRule`, `RouteMetric`, or `IPv4Forwarding`) alongside Kestrel's generated unit without modifying Kestrel, create a drop-in directory:

```text
/etc/systemd/network/10-kestrel-<link>.network.d/*.conf
```

For example, to adjust the DHCP route metric on `wlp0s20f3`:

```ini
# /etc/systemd/network/10-kestrel-wlp0s20f3.network.d/metric.conf
[DHCPv4]
RouteMetric=200
```

---

## 7. Security Sandbox

`kestrel.service` runs `kestrel-daemon` as root with:

- Empty capability sets (`CapabilityBoundingSet=`, `AmbientCapabilities=`)
- `NoNewPrivileges=yes` and `UMask=0077`
- `ProtectSystem=strict`, writable only on `/var/lib/kestrel` (`StateDirectory=kestrel`) and `/run/systemd/network`
- `DevicePolicy=closed` with only `/dev/tpmrm0 rw` allowed (for TPM2-backed `systemd-creds`)
- `RestrictAddressFamilies=AF_UNIX` and `IPAddressDeny=any`
- `@system-service` syscall allow-list excluding `@privileged` and `@resources`

Because `kestrel.service` also installs `Alias=dbus-com.hihusky.Kestrel.service`, D-Bus activation can start the daemon on demand once enabled.

---

## 8. Uninstall and Roll Back

1. Stop and disable Kestrel (this gracefully disconnects active links and removes all `10-kestrel-*` runtime units):

   ```sh
   sudo systemctl disable --now kestrel
   ```

2. Remove installed binaries, unit files, policies, and docs from the source tree:

   ```sh
   sudo make uninstall
   sudo systemctl daemon-reload
   sudo systemctl reload dbus
   ```

3. Re-enable your previous network manager if desired:

   ```sh
   sudo systemctl enable --now NetworkManager
   ```

4. Optionally remove persistent Kestrel configuration and state:

   ```sh
   sudo rm -rf /etc/kestrel /var/lib/kestrel
   ```

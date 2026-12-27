# Wi-Fi and Network Profiles

This guide covers everyday wireless station tasks: inspecting devices, scanning, connecting to new or saved networks, managing profiles, configuring L3 addressing and DNS, controlling autoconnect, and rotating passphrases.

For 802.1X / WPA-Enterprise profiles and certificates, see [802.1X Enterprise Wi-Fi and Certificates](enterprise-8021x.md).

> On hosts with a single wireless adapter, `kestrel` selects it automatically. On multi-radio hosts, pass `-d <iface>`, export `KESTREL_DEVICE=<iface>`, or configure `[wireless].default_device` in `/etc/kestrel/kestrel.toml`.

---

## 1. Inspect Devices and Scan

Show an overview of every wireless device, or detailed status for a single device (both support `-w` / `--watch` to refresh once per second):

```sh
kestrel status
kestrel status -w
kestrel status wlp0s20f3
kestrel status wlp0s20f3 -w
```

Use `--watch` for a quick first look. It shows cached results, starts a full scan and follows changes until Ctrl-C. Use `--cached` to skip radio activity. A plain scan waits for fresh results. Add `--all` to see individual access points within each SSID and security group.

```sh
kestrel scan
kestrel scan --watch
kestrel scan --cached --all
```

---

## 2. Connect to a Wi-Fi Network

`kestrel connect <target>` handles both saved networks and new SSIDs:

- If `<target>` matches a unique saved network (by UUID, 8+ character prefix, name, or SSID), Kestrel connects to it directly.
- Otherwise, Kestrel treats `<target>` as a new SSID, uses recent results or scans to infer the security mode, prompts for a passphrase (without echoing it), saves the network, connects, and waits up to 30 seconds for `connected`:

```sh
kestrel connect "HomeWiFi"
```

If security modes conflict, inspect `kestrel scan --all` and choose the expected `--security` explicitly. After a password rejection, try `kestrel connect "HomeWiFi" --ask-secret`.

Progress shows association, IP configuration and any retry. The default 30 seconds covers discovery and the connection wait, excluding password entry. A timeout or Ctrl-C can leave a submitted join running. Check `kestrel status` or use `kestrel disconnect` to stop it.

### Connection options

- **Hidden network**: pass `--hidden` and specify `--security` explicitly (`open`, `owe`, `wpa-personal`, or `wpa3-personal`):

  ```sh
  kestrel connect "HiddenNet" --hidden --security wpa3-personal
  ```

- **Custom label and priority**:

  ```sh
  kestrel connect "HomeWiFi" --name "Home 5GHz" --priority 50
  ```

- **Return immediately without waiting for IP**:

  ```sh
  kestrel connect "HomeWiFi" --no-wait
  ```

- **Force a new passphrase prompt** (even if a secret is already stored):

  ```sh
  kestrel connect "HomeWiFi" --ask-secret
  ```

> `wpa3-personal` enforces SAE-only authentication and never downgrades to WPA2. Use `wpa-personal` for WPA2 or WPA2/WPA3 transition networks.

---

## 3. Disconnect, Resume Autoconnect, and Wireless Toggle

Disconnect from the current network and wait until the device is idle. Disconnecting also disables autoconnect (`AutoconnectEnabled = false`) so the radio does not immediately reconnect:

```sh
kestrel disconnect
```

Resume autoconnect on a device by calling `kestrel connect` without a target:

```sh
kestrel connect
```

Toggle the global software wireless switch across all devices (persisted in `/var/lib/kestrel/state.toml` across restarts and reboots; check current state with `kestrel status`):

```sh
kestrel off
kestrel on
```

Connection outcomes are logged structurally to the systemd journal (`journalctl -u kestrel`).

---

## 4. Create and Inspect Saved Networks Offline

Saved networks live under `/var/lib/kestrel/profiles/<uuid>.toml`, with secrets encrypted separately under `/var/lib/kestrel/secrets/<uuid>.cred`.

List all saved networks (sorted by priority, highest first) and inspect one:

```sh
kestrel network list
kestrel network show "HomeWiFi"
```

Create a saved network without immediately connecting:

```sh
kestrel network add "OfficeGuest" \
  --security wpa-personal \
  --priority 10 \
  --ask-secret
```

Provide a passphrase non-interactively via stdin (secrets are never passed in `argv`):

```sh
printf '%s\n' "$PASSPHRASE" | kestrel network add "OfficeGuest" \
  --security wpa-personal \
  --secret-stdin
```

Pin a saved network to a specific access point BSSID (and unpin later with `--clear-bssid`):

```sh
kestrel network edit "OfficeGuest" --bssid aa:bb:cc:dd:ee:ff
kestrel network edit "OfficeGuest" --clear-bssid
```

---

## 5. Configure Autoconnect Priority

Higher integer `--priority` values are preferred during autoconnect (negative values are accepted). Tie-breaking prefers visible over hidden networks, stronger security, stronger signal, and more recently connected networks:

```sh
kestrel network edit "HomeWiFi" --priority 100 --autoconnect true
kestrel network edit "CoffeeShop" --priority -10 --autoconnect false
```

When creating a network with `network add`, pass `--no-autoconnect` to disable automatic connections from the start.

---

## 6. Configure L3 Addressing, IPv6, and DNS

Kestrel passes each saved network's L3 policy to `systemd-networkd` through a runtime `.network` unit.

### Static IPv4/IPv6 and Custom DNS

```sh
kestrel network edit "HomeWiFi" \
  --l3 static \
  --address 192.168.10.50/24 \
  --gateway4 192.168.10.1 \
  --dns 1.1.1.1 \
  --dns 9.9.9.9 \
  --domain home.arpa
```

Repeat `--address`, `--dns`, or `--domain` for multiple values. Clear configured static gateways, DNS servers, or search domains with `--clear-gateway4`, `--clear-gateway6`, `--clear-dns`, or `--clear-domains`.

### DHCP (Default) and IPv6 Control

Switch back to DHCP with automatic IPv6, or disable IPv6 on a DHCP network:

```sh
kestrel network edit "HomeWiFi" --l3 dhcp --ipv6 auto
kestrel network edit "HomeWiFi" --l3 dhcp --ipv6 disabled
```

### Unmanaged L3 (Administrator-Owned `.network` Unit)

To let Kestrel handle only L2 Wi-Fi association while your own static `/etc/systemd/network/*.network` unit manages L3:

```sh
kestrel network edit "LabNet" --l3 unmanaged
```

With `--l3 unmanaged`, Kestrel installs no runtime `.network` unit for that connection.

---

## 7. Update, Clear, or Forget Saved Networks

Replace or clear a stored passphrase:

```sh
kestrel network edit "HomeWiFi" --ask-secret
kestrel network edit "HomeWiFi" --clear-secret
```

Note that changing a network's `--security` mode automatically clears any kept secret so stale credentials are never reused across security types.

Forget a saved network (disconnects it if active, removes the profile file and its sealed `.cred` file):

```sh
kestrel forget "HomeWiFi"
# Non-interactive equivalent:
kestrel forget "HomeWiFi" -y
```

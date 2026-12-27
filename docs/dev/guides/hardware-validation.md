# Hardware validation

The automated suites prove the orchestration logic (unit and property
tests), the adapters (fake `wpa_supplicant` on a private bus), and the
whole stack against the **real systemd-networkd** (the e2e lab). They cannot
prove driver behaviour. This gate is run by a person with real hardware, and
its evidence is kept.

## Preconditions

- A spare wireless NIC, reached over a console or another interface: the
  test takes it over.
- `systemd-networkd` and `systemd-resolved` running. No other `.network`
  unit matching the test interface with a lower number than `10-`.
- `wpa_supplicant` started with D-Bus control and **no saved networks** for
  the interface (the stock `wpa_supplicant.service` running `wpa_supplicant -u`,
  or `wpa_supplicant -u -i wlp0s20f3 -c /dev/null`).
- Kestrel's system files installed as described in the README's *Install*
  section (D-Bus policy, polkit actions, tmpfiles), and the credential host
  key created with `systemd-creds setup`. `kestrel.service` must **not**
  be running: the script starts its own instance with temporary storage.
  It runs `kestrel` as root, which polkit always authorizes. To test the
  polkit prompts themselves, use `kestrel` as a normal user against an
  installed `kestrel.service` (rows S1 and P4 are good candidates).
- Test APs: WPA2-PSK, WPA2/WPA3 transition, WPA3-SAE only, open, OWE, and a
  hidden SSID. For P2P: an Android phone (Wi-Fi Direct settings) and, if
  available, a Miracast sink.

## One-command smoke test

```sh
KESTREL_HW_PSK='…' ./scripts/hardware-validation.sh \
    --interface wlp0s20f3 --ssid lab-wpa2 --security wpa-personal --yes
```

It builds release binaries, stops NetworkManager, and starts `kestrel-daemon` with
temporary storage. It then adds the profile, waits for autoconnect, and
records `networkctl status`. Next it checks that disconnect removes the unit
and that a graceful stop leaves nothing behind. Last, it restores
NetworkManager. Logs and evidence go to `hw-artifacts-<time>/`.

For virtual kernel-radio validation (two `mac80211_hwsim` radios driving a SoftAP
hotspot, station association, and DHCP without physical hardware):

```sh
./scripts/hwsim-validation.sh
```

## Manual matrix

Record the result, `kestrel --json status`, `networkctl status <if>`, and
the daemon log excerpt for each row.

### Station

| # | Case | Expected |
|---|------|----------|
| S1 | WPA2-PSK, DHCP | `connected`; address from the AP; DNS visible in `resolvectl status <if>` |
| S2 | Transition AP with a `wpa3-personal` profile | Associates with SAE (`wpa_cli status` shows `key_mgmt=SAE`) |
| S3 | WPA2-only AP with a `wpa3-personal` profile | Never associates (no downgrade); profile stays eligible, no PSK attempt |
| S4 | Wrong passphrase | `last_failure = auth-failed`; agent prompted once; no retry loop |
| S5 | Hidden SSID (`--hidden`) | Connects without the SSID in the scan |
| S6 | Static profile (`--l3 static --address … --gateway4 …`) | networkd applies exactly the given values |
| S7 | `--l3 unmanaged` with an admin `.network` file | Kestrel associates and installs no unit |
| S8 | Two profiles, different priorities, both in range | Higher priority wins initially. An untried visible alternative gets a turn after a transient failure |
| S9 | Roam between two APs with the same SSID | Stays `connected` or briefly `reconnecting`; no L3 rebind |
| S10 | AP powered off for 30 s | `reconnecting`, then `waiting`, then reconnects when the AP returns |
| S11 | Suspend/resume | Reconnects after resume; no duplicate units or network blocks |
| S12 | `rfkill block wifi`, then unblock | Device disappears or goes idle cleanly; returns after unblock |
| S13 | `kill -9 kestrel-daemon` while connected, then restart | Log shows the sweep; one unit and one network block afterwards |
| S14 | `kestrel off`, then `kestrel on` | Everything released, then reconnects |
| S15 | `kestrel connect <ssid>` (new network) | Network saved/updated, connection reaches `connected`, `kestrel status <if>` shows SSID/address, journal logs `station connected` |
| S16 | `kestrel disconnect`, then `kestrel connect` | Disconnect holds autoconnect; bare `kestrel connect` resumes autoconnect |
| S17 | `kestrel forget <ssid> -y` | Disconnects if active, removes the saved network and its secret, journal logs `station disconnected` |
| S18 | Wake on same channel, then on a different channel | Probe hit joins directly. A miss leads to full discovery. Check frequency, signal and address after both. |
| S19 | `scan --watch` during wake and while editing profiles | Cached rows appear first if available. A full refresh completes even for empty or unchanged results. Edits update saved markers. |
| S20 | Two APs advertise the same SSID with open and personal security | Both choices remain visible. First join requires an explicit security choice. |
| S21 | Slow first automatic association, then repeat with explicit join and 802.1X | Automatic join can move to a fresh alternative after 12 seconds. Explicit and enterprise joins retain their deadlines. |
| S22 | Correct a rejected password during an outstanding association | Late failure of the old attempt leaves the replacement credentials usable. No retry loop or duplicate network blocks. |
| S23 | Disconnect and reconnect a DHCP profile, then switch to static and back | Verify the right unit, address and DNS each time. Check for repeated reconfiguration and stale addresses. |

### Measuring station latency

Use the same adapter, firmware, AP, security, DHCP server and power policy for
the baseline and candidate. Run at least 20 trials per condition and alternate
their order. Separate cold start, cached display, wake with a channel hit,
wake after an AP channel change, explicit join, and hidden SSID. Record
timeouts, retries and failures separately from median and p95 success times.

Enable `KESTREL_LOG=info,kestrel_controller=debug` for the test daemon.
Correlate scan queue, response, stage durations and networkd events by device
and monotonic journal time. Report first visible rows, full refresh, association,
IP readiness and end-to-end time separately. Verify no extra background scans
when held or cooling down. Redact network names and addresses in shared logs.

### Wi-Fi Direct (via D-Bus `com.hihusky.Kestrel.P2P`)

| # | Case | Expected |
|---|------|----------|
| P1 | `P2P.Find(30)` with the phone discoverable | Phone listed in `P2P.GetPeers()` with its name and device type |
| P2 | `P2P.Connect(mac, "pbc", "", 15, false)`, accept on the phone | Role `group-owner`; `192.168.49.1/24` on `p2p-*`; phone gets a lease; `PeerIp` set |
| P3 | `P2P.Connect(mac, "pbc", "", 0, false)` | Role `client`; address from the phone; `PeerIp` is the phone's |
| P4 | Phone-initiated connection with a registered `com.hihusky.Kestrel.Agent` | Agent `AuthorizePeer` prompt; accepting creates an incoming session |
| P5 | PIN display (`wps_method = "display"`) | PIN delivered via `Agent.DisplayPin` only; phone accepts it |
| P6 | Phone disconnects | Session closes with `peer-disconnected`; unit removed; group gone |
| P7 | Reject on the phone / time out | Session closes with `negotiation-failed` or `timeout`; nothing left |
| P8 | Station connected **and** P2P group active | Both work; tearing one down leaves the other intact |
| P9 | Miracast sink (`P2P.SetWfdSubelements(bytes)`) | Session `ready`; `PeerIp` usable by a casting client |
| P10 | `P2P.StartGroup(2412, false)`, then join from the phone | Role `group-owner`, `Autonomous=true`, `Peer` empty, `192.168.49.1/24`; phone gets a lease; `Close()` removes the group |
| P11 | `P2P.Connect(..., persistent=true)`, close, then `P2P.ConnectPersistent(group, mac, 0)` | Group saved with a sealed PSK; reconnect becomes `ready` without any WPS prompt |
| P12 | `P2pGroup.Delete()` while the group is closed | Group and its `.cred` file are gone; `secrets/` keeps no orphan |

### Hotspot (SoftAP)

| # | Case | Expected |
|---|------|----------|
| H1 | `kestrel hotspot on kestrel-ap --secret-stdin` with a WPA2 client | State `active`; gateway `/24`; client gets a lease from networkd; `connected_clients` lists it; uplink `ping` works through the masquerade |
| H2 | `kestrel hotspot` during H1 | `leases` and `connected_clients` match `networkctl`/the client |
| H3 | `kestrel hotspot off` | State `stopped`; the station reconnects to its saved network; no `10-kestrel-*` unit for the AP link remains |
| H4 | Hotspot while a saved network autoconnects | The station goes `disabled`, autoconnect stays held, and the station returns after `hotspot off` |
| H5 | `kestrel hotspot on kestrel-ap --security open` and `--security wpa3-personal` | Open mode works with AP support. WPA3 requires SAE in AP mode. |
| H6 | Kill the daemon during an active hotspot, then start it | Sweep removes the AP network block and the station reconnects |

### 802.1X / WPA-Enterprise

| # | Case | Expected |
|---|------|----------|
| E1 | `kestrel network add corp-wifi --security wpa-enterprise --eap peap --identity … --phase2 mschapv2 --ca-cert ./corp-ca.pem --ask-secret` | CA PEM auto-imported; `connected`; RADIUS accepts; `resolvectl` shows the served address |
| E2 | D-Bus `Certificate.Delete` while the network exists | Fails with `Busy`; succeeds once the network is forgotten |
| E3 | Network setting both `--ca-cert` and `--system-ca` | Rejected at CLI / validation; `wpa_supplicant` never sees a half-configured server-verification policy |
| E4 | `kestrel network add corp-wifi --security wpa3-enterprise --eap tls --identity … --ca-cert ./corp-ca.pem --client-cert ./alice.pem --private-key-file ./alice.key` | `connected`; `wpa_cli` shows the TLS method; no key material appears in `/var/lib/kestrel` or in `journalctl -u kestrel` |
| E5 | `wpa3-enterprise` profile against a WPA2-Enterprise-only AP | Never associates (no downgrade); failure logged to journal |
| E7 | Host key reset (`systemd-creds setup` forced) with an EAP-TLS profile | Credential quarantined as `*.cred.invalid`; profile reports `secrets-required`; the agent supplies a fresh key |

## Pass/fail rules

- Every row's expected outcome holds.
- After every row: `ls /run/systemd/network/10-kestrel-*` lists only
  bindings for live connections, and `wpa_cli list_networks` shows only
  `id_str=kestrel` blocks for live connections.
- No secret appears in any log, in `kestrel --json` output, or in
  `/var/lib/kestrel/profiles`, `/var/lib/kestrel/certs`, or
  `/var/lib/kestrel/p2p-groups`.
- After the P2P and hotspot rows: `kestrel hotspot` and D-Bus `Session` objects
  show nothing left active, and no `kestrel-*`
  blobs remain in `wpa_supplicant` (`wpa_cli` has no `blob://kestrel-*`).

## Known limitations to record

- A hotspot and a Wi-Fi Direct session cannot share one device: the second
  request fails with `Busy` until the first is torn down.
- With some drivers and older `wpa_supplicant`, a wrong SAE password does
  not raise `PskMismatch`. It then surfaces as an association timeout, not
  `auth-failed`. Record the version if seen.
- `DHCPServer.PersistLeases=runtime` needs systemd ≥ 257. On older versions
  the key is ignored, and the GO's DHCP server may wait for persistent
  storage.

## Wi-Fi Direct client channels (ADR 0013)

1. Deploy the matching daemon and `/usr/share/kestrel/wpa-client.conf`
   (default prefix). Schedule a maintenance window for a fresh boot.
   Check that Kestrel creates the station interface. A pre-created
   supplicant interface retains its own configuration across daemon restarts.
2. Associate the station with a non-DFS 5 GHz AP. Record `iw dev`,
   `iw phy` channel restrictions and the station link before casting.
3. With permission to share the test content, connect the sink. Compare
   `journalctl -b -u kestrel.service` with `iw dev` and
   `iw dev <group-interface> link` during playback. Record group role,
   actual frequency and station continuity. A 5180 MHz station alone
   provides no evidence of a 5 GHz group.
4. Repeat against a 2.4 GHz peer. Verify at most one frequency fallback,
   no retry on authorization failure, and group cleanup on disconnect.
   Keep content, duration, timing and video rate constant across trials.

## Wi-Fi Direct discovery after suspend (ADR 0014)

1. On a test host, check the [supplicant sleep integration](../../how-to/install-and-migrate.md#wi-fi-direct-across-sleep)
   and confirm a known receiver is visible. Record station association,
   WoWLAN settings, service PIDs and the P2P Device identifier from
   `iw dev`. Use a local console. The station can disconnect during sleep.
2. Record `iw event -t`. Start discovery, confirm a scan and a fresh peer
   on this device, then suspend during discovery. After wake, verify that
   Kestrel cleared the old finding flag and peers. Wait for normal station
   association. Do not manually start the P2P Device or restart a service.
3. For the Wright integration, inspect the journal of the sleep service
   used. For suspend, run `journalctl -b -u systemd-suspend.service`.
   Check for exactly one `wpa_supplicant acknowledged suspend` before
   sleep and one `wpa_supplicant acknowledged resume` afterwards.
   Missing acknowledgements, timeouts or unexpected duplicates fail the
   notification check. Inspect the effective units and socket permissions.
4. Request fresh discovery. Require scan start and completion on the P2P
   Device, plus a new peer event from the known receiver. Check service
   PIDs and station continuity during discovery. Repeat the cycle twice.
   Test the other supported sleep modes separately.
5. If acknowledgements succeed but no scan occurs, preserve the journal
   and driver events. On an idle test radio, a single passive scan on an
   allowed channel can distinguish `ENETDOWN` from an empty result.
   Substitute the current device ID and legal frequency in MHz.

   ```sh
   sudo iw wdev "$WDEV" scan trigger freq "$FREQ" passive
   ```

A successful trigger only means the kernel accepted the scan. A successful
control reply, a working station or an empty peer list cannot prove P2P
recovery. See [ADR 0017](../../adr/0017-supplicant-sleep-notifications.md).

## Lifecycle recovery matrix

Use a spare radio and an isolated test host for disruptive cases. Record
the device identity, backend version, requests, actual link state, emitted
events and owned networkd units before and after each step. Never record
passphrases, sealed credentials or PINs.

| Scenario | Expected evidence |
|---|---|
| Repeated suspend and wake with an unanswered pairing prompt | A late approval opens no session. A new request can be authorized. Discovery sees the waiting peer again. |
| Replace the agent during a credential prompt | The old answer changes no credential. A fresh prompt allows connection. |
| Remove a device during association, then reuse the name | The old deadline cannot tear down the replacement. |
| Stop a hotspot twice, restart promptly, then reconnect as a station | Only the new AP owns its gateway and clients. Idle stop leaves the station connected. |
| Close one P2P session and immediately request another | Teardown runs before the next negotiation. Check group interfaces and subnet ownership after both close. |
| Restore write access after an injected settings failure | Repeating the toggle persists it without a second live transition. Check the setting after restart. |
| Repair a changed unit and repeat cleanup after networkd returns | An equal healthy bind avoids another reload. The repaired unit matches the requested intent. A failed reload is retried even if the file is already gone. |

Run the isolated tests before hardware trials. The workspace tests use
private service doubles for fault injection and do not establish radio
firmware behavior or receiver playback quality.

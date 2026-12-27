# Wi-Fi Direct (P2P) and Miracast

Kestrel orchestrates Wi-Fi Direct (P2P) end to end over D-Bus: peer discovery, WPS provisioning, Group Owner (GO) negotiation or autonomous GO creation, persistent groups for WPS-free reconnection, and role-appropriate L3 configuration via `systemd-networkd`.

> **Interface boundary:** Wi-Fi Direct / Miracast is a D-Bus control-plane API (`com.hihusky.Kestrel.P2P`, `com.hihusky.Kestrel.Session`, `com.hihusky.Kestrel.P2pGroup`) intended for desktop shells and casting services rather than the human `kestrel` CLI. See [D-Bus API Reference](../reference/dbus-api.md) for the complete wire contract.
>
> **Backend requirement:** Wi-Fi Direct requires the **`wpa_supplicant`** backend on a P2P-capable adapter (`p2p` in `Device.Capabilities`). A P2P session and a SoftAP hotspot cannot run concurrently on the same device (`Busy`).

---

## 1. Agent for Incoming Requests and PIN Display

If a peer initiates a connection to you, or if a consumer connects using WPS `display` (showing a generated PIN), register an agent via `Manager.RegisterAgent(path)` implementing `com.hihusky.Kestrel.Agent` (`AuthorizePeer`, `DisplayPin`).

---

## 2. Discover Peers and Advertise WFD Subelements

- Call `P2P.Find(timeout_seconds)` (`1..=600`) to start active discovery; listen for `P2P.PeerFound` / `P2P.PeerLost` or query `P2P.GetPeers()`.
- For continuous discovery, renew before expiry (for example, every 25 seconds for a 30-second timeout). An immediate duplicate shares the current search. Call `StopFind()` when done.
- After sleep or radio disable, discard stale results and request a fresh search once the radio is usable. If no peers appear, check the [discovery lifecycle](../adr/0014-p2p-discovery-after-suspend.md).
- For Miracast / Wi-Fi Display (WFD), call `P2P.SetWfdSubelements(bytes)` (max 1024 bytes; pass empty bytes to clear) to advertise WFD IEs during discovery and group formation.

---

## 3. Connect, Start Autonomous Groups, and Persist Groups

- **GO negotiation:** `P2P.Connect(peer_mac, wps_method, pin, go_intent, persistent) -> session_path` (`wps_method`: `"pbc"`, `"keypad"`, or `"display"`; `go_intent`: `0..=15`, or `255` for the configured default).
  When the associated AP is known and uses channels 36–48 or 149–165, Kestrel tries that frequency first. A channel rejection or GO status 7 allows one retry with automatic selection. Other failures end the attempt. Check the group interface with `iw dev` during playback. The station's `Device.Frequency` alone cannot confirm the group band. See the [channel selection rationale](../adr/0013-p2p-client-channels.md).
- **Autonomous Group Owner:** `P2P.StartGroup(frequency_mhz, persistent) -> session_path`. Starts a GO without negotiation, configures the `/24` shared subnet and DHCP server via `systemd-networkd`, and arms WPS PBC for one joining client.
- **Role-based L3:**
  - As `group-owner`: allocates a `/24` from `[p2p].subnet_pool`, assigns `.1` to `p2p-*`, and starts `systemd-networkd`'s DHCP server without advertising a default route.
  - As `client`: runs an anonymous DHCP client (RFC 7844) on `p2p-*` that does not affect host `OnlineState`.
- **Persistent groups (no WPS):** passing `persistent = true` seals the negotiated PSK with `systemd-creds` (`secrets/p2p-<uuid>.cred`) and exports `/com/hihusky/Kestrel/P2pGroup/<id>`. Reconnect later via `P2P.ConnectPersistent(group_path, peer_mac, frequency)` or `P2P.StartPersistentGroup(group_path, frequency)`, or remove via `P2pGroup.Delete()`.

---

## 4. Session Lifecycle

Observe `Session.State`, `Role`, `GroupInterface`, and `PeerIp` on `/com/hihusky/Kestrel/Session/<id>`. Casting consumers connect their RTSP/streaming stack to `PeerIp` once `State == "ready"`. Call `Session.Close()` to release L3 and remove the `p2p-*` group interface cleanly.

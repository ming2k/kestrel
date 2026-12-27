# State Model & Transitions

Kestrel models wireless station connections, Wi-Fi Direct sessions, and SoftAP hotspots as sans-IO state machines in `kestrel-machines`. Each machine exposes a pure `handle(now, input) -> Vec<Command>` transition function.

---

## 1. Station State Machine (One per Wireless Device)

```text
Disabled ─enable→ Idle ─select/user→ Associating ─link up→ ConfiguringL3 ─ready→ Connected
                   ▲                     │ fail                 │ fail            │ link down
                   │                     ▼                      ▼                 ▼
                   └──── cooldown ◄── Waiting(retry n) ◄──────────────────── Reconnecting
```

D-Bus `Device.State` strings: `disabled`, `idle`, `associating`, `configuring-l3`, `connected`, `reconnecting`, `waiting`.

### Key Rules

- **Autoconnect ranking**: Candidates are ranked deterministically by profile `priority`, then visible before hidden, then security strength, then signal strength, then recency (`last_connected`).
- An authentication failure marks the profile as needing credentials and requests an agent once. Confirming even the same passphrase releases the prompt. Updating it during association restarts that attempt. A working connection stays up.
- A transient failure starts exponential backoff, normally 2 and 4 seconds. Each profile has its own budget of three attempts and a five-minute cooldown. See [stable failure codes](failures-and-errors.md#1-stable-failure-codes-failurereason).
- An automatic join can switch to a visible, eligible profile that has not had a turn. The first non-enterprise automatic association checks for another option after 12 seconds. Without one, the normal association deadline still applies. Enterprise and explicit joins keep the normal deadline.
- A user join takes ownership of its target through retries. A successful join returns control to normal policy. Disconnect holds autoconnect. Explicit connect, re-enabling, or adding or materially changing a profile can release the hold.
- When a connected link drops, `[timeouts].link_grace` lets the L2 backend roam to another BSS before Kestrel releases L3.

### Discovery and resume

1. A successful full scan is eligible for selection for 30 seconds. Failed refreshes invalidate selection but retain rows for inspection. Unsolicited results can update known measurements without advancing the full scan generation.
2. A station with eligible hidden profiles only can join directly. With a mix of profiles the station first checks visible candidates. When no match is found, background scanning backs off from 10 seconds to 5 minutes. An explicit scan resets this delay. With all candidates cooling down the station waits for eligibility.
3. Suspend and hardware rfkill release the link and clear stale results. A held autoconnect stays held. On wake, the station can probe the last channel of an eligible visible network for up to 3 seconds. A higher priority candidate, a miss, a failed probe or an explicit list request causes full discovery. A probe hit alone leaves the public list empty until a full scan.
4. The controller uses monotonic deadlines. The timestamps on the [D-Bus device](dbus-api.md) are wall-clock estimates for display.

---

## 2. P2P Session State Machine (One per P2P Session)

```text
Negotiating ─GO-neg ok→ Forming ─GroupStarted{role,if}→ ConfiguringL3 ─ready→ Ready
     └────────── fail / timeout / close / peer left ──────────────────────────┘ → Closed
```

D-Bus `Session.State` strings: `negotiating`, `forming`, `configuring-l3`, `ready`, `closed`.

- **Negotiated GO / Client**: Starts in `Negotiating`, moves to `Forming` after GO negotiation succeeds, and enters `ConfiguringL3` once `GroupStarted` reports the group interface and negotiated role (`group-owner` or `client`).
- **Autonomous GO (`P2P.StartGroup` / `StartPersistentGroup`)**: Starts directly in `Forming` as `group-owner` without GO negotiation. For non-persistent autonomous groups, WPS push-button is armed on the group interface for one client.
- **Role-based L3**:
  - `group-owner`: Binds `SharedSubnet` (an allocated `/24` from `[p2p].subnet_pool`, `.1` on the GO interface, DHCP server enabled, no default route offered).
  - `client`: Binds an anonymous DHCP client (RFC 7844) that does not contribute to host `OnlineState`.

---

## 3. Hotspot State Machine (One per Device)

```text
Stopped ─Start→ Starting ─ApStarted→ ConfiguringL3 ─L3Ready→ Active
   ▲                │ fail               │ fail                 │ Stop / failure
   └────────────────┴────────────────────┴──────────────────────┘
```

D-Bus `Hotspot.State` strings: `stopped`, `starting`, `configuring-l3`, `active`.

- **SoftAP ownership**: `Starting` holds `Ap`; `ConfiguringL3` adds `L3Binding`. Both are released in reverse order on every exit, so a failed L3 bind always stops the AP again.
- **Station handover**: While a hotspot is starting or active, the station machine on the same device is held in `Disabled` with `AutoconnectEnabled` preserved; stopping the hotspot restores the previous station state and re-runs autoconnect.
- **P2P exclusion**: An active P2P session and a hotspot are mutually exclusive on one device (`Busy`); incoming persistent-group invitations are rejected the same way.
- **L3**: Binds `SharedSubnet { emit_router: true, masquerade: true }`, delegating DHCP serving, router advertisement, and IPv4 NAT masquerading to `systemd-networkd`.

---

## 4. Resource Ownership & Rollback Invariants

Every machine tracks held resources (`Association`, `L3Binding`, `Negotiation`, `Group`, `Ap`) in acquisition order and releases them in strict reverse order on every exit path.

Property tests (`proptest`) in `kestrel-machines` enforce:

1. No resource is ever acquired twice.
2. L3 is never bound without an active L2 association, P2P group, or AP.
3. Resources are always released in reverse acquisition order.
4. Any `Idle`, `Closed`, or `Stopped` machine holds zero resources.

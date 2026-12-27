# ADR 0017 — Native supplicant sleep notifications

- **Status** Accepted
- **Date** 2026-12-20
- **Scope** Replaces the driver recovery decision in [ADR 0014](0014-p2p-discovery-after-suspend.md). Its discovery rules stand.

## Context

A dedicated P2P Device can still have an identifier after the kernel
stops it during suspend. A working station and an accepted asynchronous
Find request do not demonstrate that the device can scan.

In [upstream 2.12](https://w1.fi/releases/wpa_supplicant-2.12.tar.gz)
the global control interface accepts `SUSPEND` and `RESUME`. In
`wpa_supplicant/notify.c`, `wpas_notify_resume` calls the driver resume
operation for each interface. In `src/drivers/driver_nl80211.c`,
`wpa_driver_nl80211_resume` raises interfaces through
`i802_set_iface_flags`, which starts dedicated P2P Devices. Starting the
D-Bus service with only `-u` leaves this notification path unwired.

## Decision

The operating system owns notification delivery to the supplicant.
Kestrel continues to use D-Bus for all wireless operations and logind for
its own power transitions. A sleep delay inhibitor gives Kestrel time to
invalidate discovery and initiate teardown. Kestrel never opens the
supplicant's global control socket.

The Wright package keeps upstream source intact. Its systemd service
retains `-u` and adds a global Unix socket in a dedicated root-owned
0700 runtime directory. This socket provides full administrative control.
Keep it out of ordinary per-interface socket directories and never grant
a desktop group access. The privileged helper accepts only two commands.

Use the four [systemd sleep services](https://www.freedesktop.org/software/systemd/man/latest/systemd-suspend.service.html)
as the notification boundary. Each is a oneshot without
`RemainAfterExit`. Send `SUSPEND` in `ExecStartPre` and `RESUME` in
`ExecStopPost`, including after an unsuccessful sleep attempt. This also
covers direct starts of sleep targets. A suspend-then-hibernate operation
receives one pair across the entire service. Do not install a second
notification path on the same system.

An absent socket skips delivery. A negative reply, transport error or
stalled client logs failure. Allow one second for the client and one
second for forced termination. Neither notification can veto the sleep
operation. Never start or restart a shared service for discovery. A
positive reply confirms command processing. The driver may still fail
to start the device, so require a real post-wake scan and a fresh peer.

## Alternatives and verification

- Retrying scans inside nl80211 requires a downstream driver change and
  only covers a subset of failure paths. Use the upstream lifecycle.
- Giving Kestrel raw netlink access or invoking `iw` from a hook creates
  a second radio owner. Restarting the whole supplicant affects every link.
- A separate sleep.target service stopped when unneeded can race with
  consumers restarting discovery. Keep notification inside the sleep job.

Run the package's isolated control test and the Kestrel namespace suite.
On systemd upgrades recheck the four unit types and notification order.
Follow the [hardware gate](../dev/guides/hardware-validation.md#wi-fi-direct-discovery-after-suspend-adr-0014)
before production rollout.

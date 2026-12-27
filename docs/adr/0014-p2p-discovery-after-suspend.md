# ADR 0014: Wi-Fi Direct discovery across radio power transitions

- **Status:** Accepted
- **Date:** 2026-12-19

## Context

After s2idle on Linux 7.3 with WoWLAN disabled, station traffic and scans
resumed. The dedicated P2P Device remained visible in `iw dev`. Kestrel's
`Find` calls succeeded but no scans started on that wireless device.
A passive scan on it returned `ENETDOWN`. Starting only the P2P Device
made the same scan succeed and restored discovery through wpa_supplicant
2.12, Kestrel and the casting client. The station remained associated.

The [kernel suspend path](https://github.com/torvalds/linux/blob/v7.3/net/wireless/sysfs.c#L86-L151)
can [stop a dedicated P2P Device](https://github.com/torvalds/linux/blob/v7.3/net/wireless/core.c#L1573-L1575)
while retaining its identifier. The D-Bus service in this deployment
receives no supplicant control-interface `RESUME` command. Its asynchronous
`Find` reply acknowledges queued work before the scan reaches nl80211.

## Decision

Kestrel owns discovery state exposed to callers. On suspend, hardware
block or software disable, invalidate cached peers, publish their loss,
clear the finding flag and request a stop for active discovery. Serialize
find and stop operations on the device executor. Ignore failed starts
from superseded requests. Process queued events under the previous radio
state before reopening discovery. Leave the next search to the consumer.

Discovery has at most one accepted search and one pending start per
device. A repeated `Find` is a request for a time interval. Concurrent
identical starts share a result. After acceptance, repeating the same
timeout within one second has no effect at the wire protocol's one-second
precision. Later requests renew the deadline. A casting daemon can
therefore renew a 30-second search every 25 seconds without leaving a gap.
A rejected renewal preserves any remaining time on the previous search.
If an RPC times out, Find may already have reached the driver. Invalidate
that uncertain search and queue a best-effort stop before the next start.

Serialize configuration, start and stop on the device executor. Bound
each P2P control RPC at five seconds, independently of search duration.
A stop during startup waits for the outcome. A stop during renewal
targets the surviving search. Stop acknowledgement or a matching stop
signal clears discovery. A rejected stop can be retried. A local deadline
bounds the public state even when the signal is lost. On expiry issue
at most one best-effort stop, never behind a pending renewal.

The controller assigns a unique discovery ID across devices and device
replacements. The WPA adapter correlates untagged `FindStopped` signals
with the accepted Find reply using receive positions on the same D-Bus
connection. Both the signal worker and the RPC task can run first. Ignore
a delayed signal with a wire position before the current Find reply.
Signals that the daemon itself emits out of order carry no original ID,
so the adapter cannot infer backend intent beyond that ordering.

The supplicant owns the kernel wireless device.
[ADR 0017](0017-supplicant-sleep-notifications.md) specifies delivery
of its native sleep notifications and supersedes the driver recovery
portion of this decision.

## Consequences

Kestrel keeps its D-Bus-only privilege boundary. A successful search
can still find zero peers. An empty list alone never triggers a reset.
Verify recovery through [actual scan events and peer discovery](../dev/guides/hardware-validation.md#wi-fi-direct-discovery-after-suspend-adr-0014).

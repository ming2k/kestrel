# ADR 0015 — Resource lifetimes, replay and recovery

- **Status** Accepted
- **Date** 2026-12-19

## Context

[ADR 0014](0014-p2p-discovery-after-suspend.md) exposed a gap between a
successful request and the radio's ability to do work. Similar gaps occur
when an interface name is reused, a delayed prompt outlives its owner, or a
write succeeds and the following reload fails. Blind retries can disrupt
another owner. Suppressing every repeated request can hide unfinished work.

## Decision

Use the resource lifetime as the boundary for retry and event handling.
Keep each policy in the layer that owns the relevant state.

| Operation | Owner | Replay and failure contract |
|---|---|---|
| Wireless enablement | Radio coordinator and state writer | Change live policy once. Reply after persistence. A failed write leaves live policy in effect and the next equal request retries persistence. |
| Sleep and hardware blocking | Daemon and radio coordinator | Combine block reasons. Retain the latest sleep level and a cycle count. A full sleep cycle between awake observations still invalidates pre-sleep work. |
| Station and hotspot | Machines and device executor | Replaying a settled intent preserves held resources and timers. A public hotspot creation still requires an empty slot. Refuse it during P2P discovery or a session. Idle AP stop must leave a station alone. |
| Discovery and sessions | Radio coordinator | Renew discovery leases under ADR 0014. Serialize P2P session teardown and the next negotiation on the same device. A conflicting create returns Busy. A retired D-Bus object can disappear before a repeated close. |
| Agent requests | Coordinator and catalog | A reply needs a current request. Recheck before admitting a credential write under the catalog writer lock. Finish an admitted write even if its caller vanishes. |
| L3 binding | networkd provider and subnet allocator | Validate intent, file contents, mode and known failure state. Replay current status on equal binds. Repair drift and keep pending reload work through partial cleanup. Release a shared range after successful unbind. |
| Profiles and persistent groups | Catalog | Skip identical updates, preserve credential-only changes, and abort when the previous credential cannot be read. If metadata save fails, try to restore the previous credential and report rollback failure. |

Use local weak references for coordinator-owned callbacks and explicit IDs
where events cross a provider boundary. A reused device name alone cannot
identify a timer, authorization, discovery, or AP instance. A networkd
refresh must still own the binding when it commits its result. Per-device
queues preserve ordering without serializing unrelated radios. Persistent
group saves have their own FIFO and drain during orderly shutdown.

## Consequences

The D-Bus method signatures stay stable. Rust AP providers must carry the
controller's AP ID through events. Clients retrying a create after losing a
reply should read current state first. A successful request may still need
a later backend event to confirm usable connectivity.

These guarantees apply to work Kestrel can identify. Some backend signals
carry only a device path. Adapters check current provider state where
available, but cannot always distinguish two identical untagged signals.
In-memory retries end at process exit. Startup sweep, atomic file replacement
and compensation each cover different failure modes. A crash between two
file replacements can still require recovery.

## Verification

Machine tests replay inputs and check commands and held resources.
Controller tests delay replies, recycle interface names and reorder callbacks.
Private-bus tests inject adapter errors and check both operation counts and
observable state. See [hardware validation](../dev/guides/hardware-validation.md) for
the remaining radio and service checks.

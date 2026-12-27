# ADR 0019: Bound I/O for station status and address configuration

- **Status:** Draft
- **Date:** 2026-12-27

## Context

A join previously enumerated D-Bus objects, discarded their properties and
read two properties per saved profile serially. The API also ran a decryption
for each credential presence check. This blocked unrelated device updates
during startup, edits and connection timestamp changes. An immediate join
after a password edit could observe the earlier request for new credentials.

The networkd adapter reconfigured every changed link twice. In a local
sample of 43 successful associations each binding produced two networkd
reconfiguration messages. These observations establish duplicate work.
They cannot apportion DHCP server latency.

## Decision

This proposal refines [ADR 0001](0001-control-plane-orchestrator-zero-l3.md)
and [ADR 0004](0004-power-rfkill-and-resilient-state.md).

- Enumerate exported device paths with `Manager.ListDevices`. Resolving a
  station for a scan should cost the same regardless of profile count.
  A disappearing radio can be skipped during enumeration.
- The typed D-Bus client decodes saved profiles from one ObjectManager
  response. Reject incomplete entries. Build live proxies for selected
  operations only. A persistent client-side index would need invalidation
  across service owner changes and buys little for a one-shot command.
- The sealed store checks file metadata to answer presence queries.
  A stored credential can still be rejected. Unseal and validate it on use
  and before transactional replacement. Preserve quarantine and rollback
  behavior. Never cache decrypted credentials for faster status reads.
- Serialize queued credential notifications ahead of a subsequent join or
  status query. Read the requested profile's outcome from the coordinator
  without cloning the AP list. An explicit submission of an unchanged secret
  can release a prompt without a disk rewrite.
- Apply a batch of changed runtime network files with a single networkd
  reload. The [networkctl manual](https://man7.org/linux/man-pages/man1/networkctl.1.html)
  describes automatic reconfiguration of matching links. Preserve pending
  cleanup through reload errors, verify the active unit with Describe and
  wait for the configured state before reporting a managed join.
  An equal healthy bind replays its current status without rewriting a file.

## Alternatives

Parallel property requests still scale with the number of saved networks.
ObjectManager already carries their values. Reading a sealed credential for
every status update establishes validity only at that instant. Checking
presence preserves the ability to recover on use without retaining plaintext.
Explicit reconfiguration after a reload would repeat networkd's work.
A fixed delay before checking readiness would also penalize fast links.
Observe the active unit and its readiness instead.

## Consequences

The first failed decryption can occur during association. Clients should
use the station's request for credentials to guide recovery even when
HasSecret is true. The adapter relies on networkd applying changed units.
The private-bus provider test checks the number of requests, and the
[namespace lab](../dev/guides/testing.md) checks lease acquisition and
release, hotspot handover, P2P and crash cleanup against real networkd.
Physical DHCP times still depend on the access point and local network.
This record is pending maintainer review.

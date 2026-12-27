# Architecture Decision Records

Each record captures one architectural decision, its context, and its consequences. Follow [governance](../governance.md) for review and amendments. [ARCHITECTURE.md](../../ARCHITECTURE.md) describes the current system.

| ADR | Title | Status |
|---|---|---|
| [0001](0001-control-plane-orchestrator-zero-l3.md) | Control-plane orchestrator with zero L3 competition | Accepted |
| [0002](0002-sans-io-machines-and-self-describing-ownership.md) | Sans-IO state machines and self-describing resource ownership | Accepted |
| [0003](0003-system-dbus-boundary-and-compositor-integration.md) | System D-Bus boundary and compositor integration | Accepted |
| [0004](0004-power-rfkill-and-resilient-state.md) | Power lifecycle, hardware rfkill, persistent radio toggle, and credential recovery | Accepted |
| [0005](0005-softap-hotspot-orchestration.md) | SoftAP / hotspot orchestration | Accepted |
| [0006](0006-enterprise-8021x-and-certificate-store.md) | 802.1X / WPA-Enterprise and sealed certificate storage | Accepted |
| [0007](0007-persistent-p2p-groups-and-capability-contract.md) | Persistent Wi-Fi Direct groups and device security capability contract | Accepted |
| [0008](0008-domain-bounded-crates-catalog-controller-machines.md) | Domain-bounded crates: catalog, controller, and sans-IO machines | Accepted |
| [0009](0009-non-blocking-dbus-signal-monitors-and-wire-faithful-adapters.md) | Non-blocking D-Bus signal monitors and wire-faithful adapters | Accepted |
| [0010](0010-cli-grammar-and-interaction-contract.md) | CLI grammar, device resolution, and interaction contract | Accepted |
| [0011](0011-daemon-supervision-liveness-watchdog-and-bounded-monitors.md) | Production daemon supervision, liveness watchdog, and bounded signal drains | Accepted |
| [0012](0012-northbound-default-device-selection.md) | Northbound default device selection and multi-radio hinting | Accepted |
| [0013](0013-p2p-client-channels.md) | Role-aware Wi-Fi Direct client channels | Accepted |
| [0014](0014-p2p-discovery-after-suspend.md) | Wi-Fi Direct discovery across radio power transitions | Accepted |
| [0015](0015-radio-lifecycle-and-retries.md) | Resource lifetimes, replay and recovery | Accepted |
| [0016](0016-wireless-provider.md) | One production wireless provider | Accepted |
| [0017](0017-supplicant-sleep-notifications.md) | Native supplicant sleep notifications | Accepted |
| [0018](0018-station-discovery-and-progress.md) | Station discovery, retries and client feedback | Draft |
| [0019](0019-station-io.md) | Bound I/O for station status and address configuration | Draft |

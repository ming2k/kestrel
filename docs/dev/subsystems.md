# Subsystem Architecture

This document maps the Kestrel Cargo workspace, crate boundaries, and extension points for contributors.

---

## 1. Crate Topology

The workspace in `Cargo.toml` contains 15 members (14 crates under `crates/` plus `tests`) organized in strict layers:

| Crate | Layer | Responsibility |
| :--- | :--- | :--- |
| `kestrel-model` | Domain | Validated value types (`Ssid`, `WifiProfile`, `Secret`, P2P types, certificates, enterprise EAP, hotspot, failure codes). Zero I/O, zero async. |
| `kestrel-machines` | Domain | Pure sans-IO state machines (`Station` with `station::policy`, `P2pSession`, `Hotspot`). Depends only on `kestrel-model`. |
| `kestrel-ports` | Boundary | Southbound and interactive agent traits: `WlanProvider`, `P2pProvider`, `ApProvider`, `L3Provider`, `Agent`, `ProfileRepository`, `SecretStore`, `CertStore`, `P2pGroupStore`, `StateStore`. |
| `kestrel-catalog` | Application | Persisted profile, secret, certificate, and persistent P2P group catalog enforcing referential integrity and emitting `CatalogEvent`s. |
| `kestrel-controller` | Application | Live radio coordinator, generic per-entity FIFO `Executor`, station/p2p/hotspot drivers, `SubnetAllocator`, startup/shutdown `sweep()`, and domain control handles (`StationControl`, `HotspotControl`, `P2pControl`, `RadioControl`). |
| `kestrel-store` | Adapter (Storage) | Atomic profile, certificate, and persistent-group directories (`0600` files in `0700` dirs), `state.toml`, and the `systemd-creds` secret store. |
| `kestrel-wlan-wpa` | Adapter (L2/P2P/AP) | `wpa_supplicant` D-Bus adapter (`fi.w1.wpa_supplicant1`) for station, P2P, and SoftAP, plus a test fake. |
| `kestrel-l3-networkd` | Adapter (L3) | `systemd-networkd` adapter (`org.freedesktop.network1`): writes `/run/systemd/network/10-kestrel-<link>.network`, applies changed units with `Reload` and verifies state via `Describe`. |
| `kestrel-api` | Northbound API | `com.hihusky.Kestrel` D-Bus server (`server` feature: `ObjectManager`, polkit, agent bridge) and typed client (`client` feature, default). |
| `kestrel-daemon` | Composition Root | `kestrel-daemon` binary: settings loading, `systemd-logind` sleep listener, `/sys/class/rfkill` watcher, backend wiring, `sd_notify`. |
| `kestrel-cli` | Client | `kestrel` binary: task-oriented CLI consuming `kestrel-api::client`. |
| `kestrel-testkit` | Test Support | In-memory fakes for every trait in `kestrel-ports`. |
| `kestrel-e2e` | Verification | Unprivileged namespace e2e lab running `kestrel-daemon`, `kestrel`, real `systemd-networkd`, and a fake `wpa_supplicant`. |
| `kestrel-tests` (`tests/`) | Verification | Workspace-level cross-crate integration and CLI-to-daemon end-to-end test suites. |

---

## 2. Dependency Rules (Red-Lines)

1. **No async or I/O in `kestrel-model` or `kestrel-machines`**: `kestrel-machines` depends solely on `kestrel-model` and contains only `handle(now, input) -> Vec<Command>` state machines.
2. **Catalog & controller isolation**: `kestrel-catalog` depends only on `kestrel-model` and `kestrel-ports`; `kestrel-controller` depends on `kestrel-machines`, `kestrel-catalog`, `kestrel-model`, and `kestrel-ports`, never on a concrete adapter crate.
3. **API isolation**: `kestrel-api` depends on `kestrel-controller`, `kestrel-catalog`, `kestrel-ports`, and `kestrel-model` (behind the `server` feature), never on `kestrel-machines` or a concrete adapter.
4. **Single composition root**: `kestrel-daemon` is the only crate that names concrete adapters (`kestrel-wlan-wpa`, `kestrel-l3-networkd`, `kestrel-store`).
5. **Zero L3 competition**: No crate opens netlink sockets, implements DHCP, parses RAs, writes sysctls, or modifies `/etc/resolv.conf` ([ADR-0001](../adr/0001-control-plane-orchestrator-zero-l3.md)).
6. **Memory safety**: `unsafe_code = "forbid"` is enforced workspace-wide in `Cargo.toml`.

---

## 3. Station responsibilities

- The station machine owns target selection and retry policy. Its `scan`
  module owns full results, freshness and the in-memory resume hint.
- The controller's `radio/requests.rs` validates requests.
  `radio/devices.rs` routes events by device and operation ID.
  `radio/progress.rs` projects deadlines for display and logs elapsed time.
  `station.rs` performs ordered work outside the coordinator loop.
- The WPA adapter translates untagged signals using D-Bus wire order.
  The catalog and store own credential presence and transactional changes.
  The networkd adapter applies changed files and observes link readiness.
- The API projects state and exposes target-specific live reads. The CLI
  owns interaction deadlines, display, prompts and exit codes. The rationale
  is in [ADR 0018](../adr/0018-station-discovery-and-progress.md) and
  [ADR 0019](../adr/0019-station-io.md).

## 4. Extension Points

- **Wireless capabilities** use the existing station, P2P and AP ports. Keep D-Bus behavior in `kestrel-wlan-wpa` and test it with `FakeWpa`. See [ADR 0016](../adr/0016-wireless-provider.md).
- **New profile or metadata kind**: Add a `kestrel-ports` store trait and a `kestrel-store` implementation, then extend `kestrel-catalog` and the D-Bus server. The certificate and persistent-group stores are the worked examples.
- **Miracast / WFD**: `P2pDeviceConfig.wfd_subelements` advertises WFD Information Elements, and discovered peers expose theirs over D-Bus so a casting service can drive a P2P session and run RTSP over `PeerIp`.

For the full architectural rationale, see [`ARCHITECTURE.md`](../../ARCHITECTURE.md) and [`docs/explanation/architecture-overview.md`](../explanation/architecture-overview.md).

# Testing & Verification

Kestrel uses a six-layer testing pyramid covering sans-IO logic, async runtime orchestration, D-Bus adapters, public API contracts, real `systemd-networkd` e2e namespaces, and physical hardware.

---

## 1. Automated Test Layers

| Layer | Crates / Location | Mechanism |
| :--- | :--- | :--- |
| **Model & Machines** | `kestrel-model`, `kestrel-machines` | Unit tests and `proptest` over random event sequences (512 station cases, 1,536 P2P session cases, 512 hotspot cases per run) asserting resource-release invariants. |
| **Catalog & Controller** | `kestrel-catalog`, `kestrel-controller` | Uses `kestrel-testkit` in-memory fakes with failure injection and paused `tokio::time`. |
| **Adapters** | `kestrel-wlan-wpa`, `kestrel-l3-networkd` | Production adapters tested against fake D-Bus daemons on a private `dbus-daemon`; `networkd` JSON parsing tested against captures from systemd 261. |
| **API** | `kestrel-api` (`tests/dbus.rs`) | Real D-Bus server, typed client, and client-side agent on a private bus, plus mechanical verification that [`docs/reference/dbus-api.md`](../../reference/dbus-api.md) matches every exported interface member. |
| **Workspace Integration** | `kestrel-tests` (`tests/`) | End-to-end CLI-to-D-Bus-to-controller integration suites over private `dbus-daemon` instances with both in-memory and real disk stores. |
| **System Files** | `scripts/check-system-files.sh` | Validates `data/` unit, tmpfiles, D-Bus, and polkit files with real systemd/D-Bus tools and runs `kestrel-daemon` inside the unit sandbox. |
| **E2E Lab** | `crates/kestrel-e2e/run.sh` | Unprivileged user/network/mount namespace running real `kestrel-daemon`, `kestrel`, **real `systemd-networkd`**, and a fake `wpa_supplicant` across DHCP leases, P2P GO/client, SoftAP handover, crash (`SIGKILL`) sweep, and clean shutdown. |

---

## 2. Running Tests

```sh
# Build the current CLI, then run unit, property, adapter and integration tests
make test

# Validate systemd/D-Bus/polkit packaging files
./scripts/check-system-files.sh

# Run the unprivileged namespace end-to-end lab
./crates/kestrel-e2e/run.sh
```

---

## 3. Saved-network CLI timing

Build a release CLI and measure process startup through exit against a
private D-Bus service with in-memory profiles and a fake radio.

```sh
cargo build --locked --release -p kestrel-cli
KESTREL_BIN_DIR="$PWD/target/release" cargo test --locked -p kestrel-tests \
  --test integration latency::saved_network_cli_medians -- --ignored --exact --nocapture
```

Set `KESTREL_BIN_DIR` to the baseline binary directory for comparison. Use
the same harness for both runs. Each row reports seven samples after warmup
with 1, 10, 50 or 100 profiles. The saved join uses `--no-wait`. This measures
client lookup and admission. It excludes radio scans, association and DHCP.
Keep timing observations separate from pass/fail tests.

### Local observation on 2026-12-27

The installed v0.0.10 CLI and the candidate release build used the same
private-bus test harness with the candidate server, simulated radio and
in-memory profiles. Each number is the median of three run medians in
milliseconds. Each run took seven measured samples per command and profile
count. Run order was baseline, candidate, candidate, baseline, baseline,
candidate. The host was also compiling other workspaces.

| Saved profiles | Join request, baseline | Join request, candidate | Cached scan, baseline | Cached scan, candidate |
|---:|---:|---:|---:|---:|
| 1 | 27.1 | 10.1 | 16.9 | 6.8 |
| 10 | 54.5 | 13.1 | 16.0 | 7.0 |
| 50 | 79.7 | 21.8 | 18.3 | 7.1 |
| 100 | 268.8 | 23.7 | 28.4 | 11.0 |

At 100 profiles the three join medians ranged from 100.9 to 672.6 ms for
the baseline and 18.9 to 36.9 ms for the candidate. Use the results to
understand the effect of removing per-profile round trips. Repeat on the
target machine before setting latency budgets.

## 4. Hardware Validation Gate

Real-radio validation cannot run in CI namespaces. Before releasing or marking hardware-dependent features complete, execute and record the physical matrix in [`docs/dev/guides/hardware-validation.md`](hardware-validation.md) (assisted by `scripts/hardware-validation.sh`).

# ADR 0018: Station discovery, retries and client feedback

- **Status:** Draft
- **Date:** 2026-12-27

## Context

A scan can succeed with an unchanged or empty list. Editing a saved profile
can change the list without a scan. The supplicant can publish observations
without a client request. A timeout can leave an older scan in flight.
Interpreting a list change or an idle radio as success confuses these cases.

A user waiting for one SSID and a station seeking any saved network have
different expectations. Waiting through three 30-second association timeouts
and two backoff intervals can delay a viable alternative by 96 seconds.
Returning failure on the first backoff also misleads callers.

## Decision

Extend the interaction contract in [ADR 0010](0010-cli-grammar-and-interaction-contract.md)
and the ownership rules in [ADR 0015](0015-radio-lifecycle-and-retries.md).

- The station machine owns scan scope, freshness, selection, retry budgets and
  deadlines. Use monotonic time. A successful full scan supplies a candidate
  list for 30 seconds. A failed refresh invalidates selection from that cache.
  Retain the list for display until the radio changes ownership or powers down.
- On resume, allow one bounded probe of the last associated channel when the
  profile remains eligible and no higher priority candidate requires a search.
  Keep the hint in RAM. An explicit list request always gets a full scan.
  Avoid pinning an AP or persisting location history. A miss, unsupported
  operation or timeout falls back to a full scan.
- The controller assigns distinct IDs to scans and associations.
  Match completions to the active device and operation. Discard stale work
  before dispatch, while preserving ordered cleanup. The WPA adapter owns
  interpretation of the untagged backend signal and BSS age. Unsolicited
  observations can refresh measurements on known APs. A new association
  invalidates the old credential attempt. In the WPA adapter, the reply to
  AddNetwork establishes the earliest signal position for the new attempt.
- Full scan completion advances a device-local generation on success,
  failure or cancellation. The controller admits a request and returns its
  target generation in one turn. Expose the latest outcome over D-Bus.
  Clients subscribe before requesting and read the latest snapshot when the
  generation reaches the target. List changes remain independent.
- Automatic association may give a fresh, visible, untried alternative a
  turn after a transient failure. Check for an alternative after 12 seconds
  on the first automatic personal or open association. Respect shorter
  configured deadlines. Keep normal deadlines for enterprise authentication
  and explicit connections. Count failures by profile to bound cycling.
- An explicit join owns its target through retries. A CLI deadline limits
  observation. Only a disconnect or superseding intent changes controller
  policy. Read state, active profile and failure together before deciding an
  outcome. Send progress to the terminal and preserve machine-readable output.
- The CLI groups compatible security modes and requires a choice on a
  conflicting new SSID. Signal strength alone cannot select an open network
  over an encrypted one. Saved profiles retain their selected security.

## Alternatives

- An unconditional direct association at cold start would bypass the
  ranking of nearby networks. Limit direct startup to hidden-only setups.
  Stored channel history needs expiry and handling for moved APs. Keep a
  short in-memory hint across sleep and retain a full scan fallback.
- A global reduction in association timeouts would penalize slow EAP and
  single-AP networks. A check for an eligible alternative bounds the cost
  of waiting only when a second path exists. The 12-second checkpoint and
  three-second probe budget remain subject to physical validation.
- Waiting for a list change cannot acknowledge a successful empty scan.
  Fixed-rate client polling adds latency or unnecessary traffic. A completion
  generation plus event subscription handles both unchanged results and
  concurrent requests. A durable history of scans adds storage and privacy
  costs without an identified consumer.
- Automatically choosing the strongest AP for conflicting modes makes the
  security decision dependent on signal strength. Require explicit selection
  when joining a new SSID with conflicting modes.

## Consequences

The extension preserves existing D-Bus methods. Deploy the new CLI together
with the matching daemon. A device removal or daemon restart invalidates
generation comparisons. Coalesced signals expose the latest state, without
a durable history of every scan. Private radio IDs and public completion
generations serve different lifetimes.

A missed probe costs up to three seconds before full discovery. A busy driver
can delay the next request further. A full scan on every open would delay
first paint. A permanent fast scan loop would increase idle radio activity.
Use cached display with refresh while watching, and keep background backoff.

The [station model](../reference/state-model.md), [D-Bus reference](../reference/dbus-api.md)
and [hardware guide](../dev/guides/hardware-validation.md) describe observable
behavior and validation. This record documents the implementation pending
maintainer review.

# Architecture decision records

## 1. Scope

Apply the [project decision criteria](../../governance.md#decisions). This standard defines the local record format and lifecycle.

## 2. Lifecycle & Naming

ADRs live in `docs/adr/` as `NNNN-<slug>.md` and are indexed in [`docs/adr/README.md`](../../adr/README.md).

Statuses:
- **Draft**: Proposal under active review.
- **Accepted**: Ratified architectural contract binding on the repository.
- **Superseded**: Replaced by a subsequent ADR.
- **Rejected**: Discarded alternative preserved for negative knowledge.

---

## 3. Canonical ADR Template

```markdown
# ADR NNNN: [Title of Decision]

- **Status:** Draft | Accepted | Superseded | Rejected
- **Date:** YYYY-MM-DD

## Context

Describe the architectural problem, constraints, and boundary pressures.

## Decision

Detail the chosen design, affected crates, and enforceable invariants.

## Consequences

- Positive outcomes, operational benefits, and trade-offs.
```

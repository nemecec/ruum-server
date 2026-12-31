# Design proposals

Designs that agents wrote before a decision. A proposal is not the design: `docs/DESIGN.md`, `docs/STEP3.md` and
the records in `docs/decisions/` are. When a proposal is accepted, its text moves there, and the proposal gets a
note that says so.

| Proposal | Decided so far | Backlog |
|---|---|---|
| [Events between apps](2026-12-22-app-events.md) | Postgres, no NATS (0011-4) | O-82, P-248 |
| [Automatic rollback of a bad release](2026-12-22-automatic-rollback.md) | not from one visitor's crash (0011-3); W-3d and W-3p are built (run 54) | T-457, P-247, P-300 |
| [Apps that hold connections, and Python](2026-12-22-long-running-apps.md) | nothing; LR-1 to LR-4 are built | T-460, T-461, P-242, P-243, T-459, T-458 |
| [Signing in to services outside Ruum](2026-12-22-outside-sign-in.md) | the main points (0012) | P-244 |

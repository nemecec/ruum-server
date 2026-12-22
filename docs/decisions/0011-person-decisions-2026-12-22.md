# 0011: decisions of the person, 2026-12-22

Decided by the person in chat with the orchestrator (source:
`ruum-server-wt/panel/owner-decisions-2026-12-22.md`; the questions are in
`ruum-server-wt/panel/deep1/backlog-plan.md`, part 4). Not provisional. **None of the four is built
yet**: each point says what is true today.

1. **How long records are kept (PV-6, plan Q1).** What people did (the audit log): **one year**. The
   network address and the browser data in it: **90 days**. Changes (the journal) and database questions
   (the query log): **90 days**. This answers open question 8 of `docs/STEP2.md` for the time.
   *Today:* no code deletes any of these rows (backlog T-453).
   *Not decided:* values that a person shared in a problem report. The recommendation is "until 30 days
   after the report closes, and gone when the person is deleted". The question that was answered did not
   name them (backlog P-245, with P-187).
2. **Old versions of an app (plan Q5, T-304).** The live version and the last **10** stay available to go
   back to. Older ones stay in the history as entries, but nobody can go back to them.
   *Today:* every published version keeps its image and files, and a rollback offers all of them, until
   the space's image quota is full. Card IMAGE-LIFE builds the limit.
3. **One visitor's crash may not take an app back to its old version** (plan Q14, question 1 of
   `docs/design-proposals/2026-12-22-automatic-rollback.md`). This replaces the part of W3C-D2 that
   accepted one crash or one failed health check as a reason.
   *Today:* one crash that the app caused, or one failed health check, in the 15 minutes after a publish
   still takes the app back. It stays so until the proposal's cards W-3s, W-3e, W-3f1 and W-3f2 are built,
   after a crashed sandbox starts again by itself (T-427). The other two questions of the proposal
   (go back without asking when Ruum has proof; errors of unknown visitors of public apps) are open.
4. **Events between apps run in Ruum's own database, and the unused NATS is removed** (question 1 of
   `docs/design-proposals/2026-12-22-app-events.md`, option A). There are limits per space, and a load
   measurement (card R-6g) comes before events go on for others. The store is behind a trait, so a message
   bus can come later. Look at it again when one of these holds for a week: the first try of an event
   starts more than 5 s after it was accepted at the 99th percentile while places are free; event writes are
   more than 30 % of the platform database's writes; or the rate is more than half of the limit that R-6g measured.
   *Today:* no event is delivered (`publishAppEvent` answers `501`). NATS still runs on staging and in the
   laptop stack, and no code uses it. Card O-NATS (backlog O-82) removes it, after a check that its
   storage holds no streams.
   Changed text: `docs/DESIGN.md` 9.10, 12, 12.1 and 12.2; `docs/STEP3.md`; principle 26 of
   `docs/product/direction.md`; `docs/ops/`.

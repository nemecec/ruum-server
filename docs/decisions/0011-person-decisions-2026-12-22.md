# 0011: decisions of the person, 2026-12-22

Decided by the person in chat with the orchestrator (source:
`ruum-server-wt/panel/owner-decisions-2026-12-22.md`; the questions are in
`ruum-server-wt/panel/deep1/backlog-plan.md`, part 4). Not provisional. Points 5 to 7 came later on the
same day (recorded by the integration of run 42), point 8 a day later (run 45). **Points 4 to 7 are
built** (run 44: point 4, without the events; run 45: points 5 to 7): each point says what is true today.

1. **How long records are kept (PV-6, plan Q1).** What people did (the audit log): **one year**. The
   network address and the browser data in it: **90 days**. Changes (the journal) and database questions
   (the query log): **90 days**. This answers open question 8 of `docs/STEP2.md` for the time.
   *Today:* built by card ERASE-1 (backlog T-453), in dry-run mode: the server counts the old rows and
   deletes nothing until `RUUM_RETENTION=on`.
   Values that a person shared in a problem report are point 6.
2. **Old versions of an app (plan Q5, T-304).** The live version and the last **10** stay available to go
   back to. Older ones stay in the history as entries, but nobody can go back to them.
   *Today (card IMAGE-LIFE):* built behind the switch `RUUM_APP_VERSION_RECLAIM`, which is off: every version
   keeps its image and files, and the log counts what would go. `docs/STEP3.md`, "Old versions make room", says
   which versions are the last 10 and how to turn the switch on.
3. **One visitor's crash may not take an app back to its old version** (plan Q14, question 1 of
   `docs/design-proposals/2026-12-22-automatic-rollback.md`). This replaces the part of W3C-D2 that
   accepted one crash or one failed health check as a reason.
   *Today (cards W-3d, run 54; W-3s and W-3e, run 116):* built. No crash and no failed health check takes an
   app back; only server errors of the app itself that at least 5 people of the workspace got do, and Ruum goes back
   only to a proven version. When 5 people, partner keys, agents or apps only see that the app crashed, Ruum suggests
   to go back. The cost: an app that only crashes stays live, until the proposal's cards W-3f1 and W-3f2 are built. The other two questions of the proposal
   (go back without asking when Ruum has proof; errors of unknown visitors of public apps) are open.
4. **Events between apps run in Ruum's own database, and the unused NATS is removed** (question 1 of
   `docs/design-proposals/2026-12-22-app-events.md`, option A). There are limits per space, and a load
   measurement (card R-6g) comes before events go on for others. The store is behind a trait, so a message
   bus can come later. Look at it again when one of these holds for a week: the first try of an event
   starts more than 5 s after it was accepted at the 99th percentile while places are free; event writes are
   more than 30 % of the platform database's writes; or the rate is more than half of the limit that R-6g measured.
   *Today:* the contract (cards R-6a1 and R-6a2) and the store (card R-6b1) are there, no event is accepted or delivered
   (`publishAppEvent` answers `501`). NATS is out of the code of staging and of
   the laptop stack (card OPS-10, run 44). The first platform step with it removes the workload; the volume
   goes by hand, after a proof that it holds no streams (backlog O-90).
   Changed text: `docs/DESIGN.md` 9.10, 12, 12.1 and 12.2; `docs/STEP3.md`; principle 26 of
   `docs/product/direction.md`; `docs/ops/`.
5. **The visitor cookie (plan Q2, PV-8).** An app sets a cookie only when something uses it (a sign-in,
   a problem report), never for a plain page. Point 7 narrows this for error records: they use none.
   *Today (card CONSENT-1, run 45):* the gateway sets a cookie only for a sign-in. The visit cookie is gone, and
   a browser that still has one loses it at its next visit. The report page, on Ruum's own address, uses
   cookies while the visitor writes a report.
6. **Values shared in a problem report, with the reporter's e-mail address, are deleted 30 days after the
   issue closes.** *Today (card CONSENT-1, run 45):* built; the receipt page and the
   privacy paragraph say so. What an account deletion does with them is P-187.
7. **Error records and consent.**
   a. Error records (privacy mode, the default) use no cookie and no other storage in the browser: a
      temporary code in the page's memory, which ends when the page closes or reloads. Errors of several
      pages of one visit are then not linked; that is accepted.
   b. Full recording (full mode) starts only after the visitor agrees: a small neutral question with equal
      Yes and No. An app with its own cookie dialog can pass its answer instead.
   c. An app's own cookies are its author's responsibility. Ruum says so before an app becomes public.
   d. A ready privacy paragraph to copy, in the app's settings and shown once before an app becomes public.
   e. No question for a sign-in. The report cookie is set only when the visitor presses "Report a problem".
   f. Before real customers use public apps, someone qualified in privacy law checks this (the person's step).

   *Today (card CONSENT-1, run 45):* a to e are built; f is open. For e the final form sets no cookie on the app's
   address even at the press: the window carries a sealed reference to its page, which holds for 5 minutes. Previews
   record in full without the question (provisional, P-263). Changed text: `docs/DESIGN.md` 9.6.

8. **A volume for the data cluster of staging (2026-12-23).** Ruum may rent one Hetzner volume of 20 GB on `stg-3`, for EUR 1.42 a
   month with VAT. A bigger or dearer one is a new question. It is for tests with the person's own apps; before customers
   use it, the open rows of card DATA-STG must be done.
   *Today:* card DATA-STG (run 46) builds the data cluster; it is not on `main` yet.

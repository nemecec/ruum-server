# Digest template (the integrator of each run)

The integrator writes `docs/digests/YYYY-MM-DD-runN.md` with these sections, in this order. Leave
out a section only when it is empty, and say so in one line ("No Kimi reviews in this run.").

```markdown
# Digest run N (YYYY-MM-DD): <the cards of the run in a few words>

<Two or three sentences: what the run did and what the person may want to look at first.>

## What changed on `main`

## Not merged

## Test numbers

## Errors on staging since the last deploy

## Reviews of this run (Claude reviewers and Kimi K3.1 Pro, effort max)

## What you may want to decide

## Risks

## What the orchestrator must do to deploy

## Branches of this run
```

## Errors on staging since the last deploy (card ERR-1)

Run `deploy/staging/status.sh --checks` after the deploy of the run (or, when the run deployed
nothing, on the release that is live) and copy the block "== Errors since the last deploy" as it
is: per component (`ruum-server`, `ruum-gateway`, `ruum-egress`) the count of ERROR lines, the
pods, their start time and restarts, and the top kinds with their counts; then PASS or FAIL
against the threshold (`RUUM_STAGING_ERRORS_MAX`, default 10). The block holds no values (no
references, IDs, routes or quoted text), so it may go into the digest unchanged.

Then, in plain words:

- whether the count went up since the digest before, and which kind is new;
- for each kind of `code=internal`: a backlog row (or the row that already has it), with the
  kind and the count; the reference of one line is in the pod log, never in the digest;
- when the check says FAIL, or could not read the logs: a line under "Risks" and a step under
  "What the orchestrator must do to deploy" (find the cause before the next deploy).

When staging could not be reached, write "not checked" and why.

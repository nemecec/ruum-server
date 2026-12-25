# Restore a database cluster

Status: draft: awaiting the person's approval.

| | |
|---|---|
| Action | `database.restore` |
| Class | green only for an isolated restore of a platform database into a new cluster; amber for a tenant database, in place, or with traffic (the rules and limits in [`policy.yaml`](../policy.yaml) can raise it) |
| Owner | the on-call agent unless the policy says otherwise |

This page never overrides the policy. When they differ, the policy wins, and the runbook gets a fix.

## When

- Data is corrupt or wrongly changed in a platform database (metadata, SpiceDB, Zitadel) or a tenant database host, and the change cannot be undone with the journal or versions.
- For inspection only: restore into a new cluster that gets no traffic.

## How

1. Find the target time: the last moment before the damage, from the journal, the audit log and the database logs.
2. Call `database.restore` with `mode: new_cluster` first.
   - A platform database: green. A cluster with tenant data: amber, because the restore is a copy of tenant data.
   - The new cluster runs in the region of the target's cell. Another region is red for tenant data.
   - The cost counts in the daily spend limit. At most 2 restores a day per cell; then amber.
3. Compare the restored data with the current data only through `diagnostics.read`, with the restore's incident as the reason. You get pseudonyms and the hidden-value marker (decision 0005 B-2), never raw values. Nobody gets credentials for the new cluster.
4. Only if in-place is needed: `mode: in_place` (amber). The engine takes a restore point of the current state first, and computes the data loss window from the backup times. A restore to `latest` (a damaged cluster back to its last write) has a window of 0.
5. A loss window above 0, or a target older than 7 days, is red: the person decides.
6. The engine checks the loss window again just before the restore starts. If the newest backup aged or the window grew, the approval is void, and the request is decided again.

## How to check

- The restored cluster passes the checks of `backup.restore_test` (schema version, row counts, checksums of sample rows).
- In place: the applications work against it; the journal continues without gaps after the restore time.

## How to undo

- In place: restore to the restore point that the engine took before. That undo discards every write after the first restore, so its loss window is above 0 and it is **red**. Do not plan on an amber undo.
- New cluster: nothing to undo. The copy expires after 72 hours (lifecycle `restored-copy-expiry`). If an open incident names it as evidence, the lifecycle asks the person.

## Stop and escalate

- Tenant data may be lost or exposed: open a security or data incident and page the person.

## Tenant database restore points (card D-4)

A person restores one tenant database to one of its restore points (`restoreDatabase`), into a
new database next to it or in place. The steps below are for an operator when such a restore
does not end. Run the SQL on the control database as the platform owner (`ruum.system` on), and
on the data cluster as `ruum_dbhost`. Never copy a label or engine text into a ticket: IDs only.

### Settings

- `RUUM_DATABASE_RESTORE_POINT_CAP` (optional, default 64): live restore points per database,
  of every reason, with the staging copies of a running restore. It must be the same on every
  replica. Named (`manual`) points may fill a quarter of it (none below a cap of 4), so
  automatic safety points (`before_write_grant`, `before_migration`, `before_restore`) keep
  room. A restore starts only when its copies fit (in place: the safety point and a staging
  copy; new database: one copy); only a rollback may go one copy above the cap while it runs.
- Each point is a full copy of the database on the data host (a 100 MB database costs 100 MB per
  point). The sweep drops points older than 7 days, except the safety point of the newest restore.

- `RUUM_DATABASE_ORPHANS` (optional, default `report`): what the server does with engine databases
  that no `databases` row and no running job names. `report` counts and names them in the log every
  hour. `drop` also drops the ones that it is sure about: unknown in two looks an hour apart,
  without the mark of a database that was handed out, of a tenant that this platform knows, and of
  a node that is gone. The owner decides about `drop`.
  **Set it to `report` before you restore the platform database to an earlier time**, and keep it
  so until the list is empty or a person has checked it: every database that was made after that
  time looks unknown. The mark protects a database only once it is set: at its creation, copy or
  restore, or by the first hourly look of a release with card DBCOPY (also for older databases). A
  log line "has no mark" names one that is not protected yet. When several
  platforms use one data cluster, each lists the databases of the others.

### A restore that does not end

Queries answer `503 database_not_ready` while a restore job is unfinished. The sweeper (every 5
minutes, under the database's migration lock) finishes a job that no worker holds: it puts the
safety point back, and the database as it was then becomes the safety point in turn, so no write
is lost. A rollback that fails is retried; the log line is "the rollback of a failed restore
failed; it will be retried" with the restore, tenant and node IDs.

```sql
select id, tenant_id, node_id, target_node_id, in_place, created_at, before_point_id
from database_restores where finished_at is null order by created_at;
```

A job that stays here for more than 15 minutes needs a person: read the log lines of its ID.
Typical causes: the data cluster is full or down (fix that; the next sweep finishes the job), or
the safety point is gone (`database_restore_points.dropped_at` is set for `before_point_id`).
In the last case, do not mark the job finished by hand before you have checked the data of the
live database with the tenant; escalate.

### A preparation that stuck

`databases.restore_preparing = true` with no unfinished job means a process stopped while it took
the safety point. The sweep opens the database again and clears the flag. Check:

```sql
select tenant_id, node_id from databases where restore_preparing;
```

### A database closed to connections

A process that stopped inside a drain (a restore point, the swap of a restore) can leave the
database with `datallowconn = false`. The sweep and the recovery open it again under the
database's lifecycle lock. On the data cluster:

```sql
select datname from pg_database where not datallowconn and datname like 'd\_%';
```

A name that stays here and is a live database (`databases.engine_name`) for more than 15 minutes
needs a person. Do not open it by hand while a restore job of it is unfinished.

### A new database that failed

A restore into a new database that fails leaves that new node `failed` (reason `restore_failed`).
Its source is not changed. The person trashes the failed node; its engine database (if one was
made) goes with the purge. An in-place restore never ends `failed`: it ends restored, or rolled
back to its safety point, or stays unfinished (above).

### Copies that a stopped process left

Each snapshot and staging copy is registered in the live database's
`ruum_meta.restore_points` before it is made, and its row goes only after the copy is dropped. A
copy left by a stopped process or a failed drop stays registered, counts against the cap and is
dropped by the sweep after 7 days. After an in-place restore the database as it was before the
swap is the safety point; if it could not be marked as a snapshot (log line "the database before
the restore is kept unmarked"), it stays the safety point unmarked, and the earlier safety copy
stays registered until the sweep drops it. Nothing needs to be done by hand. A purge of a database drops its
registered copies; a purge that stopped half way can leave some (follow-up: a cluster-wide scan).

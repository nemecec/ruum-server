//! The in-memory [`SecretStore`]. One lock over all rows; each method reads and writes only the
//! rows of its tenant. A write appends its journal entry to the journal it was given.

use super::*;
use crate::journal::memory::MemoryJournal;
use crate::journal::{EventType, NewEntry};
use std::sync::Mutex;

type Key = (TenantId, NodeId, String);

#[derive(Default)]
struct State {
    rows: BTreeMap<Key, SecretRow>,
    values: Vec<(TenantId, NodeId, SealedValue)>,
    /// The floor of each app: the highest `max_version` and the summed revisions of its
    /// deleted rows ([`Change::Remove`]).
    floors: BTreeMap<(TenantId, NodeId), (i32, i64)>,
}

/// The in-memory store. With a journal, writes append their entries there.
pub struct MemorySecretStore {
    journal: Option<Arc<MemoryJournal>>,
    state: Mutex<State>,
}

impl MemorySecretStore {
    pub fn new(journal: Option<Arc<MemoryJournal>>) -> Self {
        Self {
            journal,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A new row of a declaration (no value yet).
pub(crate) fn new_row(tenant: TenantId, app: NodeId, d: &Declared) -> SecretRow {
    SecretRow {
        tenant_id: tenant,
        app_node_id: app,
        name: d.name.clone(),
        kind: d.kind,
        preview: false,
        generator: d.generator.clone(),
        rotate_days: d.rotate_days,
        overlap_hours: d.overlap_hours,
        version: None,
        set_at: None,
        rotated_at: None,
        next_rotation_at: None,
        set_by: None,
        changed_at: None,
        revision: 0,
        max_version: 0,
    }
}

/// Whether a write applies the declaration's options (generator, rotation) to the row: only a
/// live value and a schedule change do; a preview value never changes the live schedule (Kimi
/// re-check of W-4, new finding 1). A rotation reads its declaration under the live switch
/// ([`AppService::rotate_app_secret`], [`AppService::rotate_due_secrets`]), so the one it
/// applies is the live manifest's (Kimi re-check r1 of W-4, second round, finding 3).
pub(crate) fn follows_declaration(change: &Change) -> bool {
    matches!(
        change,
        Change::Value {
            environment: Environment::Live,
            ..
        } | Change::Unschedule
            | Change::Options
    )
}

/// A row without any value takes the declared kind (review of W-4, finding 2): a kind
/// conflict is then cleared by `deleteAppSecret`, as its hint says. `max_version` and the
/// revision stay, so a version is still never used twice.
pub(crate) fn adopt_kind(row: &mut SecretRow, d: &Declared) {
    row.kind = d.kind;
    row.preview = false;
    row.generator = d.generator.clone();
    row.rotate_days = d.rotate_days;
    row.overlap_hours = d.overlap_hours;
    row.next_rotation_at = None;
}

/// The schedule of [`Change::Options`]: `before` is the row's `rotate_days` and
/// `next_rotation_at` before the declaration was applied. A removed `rotate` keeps the
/// schedule: when it is due, the sweeper reads the live manifest and stops it without a
/// rotation. So no options write ever leaves a row unscheduled while the live manifest asks
/// for a rotation (a publish that failed and could not put the old options back; Kimi re-check
/// r1 of W-4, round 5).
pub(crate) fn reschedule(
    row: &mut SecretRow,
    before: (Option<i32>, Option<OffsetDateTime>),
    now: OffsetDateTime,
) {
    row.next_rotation_at = match (row.rotate_days, row.version) {
        (Some(days), Some(_)) if before.0 == Some(days) && before.1.is_some() => before.1,
        (Some(days), Some(_)) => Some(
            row.rotated_at.or(row.set_at).unwrap_or(now) + time::Duration::days(i64::from(days)),
        ),
        (None, Some(_)) => before.1,
        _ => None,
    };
}

/// Whether a write gives an entered secret its first live value (it then counts against
/// [`MAX_ENTERED_VALUES`]).
pub(crate) fn takes_entered_place(row: &SecretRow, change: &Change) -> bool {
    row.kind == SecretKind::Entered
        && row.version.is_none()
        && matches!(
            change,
            Change::Value {
                environment: Environment::Live,
                ..
            }
        )
}

/// A change of the live state that running instances must pick up: `changed_at` and the
/// revision that the sandbox sweep compares (card W-4).
pub(crate) fn bump(row: &mut SecretRow, now: OffsetDateTime) {
    row.changed_at = Some(now);
    row.revision += 1;
}

/// Sets the preview flag; its entry when it changed.
pub(crate) fn apply_preview(row: &mut SecretRow, p: bool, now: OffsetDateTime) -> Option<Value> {
    if row.preview == p {
        return None;
    }
    row.preview = p;
    bump(row, now);
    Some(preview_event(&row.name, p))
}

/// The options of a declaration on an existing row of the same kind.
pub(crate) fn follow_declaration(row: &mut SecretRow, d: &Declared) {
    if row.kind == SecretKind::Generated {
        row.generator = d.generator.clone();
        row.rotate_days = d.rotate_days;
        row.overlap_hours = d.overlap_hours;
        if d.rotate_days.is_none() {
            row.next_rotation_at = None;
        }
    }
}

#[async_trait]
impl SecretStore for MemorySecretStore {
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>> {
        let st = self.state();
        Ok(st
            .rows
            .iter()
            .filter(|((t, a, _), _)| *t == tenant && *a == app)
            .map(|(_, r)| r.clone())
            .collect())
    }

    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>> {
        let st = self.state();
        Ok(st
            .values
            .iter()
            .filter(|(t, a, _)| *t == tenant && *a == app)
            .map(|(_, _, v)| v.clone())
            .collect())
    }

    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow> {
        let tenant = ctx.tenant;
        let d = &w.declared;
        let now = crate::now();
        let mut st = self.state();
        let key = (tenant, app, d.name.clone());
        let mut row = match st.rows.get(&key) {
            Some(r) => r.clone(),
            // Only a value or a preview flag makes a row; the other changes have nothing to do.
            None if !makes_row(&w.change) => return Ok(new_row(tenant, app, d)),
            None => {
                // A new name takes a place of the app's limit (second review of W-4, B).
                let names = st
                    .rows
                    .keys()
                    .filter(|(t, a, _)| *t == tenant && *a == app)
                    .count();
                if names >= MAX_SECRET_NAMES {
                    return Err(too_many_names());
                }
                let mut r = new_row(tenant, app, d);
                r.max_version = st.floors.get(&(tenant, app)).map_or(0, |f| f.0);
                r
            }
        };
        // A prune leaves a row with a live value alone.
        if matches!(w.change, Change::Prune) && row.version.is_some() {
            return Ok(row);
        }
        // The checks come before any change, so a refused write changes nothing.
        if !matches!(w.change, Change::Postpone(_)) && row.kind != d.kind {
            let holds = row.version.is_some()
                || st
                    .values
                    .iter()
                    .any(|(t, a, v)| *t == tenant && *a == app && v.name == d.name);
            if holds {
                return Err(kind_conflict(&d.name, row.kind));
            }
            adopt_kind(&mut row, d);
        }
        if takes_entered_place(&row, &w.change) {
            let taken = st
                .rows
                .iter()
                .filter(|((t, a, n), r)| {
                    *t == tenant
                        && *a == app
                        && *n != d.name
                        && r.kind == SecretKind::Entered
                        && r.version.is_some()
                })
                .count();
            if taken >= MAX_ENTERED_VALUES {
                return Err(too_many_values());
            }
        }
        if let Some(at) = w.if_due
            && row.next_rotation_at != Some(at)
        {
            return Err(rotation_taken(&d.name));
        }
        if (w.also_preview.is_some() || matches!(w.change, Change::Preview(_)))
            && row.kind != SecretKind::Entered
        {
            return Err(kind_conflict(&d.name, row.kind));
        }
        if let Change::Value { version, .. } = &w.change
            && *version != row.max_version + 1
        {
            return Err(version_conflict(&d.name));
        }
        let before = (row.rotate_days, row.next_rotation_at);
        if follows_declaration(&w.change) {
            follow_declaration(&mut row, d);
        }
        let mut events: Vec<Value> = w.event.clone().into_iter().collect();
        match &w.change {
            Change::Value {
                environment,
                sealed,
                version,
                previous_until,
                rotated,
                next_rotation_at,
            } => {
                let version = *version;
                row.max_version = version;
                let env = *environment;
                let mine = |t: &TenantId, a: &NodeId, v: &SealedValue| {
                    *t == tenant && *a == app && v.name == d.name && v.environment == env
                };
                // An older previous value goes; the current one becomes the previous one.
                st.values
                    .retain(|(t, a, v)| !(mine(t, a, v) && v.expires_at.is_some()));
                match previous_until {
                    Some(until) => {
                        for (t, a, v) in st.values.iter_mut() {
                            if mine(t, a, v) && v.expires_at.is_none() {
                                v.expires_at = Some(*until);
                            }
                        }
                    }
                    None => st.values.retain(|(t, a, v)| !mine(t, a, v)),
                }
                st.values.push((
                    tenant,
                    app,
                    SealedValue {
                        name: d.name.clone(),
                        environment: env,
                        version,
                        sealed: sealed.clone(),
                        expires_at: None,
                    },
                ));
                if env == Environment::Live {
                    row.version = Some(version);
                    if *rotated {
                        row.rotated_at = Some(now);
                    } else {
                        row.set_at = Some(now);
                        row.rotated_at = None;
                    }
                    row.set_by = Some(ctx.actor);
                    bump(&mut row, now);
                    row.next_rotation_at = *next_rotation_at;
                }
            }
            Change::Preview(p) => events.extend(apply_preview(&mut row, *p, now)),
            Change::Unschedule => row.next_rotation_at = None,
            Change::Options => reschedule(&mut row, before, now),
            Change::Postpone(until) => row.next_rotation_at = Some(*until),
            Change::Remove | Change::Prune => {
                st.values
                    .retain(|(t, a, v)| !(*t == tenant && *a == app && v.name == d.name));
                row.version = None;
                row.set_at = None;
                row.rotated_at = None;
                row.next_rotation_at = None;
                bump(&mut row, now);
            }
        }
        let removed = matches!(w.change, Change::Remove | Change::Prune);
        if let Some(p) = w.also_preview {
            events.extend(apply_preview(&mut row, p, now));
        }
        if let Some(j) = &self.journal {
            for data in events {
                j.append(
                    ctx,
                    NewEntry {
                        node_id: Some(app),
                        revision: None,
                        event: EventType::AppSecretChanged,
                        data,
                    },
                )?;
            }
        }
        if removed {
            // The row goes; its counter and revision stay in the app's floor.
            st.rows.remove(&key);
            let floor = st.floors.entry((tenant, app)).or_default();
            floor.0 = floor.0.max(row.max_version);
            floor.1 += row.revision;
        } else {
            st.rows.insert(key, row.clone());
        }
        Ok(row)
    }

    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        let st = self.state();
        let rows: i64 = st
            .rows
            .iter()
            .filter(|((t, a, _), _)| *t == tenant && *a == app)
            .map(|(_, r)| r.revision)
            .sum();
        Ok(rows + st.floors.get(&(tenant, app)).map_or(0, |f| f.1))
    }

    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)> {
        let revision = self.revision(tenant, app).await?;
        let st = self.state();
        let versions = st
            .rows
            .iter()
            .filter(|((t, a, _), _)| *t == tenant && *a == app)
            .map(|(_, r)| i64::from(r.max_version))
            .sum();
        Ok((revision, versions))
    }

    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32> {
        Ok(self.state().floors.get(&(tenant, app)).map_or(0, |f| f.0))
    }

    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>> {
        let st = self.state();
        let mut due: Vec<(OffsetDateTime, Key)> = st
            .rows
            .iter()
            .filter_map(|(k, r)| {
                r.next_rotation_at
                    .filter(|t| *t <= now)
                    .map(|t| (t, k.clone()))
            })
            .collect();
        due.sort();
        Ok(due
            .into_iter()
            .take(limit as usize)
            .map(|(at, (t, a, n))| (t, a, n, at))
            .collect())
    }

    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut st = self.state();
        st.rows.retain(|(t, a, _), _| !(*t == tenant && *a == app));
        st.values.retain(|(t, a, _)| !(*t == tenant && *a == app));
        st.floors.remove(&(tenant, app));
        Ok(())
    }
}

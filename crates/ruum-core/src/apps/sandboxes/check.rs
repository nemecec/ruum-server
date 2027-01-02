//! A start that the platform tries itself and keeps from visitors until it is healthy (card
//! W-3f1; `docs/STEP3.md`, "Automatic rollback as built", the start check). The policy (when a
//! start is tried, what is recorded) is in [`crate::apps::rollback::check`]; here is the part that
//! touches the shared slot and the runtime.
//!
//! The start is the start of the instance that will serve, never a copy beside it: it takes the
//! shared slot as a visitor's request does (one claim, one place of the workspace, the same
//! [`SpecMaker`]), but it **keeps the claim** until the instance is healthy. The slot names an
//! instance only after that, so no replica can send a request to it before; every request meanwhile
//! gets `starting`.
//!
//! - **The claim is kept alive** ([`HeldStart::keep`]): its lease is renewed while the start runs.
//!   When the lease is lost the start stops, and its instance with it.
//! - **Nothing is left over.** Every way out except a healthy end (also a dropped future and a
//!   panic) ends in [`Holding::clean_up`]: a task of its own that waits for the runtime's answer to
//!   the start, stops the instance and then frees the slot. It counts as work of the server, so a
//!   server that stops waits for it. What a server that died leaves is an abandoned start, which the
//!   next start through the slot stops ([`Inner::stop_abandoned`]).
//! - **A verdict on the app is only what the app did**: it ended by itself ([`is_app_crash`]), or the
//!   driver says that its health check fails. Everything else says nothing on the app.

use super::*;
use crate::apps::deployments::runs::Working;
use tokio::time::Instant;

/// How many renewals one lease is long: two may fail in a row and the claim still holds.
const RENEWALS: u32 = 4;
/// How often the runtime is asked about the instance.
const ASK_EVERY: Duration = Duration::from_millis(500);
/// How long the end of a start waits for its instance to stop; the stop itself goes on.
const STOP_WAIT: Duration = Duration::from_secs(10);
/// The wait between two tries of a stop that failed: it doubles up to the second value.
const STOP_RETRY: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));
/// The tries of a stop. After them the slot's own rule for an abandoned start goes on with it.
const STOP_TRIES: u32 = 8;

/// What the live instance of a deployment does ([`SandboxDirectory::live_now`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveNow {
    /// It runs and passes its health check.
    Healthy(InstanceId),
    /// It starts, sleeps or is not healthy, another start holds the slot, or the app may not run
    /// now: nothing is started beside it.
    Busy,
    /// A usage cap stops the app.
    OverLimit,
    /// Nothing runs: a start may take the slot.
    Free(Free),
}

/// What a start takes the place of: the ended instance or the abandoned start of the slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Free {
    replaces: Option<Uuid>,
    abandoned: Option<Uuid>,
}

/// The answer of [`SandboxDirectory::hold_start`].
pub(crate) enum Hold {
    Held(Box<HeldStart>),
    /// Another start or another instance has the slot.
    Taken,
    /// The workspace has no free place.
    Full,
    /// The store did not answer, or what an abandoned start left cannot be stopped.
    Fault,
}

/// How a start that was tried ended. The text is a fixed code for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tried {
    /// Healthy, and healthy for the time asked for. The instance serves.
    Healthy,
    /// The app ended by itself or does not pass its health check.
    AppFailed(&'static str),
    /// No verdict on the app.
    NoVerdict(&'static str),
    /// The claim of the slot is lost, or the deployment does not serve any more: there is nothing to
    /// say about it.
    Lost(&'static str),
}

/// A claimed slot of a start that no visitor reaches ([`SandboxDirectory::hold_start`]).
pub(crate) struct HeldStart {
    dir: SandboxDirectory,
    q: UpstreamQuery,
    row: Arc<DeploymentRow>,
    holding: Holding,
}

/// The claim and what the runtime made under it, until both are given back.
struct Holding {
    inner: Arc<Inner>,
    key: Key,
    claim: SlotClaim,
    /// The start, in a task of its own: a runtime call that is cut off leaves it unknown what was
    /// made.
    start: Option<tokio::task::JoinHandle<std::result::Result<InstanceStatus, RuntimeError>>>,
    /// Counted until the slot is given back.
    working: Option<Working>,
    /// The slot names the instance, or is free again.
    settled: bool,
}

impl SandboxDirectory {
    /// Whether this directory can start instances.
    pub(crate) fn starts(&self) -> bool {
        self.inner.spec.is_some()
    }

    /// What the live instance of `q` does now, by the shared slot and the runtime. `counted`: the
    /// instance whose crash the caller counted already. An instance that the app ended is free to
    /// be replaced when its crash was counted or when a visitor's request might replace it too
    /// ([`Inner::may_replace`], which keeps the crash for the watcher); so no crash is ever lost.
    pub(crate) async fn live_now(
        &self,
        q: &UpstreamQuery,
        counted: Option<Uuid>,
    ) -> Result<LiveNow> {
        let inner = &self.inner;
        match self.record(q).await? {
            Record::Serves(_) => {}
            Record::NotRunning => return Ok(LiveNow::Busy),
            Record::OverLimit => return Ok(LiveNow::OverLimit),
        }
        let env = runtime_env(q.environment);
        let key = (q.tenant_id, q.deployment_id, env);
        let slot = inner
            .store
            .sandbox_slot(q.tenant_id, q.deployment_id, record_env(q.environment))
            .await?;
        let mut free = Free::default();
        if let Some(slot) = slot {
            if slot.pending.is_some() && slot.lease_live {
                return Ok(LiveNow::Busy);
            }
            free.abandoned = slot.pending;
            if let Some(id) = slot.instance.map(InstanceId) {
                match inner.driver.status(q.tenant_id, id).await {
                    Ok(st) if !same_identity(&st, q) => {
                        tracing::warn!(
                            target: "ruum::security",
                            event = "sandbox.identity_mismatch",
                            "the instance of a sandbox slot does not belong to its deployment"
                        );
                        return Ok(LiveNow::Busy);
                    }
                    Ok(st) => match st.state {
                        InstanceState::Running if healthy(&st) => {
                            return Ok(LiveNow::Healthy(id));
                        }
                        InstanceState::Running
                        | InstanceState::Starting
                        | InstanceState::ScaledToZero => return Ok(LiveNow::Busy),
                        InstanceState::Exited(exit)
                            if !inner.may_replace(&key, id, exit).await?
                                && (is_app_crash(exit) && counted != Some(id.0)) =>
                        {
                            return Ok(LiveNow::Busy);
                        }
                        InstanceState::Exited(_) | InstanceState::Stopped => {}
                    },
                    Err(RuntimeError::NotFound { .. }) => {}
                    Err(e) => return Err(Error::Internal(format!("runtime: {}", e.code()))),
                }
                free.replaces = Some(id.0);
            }
        }
        // An instance that the slot does not name (a start that lost its slot and is not stopped
        // yet): it may hold what the new one needs.
        let identity = crate::runtime::WorkloadIdentity {
            tenant: q.tenant_id,
            app: q.app_id,
            deployment: q.deployment_id,
            environment: env,
        };
        let others = inner
            .driver
            .instances_of(&identity)
            .await
            .map_err(|e| Error::Internal(format!("runtime: {}", e.code())))?;
        if others.iter().any(|i| Some(i.0) != free.abandoned) {
            return Ok(LiveNow::Busy);
        }
        Ok(LiveNow::Free(free))
    }

    /// Whether `id` still is the healthy instance of `q`.
    pub(crate) async fn still_healthy(&self, q: &UpstreamQuery, id: InstanceId) -> bool {
        matches!(
            self.inner.driver.status(q.tenant_id, id).await,
            Ok(st) if same_identity(&st, q) && healthy(&st)
        )
    }

    /// Takes the slot of `q` for a start that no visitor reaches, in the place of `free`. It takes a
    /// place of the workspace as a visitor's start does. `working` counts until the slot is given
    /// back.
    pub(crate) async fn hold_start(
        &self,
        q: &UpstreamQuery,
        row: DeploymentRow,
        free: Free,
        working: Working,
    ) -> Hold {
        let inner = &self.inner;
        let key = (q.tenant_id, q.deployment_id, runtime_env(q.environment));
        if let Some(pending) = free.abandoned
            && !inner
                .stop_abandoned(&key, InstanceId(pending), q.app_id)
                .await
        {
            return Hold::Fault;
        }
        // Before the claim: whichever way this future ends, the claim is given back. Giving back a
        // claim that did not win changes nothing (its token is its own).
        let mut holding = Holding {
            inner: inner.clone(),
            key,
            claim: SlotClaim {
                pending: Uuid::now_v7(),
                token: Uuid::now_v7(),
                lease: inner.lease,
                replaces: free.replaces,
                abandoned: free.abandoned,
            },
            start: None,
            working: Some(working),
            settled: false,
        };
        let answer = match inner.claim_slot(&key, holding.claim).await {
            Ok(None) => {
                if let Some(dead) = free.replaces {
                    // Requests here wait for this start instead of reporting the ended instance.
                    inner.drop_instance(&key, InstanceId(dead));
                }
                return Hold::Held(Box::new(HeldStart {
                    dir: self.clone(),
                    q: q.clone(),
                    row: Arc::new(row),
                    holding,
                }));
            }
            Ok(Some(_)) => Hold::Taken,
            Err(Flight::OverLimit) => Hold::Full,
            // The claim may be stored all the same.
            Err(_) => return Hold::Fault,
        };
        holding.settled = true;
        answer
    }
}

/// Whether the instance runs and passes its health check.
fn healthy(st: &InstanceStatus) -> bool {
    st.state == InstanceState::Running && !st.warming && st.health == Health::Healthy
}

impl HeldStart {
    /// Starts the instance and waits at most `wait` until it was healthy for `settled` without a
    /// break. Then it serves ([`Tried::Healthy`]); in every other case it is stopped and the slot is
    /// free again, also when this future is dropped.
    pub(crate) async fn run(mut self, wait: Duration, settled: Duration) -> Tried {
        let tried = self.try_start(wait, settled).await;
        if let Some(cleaned) = self.holding.clean_up() {
            // A short wait only: the stop goes on without it.
            let _ = tokio::time::timeout(STOP_WAIT, cleaned).await;
        }
        tried
    }

    async fn try_start(&mut self, wait: Duration, settled: Duration) -> Tried {
        let deadline = Instant::now() + wait;
        let (inner, key, claim) = (
            self.holding.inner.clone(),
            self.holding.key,
            self.holding.claim,
        );
        let (dir, q, row) = (self.dir.clone(), self.q.clone(), self.row.clone());
        let keep = Self::keep(&dir, &q, key, &claim);
        let watched = async {
            let Some((spec, rev)) = inner.claimed_spec(key, &claim, &row).await else {
                return Err(Tried::NoVerdict("no_spec"));
            };
            let pending = InstanceId(claim.pending);
            let driver = inner.driver.clone();
            let start = self.holding.start.insert(tokio::spawn(async move {
                driver.start_as(spec, pending).await
            }));
            let started = match start.await {
                Ok(Ok(st)) => st,
                Ok(Err(e)) => return Err(Tried::NoVerdict(e.code())),
                Err(_) => return Err(Tried::NoVerdict("start_stopped")),
            };
            inner.note_run(&row, false);
            if started.id != pending {
                // Nobody could find it after a crash of this server, as in `Inner::start_claimed`.
                tracing::warn!(target: "ruum::apps", "the runtime started a sandbox under another ID than the slot's; it stops");
                stop(&*inner.driver, key.0, started.id).await;
                return Err(Tried::NoVerdict("other_id"));
            }
            verdict(&inner, &q, started, settled).await.map(|()| rev)
        };
        let found = tokio::select! {
            biased;
            lost = keep => Err(lost),
            r = tokio::time::timeout_at(deadline, watched) => {
                r.unwrap_or(Err(Tried::NoVerdict("no_verdict_in_time")))
            }
        };
        let rev = match found {
            Ok(rev) => rev,
            Err(Tried::AppFailed(code)) => return self.app_failed(code).await,
            Err(other) => return other,
        };
        self.serve(rev).await
    }

    /// Keeps the claim until it is lost or the deployment may not run any more; it answers only then.
    async fn keep(dir: &SandboxDirectory, q: &UpstreamQuery, key: Key, claim: &SlotClaim) -> Tried {
        let inner = &dir.inner;
        let every = claim.lease / RENEWALS;
        // By this server's own clock, from before the claim's last renewal that passed: no one else
        // takes the slot before.
        let mut held_until = Instant::now() + claim.lease - every;
        loop {
            tokio::time::sleep(every).await;
            let at = Instant::now();
            let renewed = inner.store.renew_sandbox_start(
                key.0,
                key.1,
                record_env_of(key.2),
                claim.token,
                claim.lease,
            );
            match tokio::time::timeout(every, renewed).await {
                Ok(Ok(true)) => held_until = at + claim.lease - every,
                Ok(Ok(false)) => return Tried::Lost("slot_lost"),
                Ok(Err(_)) | Err(_) if Instant::now() >= held_until => {
                    return Tried::Lost("slot_not_renewed");
                }
                Ok(Err(e)) => {
                    tracing::warn!(target: "ruum::apps", tenant = %key.0, deployment = %key.1, error = %e, "could not renew the slot of a start check; it is tried again");
                }
                Err(_) => {}
            }
            // A fault of the store ends nothing here.
            match tokio::time::timeout(every, dir.record(q)).await {
                Ok(Ok(Record::NotRunning)) => return Tried::Lost("not_serving"),
                Ok(Ok(Record::OverLimit)) => return Tried::NoVerdict("over_cap"),
                Ok(Ok(Record::Serves(_)) | Err(_)) | Err(_) => {}
            }
        }
    }

    /// The app failed while the slot was held. That counts only when nobody had a reason to stop
    /// it: the instance of an app in the trash, over a cap or replaced is stopped by the platform, and
    /// a program that ends on a stop signal can read as a crash.
    async fn app_failed(&self, code: &'static str) -> Tried {
        let (key, claim) = (self.holding.key, self.holding.claim);
        let ours = self.holding.inner.store.renew_sandbox_start(
            key.0,
            key.1,
            record_env_of(key.2),
            claim.token,
            claim.lease,
        );
        match ours.await {
            Ok(true) => {}
            Ok(false) => return Tried::Lost("slot_lost"),
            Err(_) => return Tried::NoVerdict("store"),
        }
        match self.dir.record(&self.q).await {
            Ok(Record::Serves(_)) => Tried::AppFailed(code),
            Ok(Record::NotRunning) => Tried::Lost("not_serving"),
            Ok(Record::OverLimit) => Tried::NoVerdict("over_cap"),
            Err(_) => Tried::NoVerdict("store"),
        }
    }

    /// Gives the healthy instance to the slot: from now on it serves.
    async fn serve(&mut self, rev: Option<i64>) -> Tried {
        let (inner, key, claim) = (
            self.holding.inner.clone(),
            self.holding.key,
            self.holding.claim,
        );
        // Before the instance serves: a release or a stop in the meantime ends it here.
        if !inner.still_serves(&self.row).await {
            return Tried::Lost("not_serving");
        }
        let (_, epoch) = inner.current(&key);
        match inner
            .store
            .end_sandbox_start(
                key.0,
                key.1,
                record_env_of(key.2),
                claim.token,
                Some(claim.pending),
                rev,
            )
            .await
        {
            Ok(true) => {}
            Ok(false) => return Tried::Lost("slot_lost"),
            // Not known whether the slot names it: it stops.
            Err(_) => return Tried::NoVerdict("store"),
        }
        self.holding.settled = true;
        let id = InstanceId(claim.pending);
        // As in `Inner::start_claimed` (card TRASHSTOP): whoever stopped the app's instances a moment
        // ago did not see this one.
        if inner.refused_now(key.0, self.q.app_id, key.2).await {
            stop(&*inner.driver, key.0, id).await;
            inner.clear_shared(&key, id).await;
            return Tried::Lost("not_serving");
        }
        inner.adopt(&key, epoch, id, rev, self.q.app_id);
        Tried::Healthy
    }
}

/// Waits until the instance was healthy for `settled` without a break, or the runtime gives a reason
/// why it never will be.
async fn verdict(
    inner: &Inner,
    q: &UpstreamQuery,
    mut st: InstanceStatus,
    settled: Duration,
) -> std::result::Result<(), Tried> {
    let mut since: Option<Instant> = None;
    loop {
        if !same_identity(&st, q) {
            return Err(Tried::NoVerdict("identity"));
        }
        match st.state {
            InstanceState::Running if healthy(&st) => {
                if since.get_or_insert_with(Instant::now).elapsed() >= settled {
                    return Ok(());
                }
            }
            InstanceState::Running if st.health == Health::Unhealthy => {
                return Err(Tried::AppFailed("unhealthy"));
            }
            InstanceState::Running | InstanceState::Starting => since = None,
            InstanceState::Exited(exit) if is_app_crash(exit) => {
                return Err(Tried::AppFailed("crashed"));
            }
            // The platform ended it (a lost node, a launch that failed, a time limit).
            InstanceState::Exited(_) => return Err(Tried::NoVerdict("killed")),
            InstanceState::Stopped | InstanceState::ScaledToZero => {
                return Err(Tried::NoVerdict("stopped"));
            }
        }
        tokio::time::sleep(ASK_EVERY.min(settled)).await;
        st = match inner.driver.status(q.tenant_id, st.id).await {
            Ok(st) => st,
            Err(e) => return Err(Tried::NoVerdict(e.code())),
        };
    }
}

impl Holding {
    /// Stops what the start made and frees the slot, in a task of its own. `None` when there is
    /// nothing to give back.
    fn clean_up(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        if std::mem::replace(&mut self.settled, true) {
            return None;
        }
        let rt = tokio::runtime::Handle::try_current().ok()?;
        let (inner, key, claim) = (self.inner.clone(), self.key, self.claim);
        let (start, working) = (self.start.take(), self.working.take());
        Some(rt.spawn(async move {
            let _working = working;
            let pending = InstanceId(claim.pending);
            let mut gone = true;
            if let Some(start) = start {
                // First: a start that still runs would make the instance after the stop. A task that
                // ended already was asked before (`is_finished`), and is not asked again.
                if !start.is_finished() {
                    let _ = start.await;
                }
                gone = stop(&*inner.driver, key.0, pending).await;
            }
            let (tenant, deployment, env) = (key.0, key.1, record_env_of(key.2));
            let freed = if gone {
                inner
                    .store
                    .end_sandbox_start(tenant, deployment, env, claim.token, None, None)
                    .await
                    .map(drop)
            } else {
                // The next start stops it before it takes the slot.
                inner
                    .store
                    .abandon_sandbox_start(tenant, deployment, env, claim.token)
                    .await
            };
            if let Err(e) = freed {
                tracing::warn!(target: "ruum::apps", error = %e, "could not free the slot of a start check; its lease runs out");
            }
        }))
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        self.clean_up();
    }
}

/// Stops `id`, with more tries after a failure. False when the runtime never did.
async fn stop(driver: &dyn RuntimeDriver, tenant: TenantId, id: InstanceId) -> bool {
    let mut wait = STOP_RETRY.0;
    for left in (0..STOP_TRIES).rev() {
        match driver.stop(tenant, id).await {
            Ok(()) | Err(RuntimeError::NotFound { .. }) => return true,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", %tenant, code = e.code(), left, "could not stop the instance of a start check");
            }
        }
        if left > 0 {
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(STOP_RETRY.1);
        }
    }
    false
}

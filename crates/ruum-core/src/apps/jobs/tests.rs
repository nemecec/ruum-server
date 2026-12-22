use super::*;
use crate::apps::plan::AppPlanLimits;
use serde_json::json;

fn manifest(jobs: Value) -> Value {
    json!({ "runtime": "node22", "start": "node s.js", "jobs": jobs })
}

fn plan() -> AppPlanLimits {
    AppPlanLimits::of(crate::tenants::Plan::Team)
}

#[test]
fn a_manifest_says_what_is_wrong_with_a_schedule() {
    let check = |schedule: &str| {
        let m = manifest(json!({ "a_job": { "schedule": schedule, "path": "/jobs/a" } }));
        let r = crate::apps::manifest::validate(&m, &plan());
        r.problems
            .into_iter()
            .map(|p| (p.pointer, p.code))
            .collect::<Vec<_>>()
    };
    let at = |code: &str| vec![("/jobs/a_job/schedule".to_owned(), code.to_owned())];
    for good in [
        "0 3 * * *",
        "*/5 * * * *",
        "0,30 8-18 * * 1-5",
        "0 0 29 2 *",
    ] {
        assert_eq!(check(good), vec![], "{good}");
    }
    for often in ["* * * * *", "*/4 * * * *", "0,3 * * * *", "0,59 * * * *"] {
        assert_eq!(check(often), at("schedule_too_often"), "{often}");
    }
    for bad in ["61 * * * *", "0 24 * * *", "0 0 31 2 *", "*/0 * * * *"] {
        assert_eq!(check(bad), at("schedule_invalid"), "{bad}");
    }
    assert_eq!(check("@daily"), at("schema"));
}

#[test]
fn a_manifest_has_at_most_ten_jobs() {
    let jobs = |n: usize| {
        let all: serde_json::Map<String, Value> = (0..n)
            .map(|i| {
                let job = json!({ "schedule": "0 3 * * *", "path": "/x" });
                (format!("j{i}"), job)
            })
            .collect();
        crate::apps::manifest::validate(&manifest(Value::Object(all)), &plan()).valid
    };
    assert!(jobs(MAX_JOBS_PER_APP));
    assert!(!jobs(MAX_JOBS_PER_APP + 1));
}

#[test]
fn jobs_need_a_scheduler() {
    use crate::apps::deployments::fail_closed;
    let m = manifest(json!({ "a": { "schedule": "0 3 * * *", "path": "/a" } }));
    assert!(fail_closed(&m, true, true, false).is_err());
    assert!(fail_closed(&m, true, true, true).is_ok());
    // An app without jobs needs none.
    assert!(fail_closed(&manifest(json!({})), true, true, false).is_ok());
}

#[test]
fn entries_that_break_the_rules_do_not_run() {
    let jobs = jobs_of(&json!({
        "ok": { "schedule": "0 3 * * *", "path": "/ok", "timeout_seconds": 5000 },
        "often": { "schedule": "* * * * *", "path": "/x" },
        "never": { "schedule": "0 0 31 2 *", "path": "/x" },
        "relative": { "schedule": "0 3 * * *", "path": "x" },
        "default": { "schedule": "0 3 * * *", "path": "/d" },
    }));
    let got: Vec<_> = jobs.iter().map(|j| (j.name.as_str(), j.timeout)).collect();
    assert_eq!(got, [("default", DEFAULT_TIMEOUT), ("ok", MAX_TIMEOUT)]);
}

#[test]
fn the_credential_is_checked() {
    let store = || Arc::new(store::MemoryJobStore::default());
    let (token, other) = ("a".repeat(MIN_TOKEN_BYTES), "b".repeat(MIN_TOKEN_BYTES));
    let jobs = AppJobs::new(store(), SecretValue::new(token.clone())).unwrap();
    assert!(jobs.admits(&token));
    for bad in ["", other.as_str(), &token[1..]] {
        assert!(!jobs.admits(bad));
    }
    assert!(AppJobs::new(store(), SecretValue::new(&token[1..])).is_none());
    // Off: nobody is admitted.
    assert!(!JobService::new(&Services::in_memory()).admits(""));
}

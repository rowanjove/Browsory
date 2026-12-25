//! T22 (Q4) unified background job queue, capacity cap (32), coalescing, live cancellation,
//! restart orphan recovery, single-source failure isolation, and 30-min execution budget tests.

use app_lib::{
    database::{
        migrations::run_migrations,
        models::{SourceCollectionMode, SourceSyncStatus, SyncTriggerType},
        repository::{get_or_create_source, list_source_health_items, set_source_consent},
    },
    history::{
        batch_sync::sync_all_with_conn_budget, coordinator::SyncCoordinator,
        parser::unix_millis_to_webkit_micros,
    },
    process::jobs::{
        cancel_job, create_job, global_job_registry, list_jobs, recover_interrupted_jobs,
        JobRuntimeRegistry, JobSubmitOutcome, MAX_BACKGROUND_QUEUE_CAPACITY,
    },
};
use rusqlite::Connection;
use std::{fs, path::PathBuf, time::Duration};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("browsory-{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn job_registry_enforces_capacity_cap_coalesces_duplicates_and_propagates_live_cancel() {
    let registry = JobRuntimeRegistry::new();
    let mut handles = Vec::new();

    // Fill up to exact capacity 32.
    for idx in 0..MAX_BACKGROUND_QUEUE_CAPACITY {
        let key = format!("sync:source:{idx}");
        let outcome = registry
            .try_register(format!("job-{idx}"), Some(&key))
            .unwrap();
        match outcome {
            JobSubmitOutcome::Acquired(handle) => handles.push(handle),
            JobSubmitOutcome::Coalesced { .. } => panic!("unique key must acquire"),
        }
    }
    assert_eq!(registry.active_count(), MAX_BACKGROUND_QUEUE_CAPACITY);

    // 33rd unique job must be rejected with BUSY.
    let overflow = registry.try_register("job-overflow", Some("sync:source:999"));
    assert!(overflow.is_err());
    assert!(overflow.err().unwrap().to_string().contains("BUSY"));

    // Duplicate trigger for an active dedup key coalesces cleanly instead of stacking or erroring.
    let coalesced = registry
        .try_register("job-dup", Some("sync:source:0"))
        .unwrap();
    assert!(matches!(
        coalesced,
        JobSubmitOutcome::Coalesced { ref active_job_id } if active_job_id == "job-0"
    ));
    assert!(handles[0].take_coalesced_recheck());
    assert!(!handles[0].take_coalesced_recheck());

    // Live cancellation penetrates handle immediately.
    assert!(!handles[1].is_cancelled());
    assert!(registry.request_cancel("job-1"));
    assert!(handles[1].is_cancelled());

    drop(handles);
    assert_eq!(registry.active_count(), 0);
}

#[test]
fn cancel_job_and_restart_orphan_recovery_update_db_and_runtime_honestly() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();

    let live_id = create_job(&conn, "reconcile", "Reconcile Chrome", 100).unwrap();
    let _orphan_id = create_job(&conn, "sync", "Stale sync before crash", 10).unwrap();

    let live_handle = match global_job_registry()
        .try_register(&live_id, Some(&format!("test-live:{live_id}")))
        .unwrap()
    {
        JobSubmitOutcome::Acquired(h) => h,
        JobSubmitOutcome::Coalesced { .. } => panic!("must acquire"),
    };

    // Cancelling a running job flips its live token AND marks DB status `cancelling`.
    cancel_job(&conn, &live_id).unwrap();
    assert!(live_handle.is_cancelled());
    let jobs = list_jobs(&conn, 10).unwrap();
    let live_row = jobs.iter().find(|j| j.id == live_id).unwrap();
    assert_eq!(live_row.status, "cancelling");
    drop(live_handle);

    // Restart recovery marks all leftover `running`/`queued`/`cancelling` jobs as `interrupted`.
    let recovered = recover_interrupted_jobs(&conn).unwrap();
    assert_eq!(recovered, 2);
    let jobs_after = list_jobs(&conn, 10).unwrap();
    assert!(jobs_after.iter().all(|j| j.status == "interrupted"));
}

#[test]
fn coordinator_coalesces_concurrent_triggers_and_batch_sync_isolates_failures_and_budget() {
    let coord = SyncCoordinator::new();
    let lease = coord.try_acquire(SyncTriggerType::Manual).unwrap();
    assert!(coord.try_acquire(SyncTriggerType::Watcher).is_none());
    coord.mark_pending_recheck();
    coord.mark_pending_recheck();
    assert!(coord.take_pending_recheck());
    assert!(!coord.take_pending_recheck());
    drop(lease);

    // Single-source failure isolation + budget guard test.
    let dir = TempDir::new("t22-batch");
    let mut archive = Connection::open_in_memory().unwrap();
    run_migrations(&mut archive).unwrap();

    let missing_path = dir.0.join("missing_History");
    let good_path = dir.0.join("good_History");
    let now_ms = jiff::Timestamp::now().as_millisecond() - 5_000;
    {
        let browser = Connection::open(&good_path).unwrap();
        browser
            .execute_batch(
                "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
                 CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                    from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
                 INSERT INTO urls VALUES(1, 'https://healthy.example/ok', 'Healthy Source');",
            )
            .unwrap();
        browser
            .execute(
                "INSERT INTO visits VALUES(1, 1, ?1, 0, 1, 1000)",
                [unix_millis_to_webkit_micros(now_ms)],
            )
            .unwrap();
    }

    let s_bad = get_or_create_source(
        &archive,
        "chrome",
        "BrokenProfile",
        "auto",
        missing_path.to_str().unwrap(),
    )
    .unwrap();
    let s_good = get_or_create_source(
        &archive,
        "edge",
        "HealthyProfile",
        "auto",
        good_path.to_str().unwrap(),
    )
    .unwrap();
    set_source_consent(&archive, s_bad.id, SourceCollectionMode::Headless, false).unwrap();
    set_source_consent(&archive, s_good.id, SourceCollectionMode::Headless, false).unwrap();

    let results = sync_all_with_conn_budget(
        &mut archive,
        &dir.0,
        "scheduled",
        None,
        0,
        Some(Duration::from_secs(60)),
    )
    .unwrap();
    assert_eq!(results.len(), 2);
    let bad_res = results.iter().find(|r| r.source_id == s_bad.id).unwrap();
    let good_res = results.iter().find(|r| r.source_id == s_good.id).unwrap();
    assert_eq!(bad_res.status, SourceSyncStatus::Failed);
    assert_eq!(good_res.status, SourceSyncStatus::Success);
    assert_eq!(good_res.inserted_count, 1);

    // Health Center accurately distinguishes failed vs synced sources.
    let health = list_source_health_items(&archive).unwrap();
    assert_eq!(
        health
            .iter()
            .find(|h| h.source_id == s_bad.id)
            .unwrap()
            .health_status,
        "failed"
    );
    assert_eq!(
        health
            .iter()
            .find(|h| h.source_id == s_good.id)
            .unwrap()
            .health_status,
        "synced"
    );

    // Zero execution budget aborts cleanly before 30-min hard kill without claiming success.
    let budget_exceeded = sync_all_with_conn_budget(
        &mut archive,
        &dir.0,
        "scheduled",
        None,
        0,
        Some(Duration::from_nanos(0)),
    )
    .unwrap();
    assert!(budget_exceeded
        .iter()
        .all(|r| r.status == SourceSyncStatus::Failed
            && r.error.as_deref().is_some_and(|e| e.contains("30 分钟"))));
}

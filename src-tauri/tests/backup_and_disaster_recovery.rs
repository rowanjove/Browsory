//! T24 (Q5/Q6) encrypted backup trial-restore verification, backup health alerts,
//! and post-restore exclusion merge + privacy rule hardening + source re-consent tests.

use app_lib::{
    database::{
        models::SourceCollectionMode,
        procedure_m::compute_vault_data_digest,
        repository::{
            add_privacy_rule, delete_visits, get_or_create_source, get_source_by_id,
            set_source_consent,
        },
        sqlcipher::open_encrypted_database,
    },
    security::{
        backup::{
            capture_post_restore_carryover, execute_encrypted_backup, inspect_backup_health,
            restore_encrypted_backup_flow_with_carryover, verify_backup_copy,
        },
        envelope::{create_vault_envelope, KdfParameters, MIN_MEM_COST_KB},
        vault::VaultManager,
    },
};
use rusqlite::params;
use std::{fs, path::PathBuf};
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
fn trial_restore_verifies_backup_without_touching_live_db_and_health_reports_corruption() {
    let dir = TempDir::new("t24-trial");
    let kdf = KdfParameters {
        mem_cost_kb: MIN_MEM_COST_KB,
        time_cost: 1,
        parallelism: 1,
    };
    let (mut env, recovery_key, master_key) =
        create_vault_envelope("T24-Backup-Pass!", Some(kdf), 0).unwrap();
    env.recovery_key_confirmed = true;
    env.save_atomic(&dir.0).unwrap();

    let mut conn =
        open_encrypted_database(&dir.0.join("archive.db"), master_key.as_bytes(), true).unwrap();
    app_lib::database::migrations::run_migrations(&mut conn).unwrap();
    let src =
        get_or_create_source(&conn, "chrome", "Default", "auto", "C:\\Synth\\History").unwrap();
    set_source_consent(&conn, src.id, SourceCollectionMode::InApp, false).unwrap();
    conn.execute(
        "INSERT INTO urls(url, normalized_url, title, domain) VALUES('https://dr.example/a', 'https://dr.example/a', 'DR Page', 'dr.example')",
        [],
    )
    .unwrap();
    let uid = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
         VALUES(?1, ?2, 1, 1700000000000, 0, 0, 1000, 'evt-dr-1', 1700000000000)",
        params![src.id, uid],
    )
    .unwrap();

    let expected_digest = compute_vault_data_digest(&conn).unwrap();
    let backups_dir = dir.0.join("backups");
    let info = execute_encrypted_backup(
        &conn,
        &dir.0,
        &backups_dir,
        "manual",
        Some("T24 trial test"),
        &master_key,
        &env,
    )
    .unwrap();

    // 1. Backup health reports fresh backup (0 missing/corrupt, not overdue 24h).
    let health = inspect_backup_health(&conn, &dir.0).unwrap();
    assert_eq!(health.total_backups, 1);
    assert!(!health.is_overdue_24h);
    assert_eq!(health.missing_or_corrupt_count, 0);

    // 2. Trial restore verifies backup cleanly using recovery key (cross-machine path) without touching live DB!
    let live_before = fs::read(dir.0.join("archive.db")).unwrap();
    let report = verify_backup_copy(
        std::path::Path::new(&info.file_path),
        None,
        Some(&recovery_key),
        None,
        None,
    )
    .unwrap();
    assert!(report.valid);
    assert_eq!(report.digest, expected_digest);
    assert_eq!(report.digest.total_visits, 1);
    assert_eq!(fs::read(dir.0.join("archive.db")).unwrap(), live_before);

    // 3. Wrong password must fail closed on trial verify.
    assert!(verify_backup_copy(
        std::path::Path::new(&info.file_path),
        Some("Wrong-Pass!"),
        None,
        None,
        None,
    )
    .is_err());

    // 4. Corrupting the backup package is detected by BOTH verify_backup_copy and inspect_backup_health.
    let corrupt_path = backups_dir.join("corrupt.browsory-backup");
    fs::write(&corrupt_path, b"not-a-valid-zip-package").unwrap();
    assert!(verify_backup_copy(&corrupt_path, Some("T24-Backup-Pass!"), None, None, None).is_err());

    fs::write(&info.file_path, b"truncated").unwrap();
    let health_corrupt = inspect_backup_health(&conn, &dir.0).unwrap();
    assert_eq!(health_corrupt.missing_or_corrupt_count, 1);
    assert!(health_corrupt.is_overdue_24h);
}

#[test]
fn restore_with_carryover_merges_post_backup_exclusions_privacy_rules_and_pauses_sources() {
    let dir = TempDir::new("t24-carryover");
    let vault = VaultManager::new(dir.0.clone());
    let recovery = vault.create_vault("T24-Restore-Pass!").unwrap();
    vault.confirm_recovery_key(&recovery).unwrap();

    // Seed two visits and create backup T0.
    let (src_id, visit_to_delete_later) = vault
        .with_conn(|conn| {
            let src = get_or_create_source(conn, "chrome", "Default", "auto", "C:\\Synth\\History")?;
            set_source_consent(conn, src.id, SourceCollectionMode::Headless, false)?;
            conn.execute(
                "INSERT INTO urls(url, normalized_url, title, domain) VALUES('https://delete-after-backup.example/x', 'https://delete-after-backup.example/x', 'To Delete', 'delete-after-backup.example')",
                [],
            )?;
            let u1 = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO urls(url, normalized_url, title, domain) VALUES('https://keep-after-backup.example/y', 'https://keep-after-backup.example/y', 'To Keep', 'keep-after-backup.example')",
                [],
            )?;
            let u2 = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
                 VALUES(?1, ?2, 1, 1700000000000, 0, 0, 1000, 'evt-del-1', 1700000000000)",
                params![src.id, u1],
            )?;
            let v1 = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
                 VALUES(?1, ?2, 2, 1700000010000, 0, 0, 1000, 'evt-keep-2', 1700000010000)",
                params![src.id, u2],
            )?;
            Ok((src.id, v1))
        })
        .unwrap();

    let key = vault.master_key().unwrap();
    let env = vault.envelope().unwrap();
    let backup_info = vault
        .with_conn(|conn| {
            execute_encrypted_backup(
                conn,
                &dir.0,
                &dir.0.join("backups"),
                "manual",
                None,
                &key,
                &env,
            )
            .map_err(app_lib::error::AppError::System)
        })
        .unwrap();

    // After backup T0: user deletes visit #1 and adds a stricter hidden privacy rule!
    let carryover = vault
        .with_conn(|conn| {
            assert_eq!(delete_visits(conn, &[visit_to_delete_later])?, 1);
            add_privacy_rule(conn, "strict-post-backup.example", "hidden")?;
            capture_post_restore_carryover(conn)
        })
        .unwrap();

    // Restore backup T0 with carryover -> must merge post-backup exclusion, purge deleted visit #1,
    // keep stricter privacy rule, and pause sources for explicit re-consent!
    let mut replacement = None;
    let op = vault.begin_operation().unwrap();
    let (_restored_key, restored_env) = restore_encrypted_backup_flow_with_carryover(
        std::path::Path::new(&backup_info.file_path),
        &dir.0,
        Some("T24-Restore-Pass!"),
        None,
        Some(&key),
        Some(&env),
        Some(&carryover),
        || {
            replacement = Some(vault.begin_replacement(op).map_err(|e| e.to_string())?);
            Ok(())
        },
    )
    .unwrap();
    replacement.take().unwrap().finish_locked(restored_env);
    vault.unlock_with_password("T24-Restore-Pass!").unwrap();

    vault
        .with_conn(|conn| {
            // Deleted visit #1 must NOT resurrect from the older backup!
            let del_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM visits WHERE event_hash = 'evt-del-1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(del_count, 0, "post-backup deletion must not resurrect on restore");

            // Kept visit #2 must remain intact.
            let keep_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM visits WHERE event_hash = 'evt-keep-2'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(keep_count, 1);

            // Stricter privacy rule must be carried over.
            let rule_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM privacy_rules WHERE pattern = 'strict-post-backup.example' AND enabled = 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(rule_count, 1);

            // Continuous source must be paused and flagged needs_reconsent until user reviews!
            let restored_src = get_source_by_id(conn, src_id)?.unwrap();
            assert!(!restored_src.enabled);
            assert!(restored_src.needs_reconsent);
            assert_eq!(restored_src.collection_mode, SourceCollectionMode::Paused);
            Ok(())
        })
        .unwrap();
}

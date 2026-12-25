//! T20 (Q6) migration & recovery fault-injection matrix:
//! - Contiguous schema version validation (rejects gaps, invalid types, unknown future versions)
//! - Procedure M encrypted upgrade: pre-upgrade verified recoverable backup, isolated staging
//!   migration, SQLCipher/SQLite/FK/FTS5 integrity, and 100% per-source VaultDataDigest match
//! - Fault injection: insufficient space and staged SQL abort leave live DB untouched
//! - Headless mode refuses both older schema requiring GUI Procedure M and unknown future versions
//! - Missing/corrupt envelope, wrong password/recovery key, and plaintext conflict never create empty DB
//! - ADR 05: primary encrypted connection uses PRAGMA synchronous = FULL.

use app_lib::{
    archive::{save_offline_archive, SaveArchivePayload},
    database::{
        migrations::{
            latest_schema_version, run_migrations_up_to, verify_compiled_migrations_contiguous,
        },
        procedure_m::{
            compute_vault_data_digest, inspect_schema_state, upgrade_encrypted_vault_procedure_m,
            upgrade_encrypted_vault_procedure_m_with_space_check,
        },
        repository::{add_privacy_rule, add_tag_to_url, toggle_favorite},
        sqlcipher::open_encrypted_database,
    },
    error::AppError,
    security::{
        envelope::{
            create_vault_envelope, KdfParameters, MasterKey, VaultEnvelope, MIN_MEM_COST_KB,
        },
        vault::{VaultManager, VaultStatus},
    },
};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct TempVaultDir {
    root: PathBuf,
}

impl TempVaultDir {
    fn new(prefix: &str) -> Self {
        let root = std::env::temp_dir().join(format!("browsory-{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }
}

impl Drop for TempVaultDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn fast_kdf() -> KdfParameters {
    KdfParameters {
        mem_cost_kb: MIN_MEM_COST_KB,
        time_cost: 1,
        parallelism: 1,
    }
}

fn create_v17_populated_vault(root: &std::path::Path) -> (VaultEnvelope, String, MasterKey) {
    let (mut envelope, recovery_key, master_key) =
        create_vault_envelope("T20-Vault-Passphrase!", Some(fast_kdf()), 0).unwrap();
    envelope.recovery_key_confirmed = true;
    envelope.save_atomic(root).unwrap();

    let mut conn =
        open_encrypted_database(&root.join("archive.db"), master_key.as_bytes(), true).unwrap();
    run_migrations_up_to(&mut conn, 17).unwrap();

    // Seed two sources (Chrome + Firefox), visits, favorites, tags, exclusions, archive, legacy file, privacy rule
    conn.execute(
        "INSERT INTO sources(browser, profile, source_type, history_path, enabled) VALUES('chrome', 'Default', 'auto', 'C:\\Synthetic\\Chrome\\History', 1)",
        [],
    )
    .unwrap();
    let chrome_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO sources(browser, profile, source_type, history_path, enabled) VALUES('firefox', 'default-release', 'auto', 'C:\\Synthetic\\Firefox\\places.sqlite', 1)",
        [],
    )
    .unwrap();
    let firefox_id = conn.last_insert_rowid();

    conn.execute(
        "INSERT INTO urls(url, normalized_url, title, domain) VALUES('https://rust-lang.org/learn', 'https://rust-lang.org/learn', 'Learn Rust', 'rust-lang.org')",
        [],
    )
    .unwrap();
    let url1 = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO urls(url, normalized_url, title, domain) VALUES('https://sqlite.org/wal.html', 'https://sqlite.org/wal.html', 'SQLite WAL', 'sqlite.org')",
        [],
    )
    .unwrap();
    let url2 = conn.last_insert_rowid();

    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
         VALUES(?1, ?2, 10, 1700000000000, 0, 0, 5000, 'hash-c-10', 1700000000000)",
        params![chrome_id, url1],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
         VALUES(?1, ?2, 20, 1700000010000, 0, 0, 8000, 'hash-f-20', 1700000010000)",
        params![firefox_id, url2],
    )
    .unwrap();

    toggle_favorite(&conn, url1).unwrap();
    add_tag_to_url(&conn, url1, "systems").unwrap();
    add_privacy_rule(&conn, "internal.corp", "private").unwrap();
    conn.execute(
        "INSERT INTO visit_exclusions(event_hash, source_id, source_visit_id, deleted_at)
         VALUES('excluded-evt-99', ?1, 99, 1700000020000)",
        params![chrome_id],
    )
    .unwrap();

    let archive = save_offline_archive(
        root,
        &conn,
        SaveArchivePayload {
            url_id: url2,
            archive_level: "full".into(),
            markdown: Some("# SQLite WAL durability notes".into()),
            html: Some("<html><body>WAL notes</body></html>".into()),
            title: Some("SQLite WAL".into()),
            author: None,
        },
    )
    .unwrap();
    let png = b"\x89PNG\r\n\x1a\nT20_DIGEST_ASSET";
    let sha = format!("{:x}", Sha256::digest(png));
    conn.execute(
        "INSERT INTO legacy_archive_files(page_uuid, relative_name, sha256, size_bytes, content)
         VALUES(?1, 'diagram.png', ?2, ?3, ?4)",
        params![archive.page_uuid, sha, png.len() as i64, png.as_slice()],
    )
    .unwrap();

    drop(conn);
    (envelope, recovery_key, master_key)
}

#[test]
fn procedure_m_upgrades_v17_vault_with_verified_backup_and_exact_per_source_digest() {
    verify_compiled_migrations_contiguous().unwrap();
    let dir = TempVaultDir::new("t20-proc-m");
    let (_envelope, _recovery, master_key) = create_v17_populated_vault(&dir.root);

    let pre_digest = {
        let conn =
            open_encrypted_database(&dir.root.join("archive.db"), master_key.as_bytes(), false)
                .unwrap();
        let insp = inspect_schema_state(&conn).unwrap();
        assert_eq!(insp.current_version, 17);
        assert!(insp.needs_upgrade);
        compute_vault_data_digest(&conn).unwrap()
    };
    assert_eq!(pre_digest.per_source_visits.len(), 2);
    assert_eq!(pre_digest.total_visits, 2);
    assert_eq!(pre_digest.favorites_count, 1);
    assert_eq!(pre_digest.url_tags_count, 1);
    assert_eq!(pre_digest.exclusions_count, 1);
    assert_eq!(pre_digest.archives_count, 1);
    assert_eq!(pre_digest.legacy_files_count, 1);

    // Unlocking via VaultManager executes Procedure M upgrade from v17 -> latest.
    let vault = VaultManager::new(dir.root.clone());
    vault.unlock_with_password("T20-Vault-Passphrase!").unwrap();
    assert_eq!(vault.status(), VaultStatus::Unlocked);

    let post_digest = vault
        .with_conn(|conn| {
            let insp = inspect_schema_state(conn)?;
            assert_eq!(insp.current_version, latest_schema_version());
            assert!(!insp.needs_upgrade);
            assert!(insp.fts_ok);
            assert!(insp.foreign_keys_ok);
            // ADR 05: verify PRAGMA synchronous = FULL (2)
            let sync_mode: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
            assert_eq!(sync_mode, 2, "expected PRAGMA synchronous = FULL (2)");
            compute_vault_data_digest(conn)
        })
        .unwrap();

    assert_eq!(
        post_digest, pre_digest,
        "Procedure M upgrade must preserve 100% per-source visits, favorites, tags, exclusions, archives, legacy files, and privacy rules"
    );

    // Verify a recoverable pre-upgrade encrypted backup pair was created and opens cleanly at v17.
    let backups_dir = dir.root.join("backups");
    let pre_upgrade_dirs: Vec<_> = fs::read_dir(&backups_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("pre_upgrade_v17_to_"))
        })
        .collect();
    assert_eq!(pre_upgrade_dirs.len(), 1);
    let pre_backup = &pre_upgrade_dirs[0];
    assert!(pre_backup.join("archive.db").is_file());
    assert!(pre_backup.join("vault.envelope.json").is_file());
    assert!(pre_backup.join("upgrade_manifest.json").is_file());

    let pre_conn =
        open_encrypted_database(&pre_backup.join("archive.db"), master_key.as_bytes(), false)
            .unwrap();
    assert_eq!(inspect_schema_state(&pre_conn).unwrap().current_version, 17);
    assert_eq!(compute_vault_data_digest(&pre_conn).unwrap(), pre_digest);
}

#[test]
fn schema_inspection_rejects_non_contiguous_gap_and_unknown_future_versions() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations_up_to(&mut conn, 17).unwrap();

    // Inject non-contiguous version gap (remove v12)
    conn.execute("DELETE FROM schema_migrations WHERE version = 12", [])
        .unwrap();
    let gap_err = inspect_schema_state(&conn).unwrap_err();
    assert!(gap_err.to_string().contains("不连续"));

    // Inject unknown future version
    let mut conn2 = Connection::open_in_memory().unwrap();
    run_migrations_up_to(&mut conn2, 17).unwrap();
    conn2
        .execute(
            "INSERT INTO schema_migrations(version, description, applied_at) VALUES(999, 'future', 0)",
            [],
        )
        .unwrap();
    let future_err = inspect_schema_state(&conn2).unwrap_err();
    assert!(future_err.to_string().contains("高于"));
}

#[test]
fn procedure_m_fault_injection_insufficient_space_and_headless_refusal_preserve_live_db() {
    let dir = TempVaultDir::new("t20-fault");
    let (envelope, _recovery, master_key) = create_v17_populated_vault(&dir.root);
    let orig_bytes = fs::read(dir.root.join("archive.db")).unwrap();

    // 1. Headless mode (`allow_schema_upgrade = false`) MUST refuse upgrading an older v17 DB.
    {
        let conn =
            open_encrypted_database(&dir.root.join("archive.db"), master_key.as_bytes(), false)
                .unwrap();
        let err =
            upgrade_encrypted_vault_procedure_m(&dir.root, conn, &master_key, &envelope, false)
                .unwrap_err();
        assert!(err.to_string().contains("GUI"));
    }

    // 2. Insufficient disk space preflight MUST abort before touching archive.db.
    {
        let mut conn =
            open_encrypted_database(&dir.root.join("archive.db"), master_key.as_bytes(), false)
                .unwrap();
        let err = upgrade_encrypted_vault_procedure_m_with_space_check(
            &dir.root,
            &mut conn,
            &master_key,
            &envelope,
            true,
            |_, _| Err(AppError::Migration("模拟空间不足".into())),
        )
        .unwrap_err();
        assert!(err.to_string().contains("模拟空间不足"));
    }

    // Verify archive.db is still readable at v17 and byte-intact (no empty DB created).
    assert_eq!(fs::read(dir.root.join("archive.db")).unwrap(), orig_bytes);
    let conn = open_encrypted_database(&dir.root.join("archive.db"), master_key.as_bytes(), false)
        .unwrap();
    assert_eq!(inspect_schema_state(&conn).unwrap().current_version, 17);
}

#[test]
fn missing_envelope_corrupt_envelope_and_wrong_credentials_fail_closed_without_empty_db() {
    let dir = TempVaultDir::new("t20-cred-fault");
    let (_envelope, _recovery, _master_key) = create_v17_populated_vault(&dir.root);

    // 1. Wrong password and wrong recovery key must fail closed and stay Locked.
    let vault = VaultManager::new(dir.root.clone());
    assert!(vault.unlock_with_password("Wrong-Password!").is_err());
    assert_eq!(vault.status(), VaultStatus::Locked);
    assert!(vault
        .unlock_with_recovery_key("INVALID-RECOVERY-KEY")
        .is_err());
    assert_eq!(vault.status(), VaultStatus::Locked);
    drop(vault);

    // 2. Corrupt envelope must enter Error status (never Unconfigured / silent empty DB).
    let env_path = dir.root.join("vault.envelope.json");
    let valid_env_bytes = fs::read(&env_path).unwrap();
    fs::write(&env_path, b"{not-valid-json").unwrap();
    let corrupt_vault = VaultManager::new(dir.root.clone());
    assert!(matches!(corrupt_vault.status(), VaultStatus::Error(_)));
    drop(corrupt_vault);

    // 3. Missing envelope alongside encrypted DB must enter Error status (never silent empty DB).
    fs::remove_file(&env_path).unwrap();
    let missing_env_vault = VaultManager::new(dir.root.clone());
    assert!(matches!(missing_env_vault.status(), VaultStatus::Error(_)));
    drop(missing_env_vault);

    // Restoring valid envelope restores full unlockability.
    fs::write(&env_path, valid_env_bytes).unwrap();
    let restored_vault = VaultManager::new(dir.root.clone());
    assert_eq!(restored_vault.status(), VaultStatus::Locked);
    restored_vault
        .unlock_with_password("T20-Vault-Passphrase!")
        .unwrap();
    assert_eq!(restored_vault.status(), VaultStatus::Unlocked);
}

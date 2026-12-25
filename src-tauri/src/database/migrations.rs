use rusqlite::{params, Connection, Transaction};
use tracing::info;

use crate::error::AppResult;

struct Migration {
    version: i32,
    description: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        description: "Initial schema: sources, urls, visits, fts5, import_jobs, settings",
        sql: r#"
        -- 1. Sources table
        CREATE TABLE IF NOT EXISTS sources (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            browser TEXT NOT NULL,
            profile TEXT NOT NULL,
            source_type TEXT NOT NULL,
            history_path TEXT NOT NULL,
            db_fingerprint TEXT,
            last_visit_id INTEGER DEFAULT 0,
            last_visit_time INTEGER DEFAULT 0,
            last_sync_at INTEGER,
            enabled INTEGER NOT NULL DEFAULT 1,
            UNIQUE(browser, profile, history_path)
        );

        -- 2. URLs table
        CREATE TABLE IF NOT EXISTS urls (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url TEXT UNIQUE NOT NULL,
            title TEXT,
            domain TEXT,
            normalized_url TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_urls_domain ON urls(domain);
        CREATE INDEX IF NOT EXISTS idx_urls_normalized ON urls(normalized_url);

        -- 3. Visits table
        CREATE TABLE IF NOT EXISTS visits (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE RESTRICT,
            source_visit_id INTEGER NOT NULL,
            visit_time INTEGER NOT NULL,
            transition INTEGER DEFAULT 0,
            from_visit INTEGER DEFAULT 0,
            visit_duration INTEGER DEFAULT 0,
            event_hash TEXT UNIQUE NOT NULL,
            imported_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_visits_time_id ON visits(visit_time DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_visits_source_time ON visits(source_id, visit_time DESC);
        CREATE INDEX IF NOT EXISTS idx_visits_url_id ON visits(url_id);

        -- 4. URLs Full-Text Search table
        CREATE VIRTUAL TABLE IF NOT EXISTS urls_fts USING fts5(
            title,
            url,
            domain,
            content='urls',
            content_rowid='id'
        );

        -- Triggers to synchronize urls with urls_fts
        CREATE TRIGGER IF NOT EXISTS urls_ai AFTER INSERT ON urls BEGIN
            INSERT INTO urls_fts(rowid, title, url, domain) VALUES (new.id, new.title, new.url, new.domain);
        END;

        CREATE TRIGGER IF NOT EXISTS urls_ad AFTER DELETE ON urls BEGIN
            INSERT INTO urls_fts(urls_fts, rowid, title, url, domain) VALUES('delete', old.id, old.title, old.url, old.domain);
        END;

        CREATE TRIGGER IF NOT EXISTS urls_au AFTER UPDATE ON urls BEGIN
            INSERT INTO urls_fts(urls_fts, rowid, title, url, domain) VALUES('delete', old.id, old.title, old.url, old.domain);
            INSERT INTO urls_fts(rowid, title, url, domain) VALUES (new.id, new.title, new.url, new.domain);
        END;

        -- 5. Import Jobs table
        CREATE TABLE IF NOT EXISTS import_jobs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id INTEGER REFERENCES sources(id) ON DELETE SET NULL,
            started_at INTEGER NOT NULL,
            finished_at INTEGER,
            read_count INTEGER DEFAULT 0,
            inserted_count INTEGER DEFAULT 0,
            duplicate_count INTEGER DEFAULT 0,
            failed_count INTEGER DEFAULT 0,
            status TEXT NOT NULL,
            error TEXT
        );

        -- 6. Settings table
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        INSERT OR IGNORE INTO settings (key, value) VALUES ('language', 'zh-CN');
        INSERT OR IGNORE INTO settings (key, value) VALUES ('theme', 'system');
        "#,
    },
    Migration {
        version: 2,
        description: "Add app_security, privacy_rules, and backups tables",
        sql: r#"
        -- 7. App Security table
        CREATE TABLE IF NOT EXISTS app_security (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            pin_enabled INTEGER NOT NULL DEFAULT 0,
            pin_salt TEXT,
            pin_hash TEXT,
            auto_lock_minutes INTEGER NOT NULL DEFAULT 15,
            lock_on_minimize INTEGER NOT NULL DEFAULT 0,
            lock_on_sleep INTEGER NOT NULL DEFAULT 1,
            failed_attempts INTEGER NOT NULL DEFAULT 0,
            locked_until INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        INSERT OR IGNORE INTO app_security (id, pin_enabled, auto_lock_minutes, lock_on_minimize, lock_on_sleep, failed_attempts, locked_until, updated_at)
        VALUES (1, 0, 15, 0, 1, 0, 0, 0);

        -- 8. Privacy Rules table
        CREATE TABLE IF NOT EXISTS privacy_rules (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            pattern TEXT UNIQUE NOT NULL,
            rule_type TEXT NOT NULL DEFAULT 'private',
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL
        );

        INSERT OR IGNORE INTO privacy_rules (pattern, rule_type, enabled, created_at)
        VALUES ('localhost', 'private', 1, 0);
        INSERT OR IGNORE INTO privacy_rules (pattern, rule_type, enabled, created_at)
        VALUES ('127.0.0.1', 'private', 1, 0);
        INSERT OR IGNORE INTO privacy_rules (pattern, rule_type, enabled, created_at)
        VALUES ('*.local', 'private', 1, 0);

        -- 9. Backups table
        CREATE TABLE IF NOT EXISTS backups (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_name TEXT NOT NULL,
            file_path TEXT NOT NULL,
            file_size_bytes INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'success',
            notes TEXT
        );

        -- Additional default settings
        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_strategy', 'on_change');
        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_on_startup_unlock', '1');
        "#,
    },
    Migration {
        version: 3,
        description: "Add tags, url_tags, and favorites tables",
        sql: r#"
        -- 10. Tags & Bookmarks
        CREATE TABLE IF NOT EXISTS tags (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT UNIQUE NOT NULL,
            color TEXT,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS url_tags (
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
            tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
            created_at INTEGER NOT NULL,
            PRIMARY KEY(url_id, tag_id)
        );

        CREATE TABLE IF NOT EXISTS favorites (
            url_id INTEGER PRIMARY KEY REFERENCES urls(id) ON DELETE CASCADE,
            created_at INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_url_tags_tag ON url_tags(tag_id);
        CREATE INDEX IF NOT EXISTS idx_favorites_time ON favorites(created_at DESC);
        "#,
    },
    Migration {
        version: 4,
        description: "Add master_key_envelope table for Argon2id and Master Key envelope",
        sql: r#"
        CREATE TABLE IF NOT EXISTS master_key_envelope (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            envelope_json TEXT NOT NULL,
            recovery_key_hash TEXT,
            updated_at INTEGER NOT NULL
        );
        "#,
    },
    Migration {
        version: 5,
        description: "Add smart_collections table",
        sql: r#"
        CREATE TABLE IF NOT EXISTS smart_collections (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            query TEXT NOT NULL,
            filter_json TEXT,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_smart_collections_name ON smart_collections(name);
        "#,
    },
    Migration {
        version: 6,
        description: "Add page_embeddings table for semantic search",
        sql: r#"
        CREATE TABLE IF NOT EXISTS page_embeddings (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
            text_sample TEXT NOT NULL,
            embedding BLOB NOT NULL,
            dimension INTEGER NOT NULL,
            model TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            UNIQUE(url_id, model)
        );
        CREATE INDEX IF NOT EXISTS idx_page_embeddings_url ON page_embeddings(url_id);
        CREATE INDEX IF NOT EXISTS idx_page_embeddings_model ON page_embeddings(model);
        "#,
    },
    Migration {
        version: 7,
        description: "Add topics and url_topics tables for interest intelligence",
        sql: r#"
        CREATE TABLE IF NOT EXISTS topics (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT UNIQUE NOT NULL,
            category TEXT NOT NULL,
            icon TEXT,
            color TEXT,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS url_topics (
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
            topic_id INTEGER NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
            confidence REAL NOT NULL DEFAULT 1.0,
            PRIMARY KEY (url_id, topic_id)
        );
        CREATE INDEX IF NOT EXISTS idx_url_topics_topic ON url_topics(topic_id);
        "#,
    },
    Migration {
        version: 8,
        description: "Add link_health table for archive verification",
        sql: r#"
        CREATE TABLE IF NOT EXISTS link_health (
            url_id INTEGER PRIMARY KEY REFERENCES urls(id) ON DELETE CASCADE,
            status_code INTEGER,
            is_alive INTEGER NOT NULL DEFAULT 1,
            last_checked_at INTEGER NOT NULL,
            error_message TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_link_health_status ON link_health(is_alive);
        "#,
    },
    Migration {
        version: 9,
        description:
            "Add index on visits(url_id) to eliminate full-table scans during aggregation and joins",
        sql: r#"
        CREATE INDEX IF NOT EXISTS idx_visits_url_id ON visits(url_id);
        "#,
    },
    Migration {
        version: 10,
        description: "Add page_contents and page_contents_fts for full-text article archive",
        sql: r#"
        CREATE TABLE IF NOT EXISTS page_contents (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
            title TEXT,
            author TEXT,
            description TEXT,
            markdown TEXT,
            plain_text TEXT NOT NULL,
            word_count INTEGER DEFAULT 0,
            extracted_at INTEGER NOT NULL,
            UNIQUE(url_id)
        );
        CREATE INDEX IF NOT EXISTS idx_page_contents_url ON page_contents(url_id);

        CREATE VIRTUAL TABLE IF NOT EXISTS page_contents_fts USING fts5(
            title,
            author,
            description,
            plain_text,
            content='page_contents',
            content_rowid='id'
        );

        CREATE TRIGGER IF NOT EXISTS page_contents_ai AFTER INSERT ON page_contents BEGIN
            INSERT INTO page_contents_fts(rowid, title, author, description, plain_text)
            VALUES (new.id, new.title, new.author, new.description, new.plain_text);
        END;

        CREATE TRIGGER IF NOT EXISTS page_contents_ad AFTER DELETE ON page_contents BEGIN
            INSERT INTO page_contents_fts(page_contents_fts, rowid, title, author, description, plain_text)
            VALUES ('delete', old.id, old.title, old.author, old.description, old.plain_text);
        END;

        CREATE TRIGGER IF NOT EXISTS page_contents_au AFTER UPDATE ON page_contents BEGIN
            INSERT INTO page_contents_fts(page_contents_fts, rowid, title, author, description, plain_text)
            VALUES ('delete', old.id, old.title, old.author, old.description, old.plain_text);
            INSERT INTO page_contents_fts(rowid, title, author, description, plain_text)
            VALUES (new.id, new.title, new.author, new.description, new.plain_text);
        END;
        "#,
    },
    Migration {
        version: 11,
        description:
            "Add offline_archives and background_jobs tables for Milestone G offline archive",
        sql: r#"
        CREATE TABLE IF NOT EXISTS offline_archives (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
            page_uuid TEXT NOT NULL UNIQUE,
            archive_level TEXT NOT NULL DEFAULT 'content',
            relative_path TEXT NOT NULL,
            title TEXT,
            domain TEXT,
            has_markdown INTEGER NOT NULL DEFAULT 0,
            has_snapshot_html INTEGER NOT NULL DEFAULT 0,
            has_screenshot INTEGER NOT NULL DEFAULT 0,
            size_bytes INTEGER NOT NULL DEFAULT 0,
            archived_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_offline_archives_url ON offline_archives(url_id);
        CREATE INDEX IF NOT EXISTS idx_offline_archives_uuid ON offline_archives(page_uuid);
        CREATE INDEX IF NOT EXISTS idx_offline_archives_time ON offline_archives(archived_at DESC);

        CREATE TABLE IF NOT EXISTS background_jobs (
            id TEXT PRIMARY KEY,
            job_type TEXT NOT NULL,
            title TEXT NOT NULL,
            status TEXT NOT NULL,
            progress_current INTEGER NOT NULL DEFAULT 0,
            progress_total INTEGER NOT NULL DEFAULT 0,
            message TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_background_jobs_status ON background_jobs(status, updated_at DESC);
        "#,
    },
    Migration {
        version: 12,
        description: "Add encrypted content storage columns to offline_archives table",
        sql: r#"
        ALTER TABLE offline_archives ADD COLUMN markdown_content TEXT;
        ALTER TABLE offline_archives ADD COLUMN snapshot_html_compressed BLOB;
        "#,
    },
    Migration {
        version: 13,
        description:
            "Preserve and verify every legacy offline archive file inside encrypted storage",
        sql: r#"
        CREATE TABLE IF NOT EXISTS legacy_archive_files (
            page_uuid TEXT NOT NULL,
            relative_name TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            content BLOB NOT NULL,
            PRIMARY KEY(page_uuid, relative_name)
        );
        CREATE TABLE IF NOT EXISTS legacy_archive_migrations (
            page_uuid TEXT PRIMARY KEY,
            manifest_sha256 TEXT NOT NULL,
            file_count INTEGER NOT NULL,
            total_bytes INTEGER NOT NULL,
            verified_at INTEGER NOT NULL
        );
        "#,
    },
    Migration {
        version: 14,
        description: "Default configurable non-public IP and local-host AI exclusion",
        sql: "INSERT INTO privacy_rules(pattern,rule_type,enabled,created_at) SELECT 'ip:non-public','private',1,0 WHERE NOT EXISTS(SELECT 1 FROM privacy_rules WHERE lower(pattern)='ip:non-public');",
    },
    Migration {
        version: 15,
        description: "Add covering visits(url_id, visit_time) index and refresh SQLite query planner statistics",
        sql: r#"
        CREATE INDEX IF NOT EXISTS idx_visits_url_time ON visits(url_id, visit_time DESC);
        ANALYZE;
        "#,
    },
    Migration {
        version: 16,
        description: "Add auto_sync_runs table, import_jobs trigger lineage, and default auto_sync settings",
        sql: r#"
        CREATE TABLE IF NOT EXISTS auto_sync_runs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            run_uuid TEXT UNIQUE NOT NULL,
            trigger_type TEXT NOT NULL,
            started_at INTEGER NOT NULL,
            finished_at INTEGER,
            status TEXT NOT NULL,
            sources_total INTEGER NOT NULL DEFAULT 0,
            sources_succeeded INTEGER NOT NULL DEFAULT 0,
            sources_skipped INTEGER NOT NULL DEFAULT 0,
            sources_failed INTEGER NOT NULL DEFAULT 0,
            total_read INTEGER NOT NULL DEFAULT 0,
            total_inserted INTEGER NOT NULL DEFAULT 0,
            total_duplicate INTEGER NOT NULL DEFAULT 0,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            error_summary TEXT,
            details_json TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_auto_sync_runs_started ON auto_sync_runs(started_at DESC);

        ALTER TABLE import_jobs ADD COLUMN trigger_type TEXT NOT NULL DEFAULT 'manual';
        ALTER TABLE import_jobs ADD COLUMN run_id INTEGER REFERENCES auto_sync_runs(id) ON DELETE SET NULL;
        CREATE INDEX IF NOT EXISTS idx_import_jobs_run_id ON import_jobs(run_id);

        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_enabled', '0');
        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_interval_days', '30');
        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_last_run_at', '');
        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_last_success_at', '');
        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_next_run_at', '');
        INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_sync_last_exe_path', '');
        "#,
    },
    Migration {
        version: 17,
        description: "Persist user-deleted visit exclusions across source resyncs",
        sql: r#"
        CREATE TABLE IF NOT EXISTS visit_exclusions (
            event_hash TEXT PRIMARY KEY,
            source_id INTEGER NOT NULL,
            source_visit_id INTEGER NOT NULL,
            deleted_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_visit_exclusions_source
            ON visit_exclusions(source_id, source_visit_id);
        "#,
    },
    Migration {
        version: 18,
        description: "Add per-source collection consent modes, revisions, and legacy implicit pause",
        sql: r#"
        CREATE TABLE IF NOT EXISTS source_consents (
            source_id INTEGER PRIMARY KEY REFERENCES sources(id) ON DELETE CASCADE,
            collection_mode TEXT NOT NULL CHECK (collection_mode IN ('one_time', 'in_app', 'headless', 'paused')),
            consent_rev INTEGER NOT NULL DEFAULT 1,
            needs_reconsent INTEGER NOT NULL DEFAULT 0,
            legacy_snapshot_json TEXT,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        INSERT OR IGNORE INTO source_consents (
            source_id,
            collection_mode,
            consent_rev,
            needs_reconsent,
            legacy_snapshot_json,
            updated_at
        )
        SELECT
            id,
            CASE
                WHEN source_type IN ('manual', 'takeout') THEN 'one_time'
                ELSE 'paused'
            END,
            1,
            CASE
                WHEN source_type IN ('manual', 'takeout') THEN 0
                ELSE 1
            END,
            '{"source_type":"' || replace(source_type, '"', '\"') || '","enabled":' || enabled || '}',
            CAST(strftime('%s', 'now') AS INTEGER) * 1000
        FROM sources;

        UPDATE sources
        SET enabled = 0
        WHERE source_type NOT IN ('manual', 'takeout');
        "#,
    },
    Migration {
        version: 19,
        description: "Add source_state identity/epoch/health, visit_event_keys, quarantined_events, and cross-migration exclusion identity",
        sql: r#"
        CREATE TABLE IF NOT EXISTS source_state (
            source_id INTEGER PRIMARY KEY REFERENCES sources(id) ON DELETE CASCADE,
            source_uuid TEXT UNIQUE NOT NULL,
            epoch INTEGER NOT NULL DEFAULT 1,
            high_id INTEGER NOT NULL DEFAULT 0,
            high_time INTEGER NOT NULL DEFAULT 0,
            checked_at INTEGER,
            reconciled_at INTEGER,
            reconcile_cursor_id INTEGER NOT NULL DEFAULT 0,
            last_status TEXT NOT NULL DEFAULT 'unchecked',
            last_error TEXT,
            last_read_count INTEGER NOT NULL DEFAULT 0,
            last_inserted_count INTEGER NOT NULL DEFAULT 0,
            last_duplicate_count INTEGER NOT NULL DEFAULT 0,
            last_excluded_count INTEGER NOT NULL DEFAULT 0,
            last_invalid_count INTEGER NOT NULL DEFAULT 0,
            last_quarantined_count INTEGER NOT NULL DEFAULT 0,
            consent_rev INTEGER NOT NULL DEFAULT 1
        );

        INSERT OR IGNORE INTO source_state (
            source_id,
            source_uuid,
            epoch,
            high_id,
            high_time,
            checked_at,
            last_status,
            consent_rev
        )
        SELECT
            s.id,
            lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4' ||
            substr(lower(hex(randomblob(2))), 2) || '-a' ||
            substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6))),
            1,
            s.last_visit_id,
            s.last_visit_time,
            s.last_sync_at,
            CASE
                WHEN s.last_sync_at IS NOT NULL THEN 'synced'
                WHEN s.enabled = 0 THEN 'paused'
                ELSE 'unchecked'
            END,
            COALESCE((SELECT sc.consent_rev FROM source_consents sc WHERE sc.source_id = s.id), 1)
        FROM sources s;

        CREATE TABLE IF NOT EXISTS visit_event_keys (
            source_uuid TEXT NOT NULL,
            epoch INTEGER NOT NULL,
            native_id INTEGER NOT NULL,
            visit_id INTEGER NOT NULL REFERENCES visits(id) ON DELETE CASCADE,
            raw_time_precision TEXT NOT NULL DEFAULT 'unknown',
            raw_timestamp INTEGER NOT NULL DEFAULT 0,
            legacy_event_hash TEXT NOT NULL,
            PRIMARY KEY (source_uuid, epoch, native_id)
        );
        CREATE INDEX IF NOT EXISTS idx_visit_event_keys_visit ON visit_event_keys(visit_id);
        CREATE INDEX IF NOT EXISTS idx_visit_event_keys_legacy ON visit_event_keys(legacy_event_hash);

        INSERT OR IGNORE INTO visit_event_keys (
            source_uuid, epoch, native_id, visit_id, raw_time_precision, raw_timestamp, legacy_event_hash
        )
        SELECT
            st.source_uuid, st.epoch, v.source_visit_id, v.id, 'ms', v.visit_time, v.event_hash
        FROM visits v
        JOIN source_state st ON st.source_id = v.source_id;

        CREATE TABLE IF NOT EXISTS quarantined_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
            source_uuid TEXT NOT NULL,
            epoch INTEGER NOT NULL,
            native_id INTEGER NOT NULL,
            url TEXT NOT NULL,
            visit_time INTEGER NOT NULL,
            reason TEXT NOT NULL,
            detected_at INTEGER NOT NULL,
            UNIQUE(source_uuid, epoch, native_id, reason)
        );
        CREATE INDEX IF NOT EXISTS idx_quarantined_events_source ON quarantined_events(source_id, detected_at DESC);

        ALTER TABLE visit_exclusions ADD COLUMN source_uuid TEXT;
        ALTER TABLE visit_exclusions ADD COLUMN epoch INTEGER;
        ALTER TABLE visit_exclusions ADD COLUMN native_id INTEGER;
        ALTER TABLE visit_exclusions ADD COLUMN normalized_url TEXT;
        ALTER TABLE visit_exclusions ADD COLUMN visit_time INTEGER;

        UPDATE visit_exclusions
        SET source_uuid = (SELECT st.source_uuid FROM source_state st WHERE st.source_id = visit_exclusions.source_id),
            epoch = COALESCE((SELECT st.epoch FROM source_state st WHERE st.source_id = visit_exclusions.source_id), 1),
            native_id = source_visit_id
        WHERE source_uuid IS NULL;

        CREATE INDEX IF NOT EXISTS idx_visit_exclusions_identity
            ON visit_exclusions(source_uuid, native_id);
        CREATE INDEX IF NOT EXISTS idx_visit_exclusions_url_time
            ON visit_exclusions(source_uuid, normalized_url, visit_time);
        "#,
    },
    Migration {
        version: 20,
        description: "Add search_meta, domain/time covering indexes, and trigram FTS5 index for CJK/URL retrieval (T31/T32)",
        sql: r#"
        CREATE TABLE IF NOT EXISTS search_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        INSERT OR REPLACE INTO search_meta (key, value) VALUES ('index_generation', '1');
        INSERT OR REPLACE INTO search_meta (key, value) VALUES ('tokenizer_version', 'unicode61+trigram+cjk2');

        CREATE INDEX IF NOT EXISTS idx_urls_domain_lower ON urls(lower(domain));
        CREATE INDEX IF NOT EXISTS idx_visits_source_time ON visits(source_id, visit_time DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_visits_time_id_desc ON visits(visit_time DESC, id DESC);

        CREATE VIRTUAL TABLE IF NOT EXISTS urls_trigram_fts USING fts5(
            title,
            url,
            content='urls',
            content_rowid='id',
            tokenize='trigram'
        );

        CREATE TRIGGER IF NOT EXISTS urls_trigram_ai AFTER INSERT ON urls BEGIN
            INSERT INTO urls_trigram_fts(rowid, title, url) VALUES (new.id, new.title, new.url);
        END;
        CREATE TRIGGER IF NOT EXISTS urls_trigram_ad AFTER DELETE ON urls BEGIN
            INSERT INTO urls_trigram_fts(urls_trigram_fts, rowid, title, url) VALUES('delete', old.id, old.title, old.url);
        END;
        CREATE TRIGGER IF NOT EXISTS urls_trigram_au AFTER UPDATE ON urls BEGIN
            INSERT INTO urls_trigram_fts(urls_trigram_fts, rowid, title, url) VALUES('delete', old.id, old.title, old.url);
            INSERT INTO urls_trigram_fts(rowid, title, url) VALUES (new.id, new.title, new.url);
        END;

        INSERT INTO urls_trigram_fts(urls_trigram_fts) VALUES('rebuild');
        "#,
    },
    Migration {
        version: 21,
        description: "Add immutable document versions, content-addressed blobs, extension pairing, and research workspaces (T40-T43)",
        sql: r#"
        CREATE TABLE IF NOT EXISTS documents (
            doc_uuid TEXT PRIMARY KEY,
            url_id INTEGER REFERENCES urls(id) ON DELETE SET NULL,
            canonical_url TEXT NOT NULL,
            title TEXT,
            domain TEXT,
            current_version_id INTEGER,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_documents_url_id ON documents(url_id);
        CREATE INDEX IF NOT EXISTS idx_documents_canonical ON documents(canonical_url);

        CREATE TABLE IF NOT EXISTS document_versions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            doc_uuid TEXT NOT NULL REFERENCES documents(doc_uuid) ON DELETE CASCADE,
            version_number INTEGER NOT NULL,
            content_sha256 TEXT NOT NULL,
            markdown_text TEXT,
            plain_text TEXT NOT NULL,
            sanitized_html_compressed BLOB,
            word_count INTEGER NOT NULL DEFAULT 0,
            capture_method TEXT NOT NULL,
            extractor_version TEXT NOT NULL,
            captured_at INTEGER NOT NULL,
            integrity_status TEXT NOT NULL DEFAULT 'verified',
            UNIQUE(doc_uuid, version_number)
        );
        CREATE INDEX IF NOT EXISTS idx_document_versions_doc ON document_versions(doc_uuid, version_number DESC);

        CREATE VIRTUAL TABLE IF NOT EXISTS document_versions_fts USING fts5(
            plain_text,
            content='document_versions',
            content_rowid='id',
            tokenize='unicode61'
        );
        CREATE TRIGGER IF NOT EXISTS document_versions_ai AFTER INSERT ON document_versions BEGIN
            INSERT INTO document_versions_fts(rowid, plain_text) VALUES (new.id, new.plain_text);
        END;
        CREATE TRIGGER IF NOT EXISTS document_versions_ad AFTER DELETE ON document_versions BEGIN
            INSERT INTO document_versions_fts(document_versions_fts, rowid, plain_text) VALUES('delete', old.id, old.plain_text);
        END;
        CREATE TRIGGER IF NOT EXISTS document_versions_au AFTER UPDATE ON document_versions BEGIN
            INSERT INTO document_versions_fts(document_versions_fts, rowid, plain_text) VALUES('delete', old.id, old.plain_text);
            INSERT INTO document_versions_fts(rowid, plain_text) VALUES (new.id, new.plain_text);
        END;

        CREATE TABLE IF NOT EXISTS content_blobs (
            sha256 TEXT PRIMARY KEY,
            mime_type TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            content BLOB NOT NULL,
            ref_count INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS version_assets (
            version_id INTEGER NOT NULL REFERENCES document_versions(id) ON DELETE CASCADE,
            asset_name TEXT NOT NULL,
            blob_sha256 TEXT NOT NULL REFERENCES content_blobs(sha256),
            mime_type TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'stored',
            missing_reason TEXT,
            PRIMARY KEY(version_id, asset_name)
        );

        CREATE TABLE IF NOT EXISTS workspaces (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            workspace_uuid TEXT UNIQUE NOT NULL,
            name TEXT NOT NULL,
            description TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS workspace_items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
            url_id INTEGER REFERENCES urls(id) ON DELETE SET NULL,
            doc_uuid TEXT REFERENCES documents(doc_uuid) ON DELETE SET NULL,
            pinned_version_id INTEGER REFERENCES document_versions(id) ON DELETE SET NULL,
            quote_anchor TEXT,
            quote_text TEXT,
            note TEXT,
            tags_json TEXT,
            sort_order INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_workspace_items_ws ON workspace_items(workspace_id, sort_order ASC);

        CREATE TABLE IF NOT EXISTS extension_clients (
            client_id TEXT PRIMARY KEY,
            browser_family TEXT NOT NULL,
            extension_id TEXT NOT NULL,
            label TEXT NOT NULL,
            token_hash TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            revoked_at INTEGER
        );

        -- Non-destructive backfill of existing offline_archives into documents + v1 document_versions
        INSERT OR IGNORE INTO documents (
            doc_uuid, url_id, canonical_url, title, domain, created_at, updated_at
        )
        SELECT oa.page_uuid, oa.url_id, u.url, oa.title, oa.domain, oa.archived_at, oa.archived_at
        FROM offline_archives oa
        JOIN urls u ON u.id = oa.url_id;

        INSERT OR IGNORE INTO document_versions (
            doc_uuid, version_number, content_sha256, markdown_text, plain_text,
            sanitized_html_compressed, word_count, capture_method, extractor_version,
            captured_at, integrity_status
        )
        SELECT
            oa.page_uuid,
            1,
            'legacy-unverified',
            oa.markdown_content,
            COALESCE(oa.markdown_content, oa.title, ''),
            NULL,
            0,
            'legacy_migration',
            'legacy-v1',
            oa.archived_at,
            'legacy_migrated'
        FROM offline_archives oa
        WHERE EXISTS (SELECT 1 FROM documents d WHERE d.doc_uuid = oa.page_uuid);

        UPDATE documents
        SET current_version_id = (
            SELECT dv.id FROM document_versions dv
            WHERE dv.doc_uuid = documents.doc_uuid
            ORDER BY dv.version_number DESC LIMIT 1
        )
        WHERE current_version_id IS NULL;
        "#,
    },
    Migration {
        version: 22,
        description: "G5: explainable topic suggestions, grounded AI QA audit, model-fingerprinted embeddings v2, and local read-only MCP grants (T50-T53)",
        sql: r#"
        CREATE TABLE IF NOT EXISTS topic_suggestions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
            topic_name TEXT NOT NULL,
            reason TEXT NOT NULL,
            confidence REAL NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'rejected', 'reverted')),
            applied_tag_id INTEGER,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            UNIQUE(url_id, topic_name)
        );
        CREATE INDEX IF NOT EXISTS idx_topic_suggestions_status ON topic_suggestions(status, confidence DESC);

        CREATE TABLE IF NOT EXISTS ai_qa_sessions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            question TEXT NOT NULL,
            answer TEXT NOT NULL,
            refused INTEGER NOT NULL DEFAULT 0,
            policy_revision INTEGER NOT NULL,
            citations_json TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS embedding_vectors_v2 (
            url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
            model_fingerprint TEXT NOT NULL,
            text_sha256 TEXT NOT NULL,
            dimension INTEGER NOT NULL,
            vector_blob BLOB NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (url_id, model_fingerprint)
        );
        CREATE INDEX IF NOT EXISTS idx_embedding_vectors_v2_fp ON embedding_vectors_v2(model_fingerprint);

        CREATE TABLE IF NOT EXISTS mcp_grants (
            grant_id TEXT PRIMARY KEY,
            client_name TEXT NOT NULL,
            workspace_id INTEGER REFERENCES workspaces(id) ON DELETE SET NULL,
            allowed_actions TEXT NOT NULL DEFAULT 'search,read_excerpt',
            token_hash TEXT NOT NULL,
            expires_at INTEGER NOT NULL,
            max_results_per_call INTEGER NOT NULL DEFAULT 20,
            max_excerpt_bytes INTEGER NOT NULL DEFAULT 2048,
            max_session_bytes INTEGER NOT NULL DEFAULT 102400,
            bytes_returned INTEGER NOT NULL DEFAULT 0,
            revoked_at INTEGER,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_mcp_grants_active ON mcp_grants(revoked_at, expires_at);
        "#,
    },
    Migration {
        version: 23,
        description: "G6: sync devices, outbox/applied ops, checkpoints, tombstones, conflicts, and per-source visit replication (T60-T64)",
        sql: r#"
        CREATE TABLE IF NOT EXISTS sync_devices (
            device_id TEXT PRIMARY KEY,
            label TEXT NOT NULL,
            public_fingerprint TEXT NOT NULL,
            key_generation INTEGER NOT NULL DEFAULT 1,
            is_local INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            revoked_at INTEGER
        );

        CREATE TABLE IF NOT EXISTS sync_outbox (
            op_id TEXT PRIMARY KEY,
            device_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            key_generation INTEGER NOT NULL,
            entity_type TEXT NOT NULL,
            entity_uuid TEXT NOT NULL,
            op_kind TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            uploaded_at INTEGER,
            UNIQUE(device_id, seq)
        );
        CREATE INDEX IF NOT EXISTS idx_sync_outbox_pending ON sync_outbox(uploaded_at, seq);

        CREATE TABLE IF NOT EXISTS sync_applied_ops (
            op_id TEXT PRIMARY KEY,
            device_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            applied_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sync_heads (
            target_id TEXT PRIMARY KEY,
            last_remote_seq INTEGER NOT NULL DEFAULT 0,
            last_checkpoint_sha256 TEXT NOT NULL DEFAULT '',
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sync_tombstones (
            entity_type TEXT NOT NULL,
            entity_uuid TEXT NOT NULL,
            op_id TEXT NOT NULL,
            deleted_at INTEGER NOT NULL,
            acked_devices_json TEXT NOT NULL DEFAULT '[]',
            PRIMARY KEY (entity_type, entity_uuid)
        );

        CREATE TABLE IF NOT EXISTS sync_conflicts (
            conflict_id TEXT PRIMARY KEY,
            entity_type TEXT NOT NULL,
            entity_uuid TEXT NOT NULL,
            local_json TEXT NOT NULL,
            remote_json TEXT NOT NULL,
            detected_at INTEGER NOT NULL,
            resolved_at INTEGER,
            resolution TEXT
        );

        CREATE TABLE IF NOT EXISTS sync_authorized_sources (
            source_id INTEGER PRIMARY KEY REFERENCES sources(id) ON DELETE CASCADE,
            remote_source_uuid TEXT UNIQUE NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sync_visit_events (
            event_uuid TEXT PRIMARY KEY,
            remote_source_uuid TEXT NOT NULL,
            origin_device_id TEXT NOT NULL,
            canonical_url TEXT NOT NULL,
            title TEXT NOT NULL DEFAULT '',
            domain TEXT NOT NULL DEFAULT '',
            visit_time INTEGER NOT NULL,
            browser_native_sync_copy INTEGER NOT NULL DEFAULT 0,
            ambiguity_note TEXT,
            deleted_at INTEGER,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_sync_visit_events_url_time ON sync_visit_events(canonical_url, visit_time);
        "#,
    },
    Migration {
        version: 24,
        description: "ADR 15: forget tombstones for restore carryover, explicit MCP scope_kind, tag link ownership, independent sync key epochs, and multi-head conflict storage",
        sql: r#"
        CREATE TABLE IF NOT EXISTS page_forget_tombstones (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            canonical_url TEXT NOT NULL,
            normalized_url TEXT NOT NULL,
            domain TEXT NOT NULL DEFAULT '',
            include_variants INTEGER NOT NULL DEFAULT 0,
            forgotten_at INTEGER NOT NULL,
            UNIQUE(canonical_url, normalized_url, include_variants)
        );
        CREATE INDEX IF NOT EXISTS idx_page_forget_tombstones_norm ON page_forget_tombstones(normalized_url);
        CREATE INDEX IF NOT EXISTS idx_page_forget_tombstones_domain ON page_forget_tombstones(lower(domain));

        ALTER TABLE mcp_grants ADD COLUMN scope_kind TEXT NOT NULL DEFAULT 'all' CHECK (scope_kind IN ('all', 'workspace'));
        UPDATE mcp_grants SET scope_kind = 'workspace' WHERE workspace_id IS NOT NULL;

        ALTER TABLE url_tags ADD COLUMN origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('user', 'suggestion'));
        ALTER TABLE url_tags ADD COLUMN origin_suggestion_id INTEGER;
        ALTER TABLE url_tags ADD COLUMN link_revision INTEGER NOT NULL DEFAULT 1;
        ALTER TABLE topic_suggestions ADD COLUMN applied_link_revision INTEGER;

        CREATE TABLE IF NOT EXISTS sync_key_epochs (
            key_generation INTEGER PRIMARY KEY,
            epoch_fingerprint TEXT NOT NULL,
            revoked_device_id TEXT,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sync_device_key_wraps (
            key_generation INTEGER NOT NULL REFERENCES sync_key_epochs(key_generation) ON DELETE CASCADE,
            device_id TEXT NOT NULL REFERENCES sync_devices(device_id) ON DELETE CASCADE,
            wrapped_epoch_key_hex TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (key_generation, device_id)
        );

        ALTER TABLE sync_conflicts ADD COLUMN heads_json TEXT NOT NULL DEFAULT '[]';
        "#,
    },
];

pub fn latest_schema_version() -> i32 {
    MIGRATIONS
        .last()
        .map(|migration| migration.version)
        .unwrap_or(0)
}

pub fn verify_compiled_migrations_contiguous() -> AppResult<()> {
    for (expected, migration) in (1i32..).zip(MIGRATIONS.iter()) {
        if migration.version != expected {
            return Err(crate::error::AppError::Migration(format!(
                "编译期迁移版本序列不连续：期望 v{expected}，实际 v{}",
                migration.version
            )));
        }
    }
    Ok(())
}

pub fn run_migrations(conn: &mut Connection) -> AppResult<()> {
    run_migrations_up_to(conn, latest_schema_version())
}

pub fn run_migrations_up_to(conn: &mut Connection, target_version: i32) -> AppResult<()> {
    verify_compiled_migrations_contiguous()?;
    let latest = latest_schema_version();
    if target_version < 0 || target_version > latest {
        return Err(crate::error::AppError::Migration(format!(
            "目标迁移版本 v{target_version} 超出支持范围 0..=v{latest}"
        )));
    }

    crate::database::sqlcipher::register_privacy_functions(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            description TEXT NOT NULL,
            applied_at INTEGER NOT NULL
        );
        "#,
    )?;

    let mut applied_versions = Vec::new();
    {
        let mut stmt =
            conn.prepare("SELECT version FROM schema_migrations ORDER BY version ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, i32>(0))?;
        for row in rows {
            applied_versions.push(row.map_err(|e| {
                crate::error::AppError::Migration(format!("schema_migrations 版本字段无效: {e}"))
            })?);
        }
    }

    let current_version = applied_versions.last().copied().unwrap_or(0);
    if current_version > latest {
        return Err(crate::error::AppError::Migration(
            "数据库版本高于本程序支持的版本，拒绝升级或开放业务访问".into(),
        ));
    }
    for (expected, &v) in (1i32..).zip(applied_versions.iter()) {
        if v != expected {
            return Err(crate::error::AppError::Migration(format!(
                "数据库迁移版本序列不连续（发现 {:?}），拒绝升级并保留现场",
                applied_versions
            )));
        }
    }

    info!("Current database schema version: {}", current_version);

    for migration in MIGRATIONS {
        if migration.version > current_version && migration.version <= target_version {
            info!(
                "Applying migration v{}: {}",
                migration.version, migration.description
            );
            let tx = conn.transaction()?;
            apply_migration(&tx, migration)?;
            tx.commit()?;
            info!("Migration v{} applied successfully", migration.version);
        }
    }

    Ok(())
}

fn apply_migration(tx: &Transaction, migration: &Migration) -> AppResult<()> {
    tx.execute_batch(migration.sql)?;
    let now = jiff::Timestamp::now().as_millisecond();
    tx.execute(
        "INSERT INTO schema_migrations (version, description, applied_at) VALUES (?1, ?2, ?3)",
        params![migration.version, migration.description, now],
    )?;
    Ok(())
}

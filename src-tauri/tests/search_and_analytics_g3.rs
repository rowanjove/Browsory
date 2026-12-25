//! G3 (T30–T34) integration & Q2/Q3 acceptance tests:
//! - Strict `site:` normalized host + dot-subdomain matching (no false substring/query matches)
//! - `source_ids` filtering, stable cursor pagination, and 100% export ID-set parity
//! - Multi-branch `search_v2`: CJK short-terms (1-2 chars), trigram (>=3 chars), URL/domain,
//!   typo candidate expansion (Damerau-Levenshtein <= 1), archived body FTS, hidden/deleted denial
//! - Policy-revision cursor invalidation (`STALE_CURSOR`)
//! - 600-query Q2 ground-truth benchmark (500 positive across 5 categories + 100 negative/hidden):
//!   asserts Recall@10 >= 0.90, per-category Recall@10 >= 0.80, MRR@10 >= 0.75, 0 negative leaks.

use app_lib::{
    archive::{save_offline_archive, SaveArchivePayload},
    database::{
        migrations::run_migrations,
        models::HistoryFilter,
        repository::{
            add_privacy_rule, delete_visits, get_analytics_summary_with_options,
            get_or_create_source, query_history,
        },
    },
    export::{export_history_to_file, ExportOptions},
    search::{search_v2, SearchV2Request},
};
use rusqlite::{params, Connection};
use std::{collections::HashSet, fs, path::PathBuf, sync::Arc};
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

fn seed_visit(
    conn: &Connection,
    source_id: i64,
    url: &str,
    title: &str,
    domain: &str,
    visit_time: i64,
    native_id: i64,
) -> (i64, i64) {
    conn.execute(
        "INSERT INTO urls(url, normalized_url, title, domain) VALUES(?1, ?1, ?2, ?3)",
        params![url, title, domain],
    )
    .unwrap();
    let uid = conn.last_insert_rowid();
    let eh = format!("g3-evt-{source_id}-{native_id}-{uid}");
    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
         VALUES(?1, ?2, ?3, ?4, 0, 0, 1500, ?5, ?4)",
        params![source_id, uid, native_id, visit_time, eh],
    )
    .unwrap();
    let vid = conn.last_insert_rowid();
    (uid, vid)
}

#[test]
fn t31_site_semantics_source_ids_pagination_and_export_parity() {
    let dir = TempDir::new("g3-t31");
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();

    let s1 = get_or_create_source(&conn, "chrome", "Work", "auto", "C:\\S1\\History").unwrap();
    let s2 = get_or_create_source(
        &conn,
        "firefox",
        "Personal",
        "auto",
        "C:\\S2\\places.sqlite",
    )
    .unwrap();

    let base_ts = 1_700_000_000_000i64;
    // Exact host + subdomain vs false-positive lookalike domain and query param
    let (_, v_exact) = seed_visit(
        &conn,
        s1.id,
        "https://example.com/root",
        "Root",
        "example.com",
        base_ts,
        1,
    );
    let (_, v_sub) = seed_visit(
        &conn,
        s1.id,
        "https://docs.example.com/api",
        "Docs",
        "docs.example.com",
        base_ts + 1000,
        2,
    );
    let (_, _v_lookalike) = seed_visit(
        &conn,
        s1.id,
        "https://notexample.com/fake",
        "Lookalike",
        "notexample.com",
        base_ts + 2000,
        3,
    );
    let (_, _v_query_ref) = seed_visit(
        &conn,
        s1.id,
        "https://other.org/?ref=example.com",
        "Ref",
        "other.org",
        base_ts + 3000,
        4,
    );
    let (_, _v_s2) = seed_visit(
        &conn,
        s2.id,
        "https://example.com/from-s2",
        "S2 Root",
        "example.com",
        base_ts + 4000,
        5,
    );

    // 1. Strict `site:example.com` + `source_ids: [s1.id]` matches ONLY v_exact and v_sub!
    let filter = HistoryFilter {
        search: Some("site:example.com".into()),
        source_ids: Some(vec![s1.id]),
        limit: Some(1),
        ..Default::default()
    };
    let page1 = query_history(&conn, &filter).unwrap();
    assert_eq!(page1.items.len(), 1);
    assert!(page1.has_more);
    let page2 = query_history(
        &conn,
        &HistoryFilter {
            cursor_time: page1.next_cursor_time,
            cursor_id: page1.next_cursor_id,
            ..filter.clone()
        },
    )
    .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert!(!page2.has_more);
    let paged_ids: Vec<i64> = vec![page1.items[0].id, page2.items[0].id];
    assert_eq!(paged_ids, vec![v_sub, v_exact]);

    // 2. Export JSON with the exact same filter produces the exact same 2 records (0 omissions, 0 duplicates).
    let export_path = dir.0.join("t31_export.json");
    let exported_count = export_history_to_file(
        &conn,
        &ExportOptions {
            format: "json".into(),
            file_path: export_path.to_string_lossy().to_string(),
            filter: Some(HistoryFilter {
                search: Some("site:example.com".into()),
                source_ids: Some(vec![s1.id]),
                ..Default::default()
            }),
            visit_ids: None,
            columns: None,
        },
    )
    .unwrap();
    assert_eq!(exported_count, 2);
    let exported_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&export_path).unwrap()).unwrap();
    let exported_urls: Vec<&str> = exported_json
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["url"].as_str().unwrap())
        .collect();
    assert_eq!(
        exported_urls,
        vec!["https://docs.example.com/api", "https://example.com/root"]
    );
}

#[test]
fn t32_search_v2_cjk_typo_archive_fts_and_stale_cursor_policy_invalidation() {
    let dir = TempDir::new("g3-t32");
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();
    let s1 =
        get_or_create_source(&conn, "chrome", "Default", "auto", "C:\\Synth\\History").unwrap();

    let now = 1_710_000_000_000i64;
    let (u_cjk, _) = seed_visit(
        &conn,
        s1.id,
        "https://zh.example/mem",
        "深入理解内存分配器与锁机制",
        "zh.example",
        now,
        1,
    );
    let (u_git, _) = seed_visit(
        &conn,
        s1.id,
        "https://github.com/rust-lang/cargo",
        "GitHub Cargo Repository",
        "github.com",
        now + 1000,
        2,
    );
    let (u_arch, _) = seed_visit(
        &conn,
        s1.id,
        "https://offline.example/spec",
        "Protocol Spec",
        "offline.example",
        now + 2000,
        3,
    );
    let (u_hid, _) = seed_visit(
        &conn,
        s1.id,
        "https://secret.example/vault",
        "内存机密文档",
        "secret.example",
        now + 3000,
        4,
    );

    save_offline_archive(
        &dir.0,
        &conn,
        SaveArchivePayload {
            url_id: u_arch,
            archive_level: "full".into(),
            markdown: Some("Unique offline archived keyword: QuantumMerkleCheckpoint".into()),
            html: None,
            title: Some("Protocol Spec".into()),
            author: None,
        },
    )
    .unwrap();
    add_privacy_rule(&conn, "secret.example", "hidden").unwrap();

    // 1. Short 2-char CJK query ("内存") finds u_cjk and NEVER leaks hidden u_hid!
    let cjk_res = search_v2(
        &conn,
        &SearchV2Request {
            query: "内存".into(),
            ..Default::default()
        },
        Arc::new(|| false),
    )
    .unwrap();
    assert!(cjk_res.items.iter().any(|i| i.url_id == u_cjk));
    assert!(cjk_res.items.iter().all(|i| i.url_id != u_hid));

    // 2. Typo query ("gihtub" transposition of "github") recalls u_git via Damerau-Levenshtein <= 1!
    let typo_res = search_v2(
        &conn,
        &SearchV2Request {
            query: "gihtub".into(),
            ..Default::default()
        },
        Arc::new(|| false),
    )
    .unwrap();
    assert!(typo_res.coverage.typo_expansion_used);
    assert!(typo_res.items.iter().any(|i| i.url_id == u_git));

    // 3. Offline archive full-text search recalls u_arch by body-only term!
    let arch_res = search_v2(
        &conn,
        &SearchV2Request {
            query: "QuantumMerkleCheckpoint".into(),
            ..Default::default()
        },
        Arc::new(|| false),
    )
    .unwrap();
    assert!(arch_res.coverage.archive_fts_used);
    assert!(arch_res.items.iter().any(|i| i.url_id == u_arch));

    // 4. Cursor invalidation on privacy policy change (`STALE_CURSOR`).
    let page1 = search_v2(
        &conn,
        &SearchV2Request {
            query: "".into(),
            page_size: Some(1),
            ..Default::default()
        },
        Arc::new(|| false),
    )
    .unwrap();
    let cursor = page1.next_cursor.unwrap();
    add_privacy_rule(&conn, "another-hidden.example", "hidden").unwrap();
    let stale_err = search_v2(
        &conn,
        &SearchV2Request {
            query: "".into(),
            page_size: Some(1),
            cursor: Some(cursor),
            ..Default::default()
        },
        Arc::new(|| false),
    )
    .unwrap_err();
    assert!(stale_err.to_string().contains("STALE_CURSOR"));

    // 5. Analytics coverage note & policy_revision populated (T34).
    let summary = get_analytics_summary_with_options(&conn, None, None, None, false).unwrap();
    assert_eq!(summary.total_visits, 3); // u_hid excluded
    assert!(summary.policy_revision > 0);
    assert!(!summary.sampled);
    assert!(summary.coverage_note.is_some());
}

#[test]
fn q2_600_query_ground_truth_benchmark_meets_recall_mrr_and_zero_leak_targets() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();
    let s1 = get_or_create_source(&conn, "chrome", "Bench", "auto", "C:\\Bench\\History").unwrap();

    // Seed 500 distinct target pages across 5 categories (100 each) + 100 hidden/deleted negatives + 400 distractors.
    let base_ts = 1_720_000_000_000i64;
    let mut nid = 1i64;
    let mut cjk_tasks: Vec<(String, i64)> = Vec::new();
    let mut domain_tasks: Vec<(String, i64)> = Vec::new();
    let mut typo_tasks: Vec<(String, i64)> = Vec::new();
    let mut natural_tasks: Vec<(String, i64)> = Vec::new();
    let mut longtail_tasks: Vec<(String, i64)> = Vec::new();
    let mut neg_queries: Vec<(String, i64)> = Vec::new();

    let cjk_syllables = [
        "云", "海", "星", "光", "林", "山", "石", "风", "雷", "电", "松", "竹", "梅", "兰", "菊",
        "雪", "霜", "露", "雾", "霞",
    ];
    for i in 0..100usize {
        // Category 1: CJK 2-char unique short terms
        let token = format!("{}{}", cjk_syllables[i / 10], cjk_syllables[10 + (i % 10)]);
        let (uid, _) = seed_visit(
            &conn,
            s1.id,
            &format!("https://cjk-{i}.example/article/{i}"),
            &format!("{token} 系统架构笔记 第{i}章"),
            &format!("cjk-{i}.example"),
            base_ts - (i as i64) * 60_000,
            nid,
        );
        nid += 1;
        cjk_tasks.push((token, uid));

        // Category 2: Domain / URL fragment
        let host = format!("service{i:03}.cloud-docs.dev");
        let (uid, _) = seed_visit(
            &conn,
            s1.id,
            &format!("https://{host}/v2/endpoint-{i:03}/spec"),
            &format!("Cloud Service {i:03} Specification"),
            &host,
            base_ts - (i as i64) * 60_000,
            nid,
        );
        nid += 1;
        domain_tasks.push((host, uid));

        // Category 3: Typo (adjacent transposition of a unique ASCII keyword len >= 8)
        let word = format!("krypton{:02}x", i);
        let typo = format!("kyrpton{:02}x", i); // 1 adjacent swap ('r' <-> 'y')
        let (uid, _) = seed_visit(
            &conn,
            s1.id,
            &format!("https://typo.example/doc/{word}"),
            &format!("Reference manual for {word} module"),
            "typo.example",
            base_ts - (i as i64) * 60_000,
            nid,
        );
        nid += 1;
        typo_tasks.push((typo, uid));

        // Category 4: Multi-term natural description
        let (uid, _) = seed_visit(
            &conn,
            s1.id,
            &format!("https://notes.example/research/topic-{i}"),
            &format!("Distributed consensus protocol alpha{i:02} design benchmark"),
            "notes.example",
            base_ts - (i as i64) * 60_000,
            nid,
        );
        nid += 1;
        natural_tasks.push((format!("consensus alpha{i:02} benchmark"), uid));

        // Category 5: Long-tail old page (2+ years old)
        let old_ts = base_ts - (750 + i as i64) * 86_400_000;
        let (uid, _) = seed_visit(
            &conn,
            s1.id,
            &format!("https://archive-old.example/legacy/entry-{i:03}"),
            &format!("Legacy archival memorandum zulu{i:03} postmortem"),
            "archive-old.example",
            old_ts,
            nid,
        );
        nid += 1;
        longtail_tasks.push((format!("zulu{i:03} postmortem"), uid));
    }

    // 400 distractor pages to ensure corpus actually contains 1,000 visits pre-deletion (Item 21)
    for i in 0..400usize {
        seed_visit(
            &conn,
            s1.id,
            &format!("https://distractor-{}.example/feed/item-{i:03}", i % 20),
            &format!("Daily digest background noise entry #{i:03} misc news"),
            &format!("distractor-{}.example", i % 20),
            base_ts - ((i + 200) as i64) * 120_000,
            nid,
        );
        nid += 1;
    }

    // 10 single-char CJK pages to verify single-character CJK retrieval in addition to 2-char terms
    let single_cjk = ["鲸", "鹤", "枫", "柏", "泉", "瀑", "琴", "棋", "鼎", "钟"];
    let mut single_cjk_tasks: Vec<(String, i64)> = Vec::new();
    for (idx, ch) in single_cjk.iter().enumerate() {
        let (uid, _) = seed_visit(
            &conn,
            s1.id,
            &format!("https://cjk1-{idx}.example/single/{idx}"),
            &format!("{ch} 单字检索专项样例 #{idx}"),
            &format!("cjk1-{idx}.example"),
            base_ts - (idx as i64) * 30_000,
            nid,
        );
        nid += 1;
        single_cjk_tasks.push(((*ch).to_string(), uid));
    }

    // 50 hidden + 50 deleted negative tasks (total 100 negatives)
    add_privacy_rule(&conn, "forbidden-q2.example", "hidden").unwrap();
    let mut to_delete = Vec::new();
    for i in 0..50usize {
        let h_tok = format!("hiddenq2token{i:03}");
        let (uid, _) = seed_visit(
            &conn,
            s1.id,
            &format!("https://forbidden-q2.example/{h_tok}"),
            &format!("Secret {h_tok}"),
            "forbidden-q2.example",
            base_ts,
            nid,
        );
        nid += 1;
        neg_queries.push((h_tok, uid));

        let d_tok = format!("deletedq2token{i:03}");
        let (duid, dvid) = seed_visit(
            &conn,
            s1.id,
            &format!("https://deleted-q2.example/{d_tok}"),
            &format!("Deleted {d_tok}"),
            "deleted-q2.example",
            base_ts,
            nid,
        );
        nid += 1;
        to_delete.push(dvid);
        neg_queries.push((d_tok, duid));
    }
    delete_visits(&conn, &to_delete).unwrap();

    // Evaluate all positive categories (500 core + 10 single-char CJK queries against 1,010-visit corpus)
    let categories: Vec<(&str, &[(String, i64)])> = vec![
        ("cjk_short", &cjk_tasks),
        ("cjk_1char", &single_cjk_tasks),
        ("domain_url", &domain_tasks),
        ("typo", &typo_tasks),
        ("natural_desc", &natural_tasks),
        ("longtail_old", &longtail_tasks),
    ];

    let mut total_hits = 0usize;
    let mut total_queries = 0usize;
    let mut mrr_sum = 0.0f64;

    for (cat_name, tasks) in categories {
        let mut cat_hits = 0usize;
        for (query, expected_uid) in tasks {
            let res = search_v2(
                &conn,
                &SearchV2Request {
                    query: query.clone(),
                    page_size: Some(10),
                    ..Default::default()
                },
                Arc::new(|| false),
            )
            .unwrap();
            let top10: Vec<i64> = res.items.iter().take(10).map(|it| it.url_id).collect();
            if let Some(pos) = top10.iter().position(|id| id == expected_uid) {
                cat_hits += 1;
                total_hits += 1;
                mrr_sum += 1.0 / ((pos + 1) as f64);
            }
            total_queries += 1;
        }
        let cat_recall = cat_hits as f64 / tasks.len() as f64;
        assert!(
            cat_recall >= 0.80,
            "Category {cat_name} Recall@10 = {cat_recall:.3} < 0.80"
        );
    }

    let overall_recall = total_hits as f64 / total_queries as f64;
    let mrr10 = mrr_sum / total_queries as f64;
    assert!(
        overall_recall >= 0.90,
        "Overall Recall@10 = {overall_recall:.3} < 0.90"
    );
    assert!(mrr10 >= 0.75, "Overall MRR@10 = {mrr10:.3} < 0.75");

    // Evaluate all 100 negative/hidden/deleted queries -> MUST leak 0!
    let forbidden_uids: HashSet<i64> = neg_queries.iter().map(|(_, u)| *u).collect();
    for (q, _) in &neg_queries {
        let res = search_v2(
            &conn,
            &SearchV2Request {
                query: q.clone(),
                page_size: Some(10),
                ..Default::default()
            },
            Arc::new(|| false),
        )
        .unwrap();
        assert!(
            res.items
                .iter()
                .all(|it| !forbidden_uids.contains(&it.url_id)),
            "Negative/hidden/deleted query '{q}' leaked a forbidden URL!"
        );
    }
}

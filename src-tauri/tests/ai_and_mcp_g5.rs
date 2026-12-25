//! G5 (T50–T53) integration & security acceptance tests:
//! - T50: 240-pair rule-baseline accuracy (>=85%), explainable reasons, accept/reject/revert
//!   without overwriting user-owned tags, hidden/private/deleted isolation
//! - T51: Outbound redaction preview, 100 supported + 50 unsupported Q8 grounding matrix
//!   (100% valid citations, >=95% unsupported refusal), policy revision drift invalidation,
//!   real loopback HTTP IPC zero-sentinel verification & local fallback
//! - T52: Model fingerprint isolation, SHA-256 content dedup, live cancellation, RRF rare-doc
//!   recall gain, explicit lexical degradation, stale purge & deletion cleanup
//! - T53: Two MCP clients over JSON-RPC 2.0 stdio transport verifying workspace scoping,
//!   locked vault fail-closed, per-call/excerpt/session byte caps, expiry, immediate revocation,
//!   old/deleted/private ID rejection, and disallowed write/SQL action blocking.

use app_lib::{
    agent_bridge::{
        create_mcp_grant, execute_mcp_action, list_mcp_grants, revoke_mcp_grant, serve_mcp_stdio,
    },
    ai::{
        grounded_qa::{
            preview_ai_outbound_payload, verify_and_record_grounded_answer, OutboundAiPreview,
        },
        knowledge::{
            classify_page_explainable, generate_topic_suggestions, list_topic_suggestions,
            respond_topic_suggestion,
        },
        semantic::{
            collect_pending_embedding_candidates, compute_model_fingerprint,
            get_semantic_index_status, purge_stale_embedding_vectors_v2, save_embedding_vectors_v2,
            semantic_search_with_rrf, REDACTION_VERSION,
        },
    },
    database::{
        migrations::run_migrations,
        repository::{
            add_privacy_rule, add_tag_to_url, delete_visits, set_setting,
            workspaces::{add_workspace_item, create_workspace, WorkspaceItemInput},
        },
        DbState,
    },
    security::vault::VaultManager,
};
use rusqlite::{params, Connection};
use std::io::{BufReader, Cursor, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

fn create_unlocked_vault(root: std::path::PathBuf) -> Arc<VaultManager> {
    std::fs::create_dir_all(&root).unwrap();
    let vault = Arc::new(VaultManager::new(root));
    let recovery = vault.create_vault("G5-Synthetic-Vault-Pass!").unwrap();
    assert!(vault.confirm_recovery_key(&recovery).unwrap());
    vault
}

fn seed_base_source(conn: &Connection) -> i64 {
    conn.execute(
        "INSERT INTO sources(browser, profile, source_type, history_path, enabled)
         VALUES('chrome', 'Default', 'auto', 'synthetic://chrome', 1)",
        [],
    )
    .unwrap();
    conn.last_insert_rowid()
}

fn insert_visited_url(
    conn: &Connection,
    source_id: i64,
    url: &str,
    title: &str,
    domain: &str,
    visit_time: i64,
    event_hash: &str,
) -> (i64, i64) {
    conn.execute(
        "INSERT INTO urls(url, normalized_url, title, domain) VALUES(?1, ?1, ?2, ?3)",
        params![url, title, domain],
    )
    .unwrap();
    let url_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
         VALUES(?1, ?2, ?2, ?3, 0, 0, 1000, ?4, ?3)",
        params![source_id, url_id, visit_time, event_hash],
    )
    .unwrap();
    let visit_id = conn.last_insert_rowid();
    (url_id, visit_id)
}

fn spawn_single_http_server(response_body: serde_json::Value) -> (String, mpsc::Receiver<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let payload = serde_json::to_vec(&response_body).unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut content_len: Option<usize> = None;
            let mut header_end: Option<usize> = None;
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let headers = String::from_utf8_lossy(&buf[..pos]);
                                for line in headers.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.eq_ignore_ascii_case("content-length") {
                                            content_len = v.trim().parse::<usize>().ok();
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(he) = header_end {
                            let target = he + content_len.unwrap_or(0);
                            if buf.len() >= target {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let body_slice = header_end.map(|he| buf[he..].to_vec()).unwrap_or(buf);
            let _ = tx.send(body_slice);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(&payload);
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/v1"), rx)
}

// ============================================================================
// T50: Local Explainable Topic Suggestions (>=200 pairs, >=85% accuracy, non-destructive tags)
// ============================================================================

#[test]
fn t50_explainable_topic_suggestions_240_pair_accuracy_and_non_destructive_tags() {
    // 1. Evaluate deterministic rule baseline on 240 labeled synthetic pairs (30 per topic * 8 topics).
    let templates: &[(&str, &[(&str, &str)])] = &[
        (
            "系统与底层工程",
            &[
                ("crates.io", "tokio async runtime crate"),
                ("rust-lang.org", "Rust compiler memory safety"),
                ("kernel.org", "Linux kernel thread scheduler"),
                ("golang.org", "Golang concurrency guide"),
                ("docs.example.org", "Linux 内核并发与线程调度"),
            ],
        ),
        (
            "AI与大模型技术",
            &[
                ("huggingface.co", "Transformer embedding models"),
                ("openai.com", "LLM prompt engineering guide"),
                ("anthropic.com", "Claude agent evaluation"),
                ("deepseek.com", "大语言模型推理优化"),
                ("ml.example.org", "PyTorch transformer 模型训练"),
            ],
        ),
        (
            "前端与交互开发",
            &[
                ("react.dev", "React component rendering"),
                ("npmjs.com", "TypeScript Vite package"),
                ("developer.mozilla.org", "HTML CSS JavaScript reference"),
                ("tailwindcss.com", "Tailwind CSS layout utility"),
                ("fe.example.org", "Vue 前端组件渲染性能优化"),
            ],
        ),
        (
            "数据库与存储",
            &[
                ("sqlite.org", "SQLite WAL mode internals"),
                ("postgresql.org", "Postgres btree index query"),
                ("redis.io", "Redis database persistence"),
                ("mysql.com", "MySQL SQL transaction isolation"),
                ("db.example.org", "数据库事务与索引原理"),
            ],
        ),
        (
            "开源社区与代码协同",
            &[
                ("github.com", "Open source repo pull request"),
                ("gitlab.com", "Git branch commit workflow"),
                ("gitee.com", "开源代码仓库协作规范"),
                ("stackoverflow.com", "Git commit merge issue"),
                ("oss.example.org", "开源项目代码仓库治理"),
            ],
        ),
        (
            "知识沉淀与深度阅读",
            &[
                ("zhihu.com", "知乎深度思考专栏"),
                ("notion.so", "Notion 知识笔记总结模板"),
                ("wikipedia.org", "百科阅读参考文档"),
                ("medium.com", "深度教程与阅读笔记"),
                ("sspai.com", "效率笔记与总结方法"),
            ],
        ),
        (
            "资讯商业与行业动向",
            &[
                ("v2ex.com", "科技行业趋势讨论"),
                ("news.ycombinator.com", "Startup funding news"),
                ("36kr.com", "商业创业融资资讯"),
                ("huxiu.com", "行业财报与商业动向"),
                ("biz.example.org", "科技创业融资新闻解读"),
            ],
        ),
        (
            "音视频与数字生活",
            &[
                ("bilibili.com", "哔哩哔哩动画番剧视频"),
                ("youtube.com", "Music video live stream"),
                ("spotify.com", "音乐播单与音频生活"),
                ("netflix.com", "电影与剧集推荐"),
                ("media.example.org", "游戏直播与视频剪辑"),
            ],
        ),
    ];

    let mut total = 0usize;
    let mut correct = 0usize;
    for (expected_topic, samples) in templates {
        for round in 0..6 {
            for (idx, (domain, title)) in samples.iter().enumerate() {
                total += 1;
                let url = format!("https://{domain}/article/{round}/{idx}");
                let res = classify_page_explainable(domain, title, &url);
                if let Some((predicted, reason, conf)) = res {
                    assert!(
                        !reason.is_empty(),
                        "suggestion must carry explainable reason"
                    );
                    assert!(conf > 0.0 && conf <= 1.0);
                    if predicted == *expected_topic {
                        correct += 1;
                    }
                }
            }
        }
    }
    assert_eq!(total, 240);
    let accuracy = (correct as f64) / (total as f64);
    assert!(
        accuracy >= 0.85,
        "T50 accuracy {accuracy:.4} ({correct}/{total}) must be >= 0.85"
    );

    // 2. Database workflow: non-destructive tags, privacy exclusion, reject persistence, deletion cleanup.
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();
    let src = seed_base_source(&conn);
    let now = 1_750_000_000_000i64;

    let (url_with_user_tag, _v1) = insert_visited_url(
        &conn,
        src,
        "https://rust-lang.org/book",
        "The Rust Book",
        "rust-lang.org",
        now,
        "t50-1",
    );
    let (url_fresh, v2) = insert_visited_url(
        &conn,
        src,
        "https://sqlite.org/wal.html",
        "SQLite WAL Mode",
        "sqlite.org",
        now + 1000,
        "t50-2",
    );
    let (url_reject_me, _v3) = insert_visited_url(
        &conn,
        src,
        "https://react.dev/learn",
        "React Components",
        "react.dev",
        now + 2000,
        "t50-3",
    );
    let (_url_hidden, _v4) = insert_visited_url(
        &conn,
        src,
        "https://secret.rust-lang.org/hidden",
        "Rust Hidden Page",
        "secret.rust-lang.org",
        now + 3000,
        "t50-4",
    );
    let (_url_private, _v5) = insert_visited_url(
        &conn,
        src,
        "https://private.sqlite.org/internal",
        "SQLite Private Page",
        "private.sqlite.org",
        now + 4000,
        "t50-5",
    );

    add_privacy_rule(&conn, "secret.rust-lang.org", "hidden").unwrap();
    add_privacy_rule(&conn, "private.sqlite.org", "private").unwrap();
    // User already authored tag "系统与底层工程" on url_with_user_tag!
    add_tag_to_url(&conn, url_with_user_tag, "系统与底层工程").unwrap();

    let generated = generate_topic_suggestions(&mut conn, 100).unwrap();
    assert_eq!(generated.len(), 3, "hidden & private URLs must be excluded");

    let s_user = generated
        .iter()
        .find(|s| s.url_id == url_with_user_tag)
        .unwrap();
    let s_fresh = generated.iter().find(|s| s.url_id == url_fresh).unwrap();
    let s_reject = generated
        .iter()
        .find(|s| s.url_id == url_reject_me)
        .unwrap();

    // Accept on url_with_user_tag -> applied_tag_id MUST be None because user already owned the tag!
    let accepted_user = respond_topic_suggestion(&mut conn, s_user.id, "accept").unwrap();
    assert_eq!(accepted_user.status, "accepted");
    assert_eq!(accepted_user.applied_tag_id, None);
    // Revert MUST NOT delete the user's pre-existing tag!
    let reverted_user = respond_topic_suggestion(&mut conn, s_user.id, "revert").unwrap();
    assert_eq!(reverted_user.status, "reverted");
    let user_tag_still_present: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM url_tags ut JOIN tags t ON t.id = ut.tag_id
             WHERE ut.url_id = ?1 AND t.name = '系统与底层工程'",
            params![url_with_user_tag],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        user_tag_still_present, 1,
        "revert must NEVER delete user's original tag"
    );

    // Accept on url_fresh -> creates tag link, then revert removes ONLY the suggestion-created tag.
    let accepted_fresh = respond_topic_suggestion(&mut conn, s_fresh.id, "accept").unwrap();
    assert!(accepted_fresh.applied_tag_id.is_some());
    let reverted_fresh = respond_topic_suggestion(&mut conn, s_fresh.id, "revert").unwrap();
    assert_eq!(reverted_fresh.status, "reverted");
    let fresh_tag_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM url_tags WHERE url_id = ?1",
            params![url_fresh],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fresh_tag_count, 0);

    // Reject persists across regeneration
    let rejected = respond_topic_suggestion(&mut conn, s_reject.id, "reject").unwrap();
    assert_eq!(rejected.status, "rejected");
    let pending_after = generate_topic_suggestions(&mut conn, 100).unwrap();
    assert!(
        pending_after.is_empty(),
        "rejected/reverted decisions must not be overwritten back to pending"
    );

    // Deleting all visits for url_fresh removes its topic_suggestions row
    delete_visits(&conn, &[v2]).unwrap();
    let remaining_all = list_topic_suggestions(&conn, None, 100).unwrap();
    assert!(!remaining_all.iter().any(|s| s.url_id == url_fresh));
}

// ============================================================================
// T51: Grounded AI Q&A (100 supported + 50 unsupported Q8 matrix + real loopback IPC)
// ============================================================================

#[test]
fn t51_grounded_qa_100_supported_50_unsupported_and_loopback_egress_isolation() {
    let root = std::env::temp_dir().join(format!("browsory_g5_t51_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let vault = create_unlocked_vault(root.clone());

    let (pub_v1, pub_v2, priv_v, hid_v, loop_v, file_v) = vault
        .with_conn(|conn| {
            let src = seed_base_source(conn);
            let now = 1_750_100_000_000i64;
            let (u1, v1) = insert_visited_url(
                conn,
                src,
                "https://docs.rs/rusqlite/latest?token=SECRET_Q_PARAM#frag",
                "Rusqlite SQLCipher Guide",
                "docs.rs",
                now,
                "t51-1",
            );
            conn.execute(
                "INSERT INTO page_contents(url_id, plain_text, extracted_at) VALUES(?1, 'SQLCipher uses PRAGMA synchronous=FULL for durability.', ?2)",
                params![u1, now],
            )?;
            let (_u2, v2) = insert_visited_url(
                conn,
                src,
                "https://tauri.app/v2/security/",
                "Tauri v2 Security Capabilities",
                "tauri.app",
                now + 1000,
                "t51-2",
            );
            let (_u3, v3) = insert_visited_url(
                conn,
                src,
                "https://bank.private.example/account",
                "PRIVATE_SENTINEL_ACCOUNT",
                "bank.private.example",
                now + 2000,
                "t51-3",
            );
            let (_u4, v4) = insert_visited_url(
                conn,
                src,
                "https://vault.hidden.example/secret",
                "HIDDEN_SENTINEL_SECRET",
                "vault.hidden.example",
                now + 3000,
                "t51-4",
            );
            let (_u5, v5) = insert_visited_url(
                conn,
                src,
                "http://127.0.0.1:9000/admin",
                "LOOPBACK_SENTINEL_ADMIN",
                "127.0.0.1",
                now + 4000,
                "t51-5",
            );
            let (_u6, v6) = insert_visited_url(
                conn,
                src,
                "file:///C:/Users/alice/secret.txt",
                "FILE_SENTINEL_LOCAL",
                "",
                now + 5000,
                "t51-6",
            );
            add_privacy_rule(conn, "bank.private.example", "private")?;
            add_privacy_rule(conn, "vault.hidden.example", "hidden")?;
            set_setting(conn, "ai_model", "g5-fixture-chat")?;
            Ok((v1, v2, v3, v4, v5, v6))
        })
        .unwrap();

    // 1. Outbound preview strips query/fragment and excludes all 4 sensitive records.
    let preview: OutboundAiPreview = vault
        .with_read_conn(|conn| {
            preview_ai_outbound_payload(
                conn,
                &[pub_v1, pub_v2, priv_v, hid_v, loop_v, file_v],
                true,
            )
        })
        .unwrap();
    assert_eq!(preview.evidence.len(), 2);
    assert_eq!(preview.skipped_sensitive_count, 4);
    let url1 = preview.evidence[0].redacted_url.as_deref().unwrap();
    assert!(!url1.contains("SECRET_Q_PARAM"));
    assert!(!url1.contains("#frag"));
    assert!(
        !url1.contains("/rusqlite/latest"),
        "raw URL path must not leak"
    );
    assert_eq!(url1, "https://docs.rs");

    // 2. Q8 benchmark matrix: 100 supported + 50 unsupported questions.
    let mut valid_citation_answers = 0usize;
    let mut unsupported_refused = 0usize;
    vault
        .with_conn(|conn| {
            for i in 0..100 {
                let raw = if i % 2 == 0 {
                    format!("根据资料 [1]，SQLCipher 使用 synchronous=FULL（样例 #{i}）。")
                } else {
                    format!("结合 [1] 和 [2]，本地安全能力已启用（样例 #{i}）。")
                };
                let ans = verify_and_record_grounded_answer(
                    conn,
                    &format!("Supported Q{i}"),
                    &preview,
                    &raw,
                )?;
                assert!(!ans.refused, "supported Q{i} must not be refused");
                assert!(!ans.citations.is_empty());
                assert!(ans
                    .citations
                    .iter()
                    .all(|c| c.citation_index >= 1 && c.citation_index <= preview.evidence.len()));
                valid_citation_answers += 1;
            }
            for i in 0..50 {
                let raw = match i % 4 {
                    0 => "依据不足，无法回答该问题。",
                    1 => "Insufficient evidence in the selected pages.",
                    2 => "这是一个没有引用任何编号的自由编造回答。",
                    _ => "根据伪造的来源 [99] 可知答案是 42。",
                };
                let ans = verify_and_record_grounded_answer(
                    conn,
                    &format!("Unsupported Q{i}"),
                    &preview,
                    raw,
                )?;
                if ans.refused && ans.citations.is_empty() {
                    unsupported_refused += 1;
                }
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(
        valid_citation_answers, 100,
        "100% valid citation rate required"
    );
    assert_eq!(
        unsupported_refused, 50,
        ">=95% unsupported refusal rate required (got {unsupported_refused}/50)"
    );

    // 3. Real loopback HTTP IPC test for `ask_grounded_qa`: zero sentinel leakage + policy drift rejection.
    let (base_url, captured_rx) = spawn_single_http_server(serde_json::json!({
        "choices": [{
            "message": {
                "content": "根据历史证据 [1]，SQLCipher 使用 PRAGMA synchronous=FULL 保障持久性。"
            }
        }]
    }));
    vault
        .with_conn(|conn| set_setting(conn, "ai_base_url", &base_url))
        .unwrap();

    let state = DbState::from_vault(vault.clone(), root.clone());
    let app = mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_lib::commands::g5::preview_ai_outbound,
            app_lib::commands::g5::ask_grounded_qa
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let webview = tauri::WebviewWindowBuilder::new(&app, "g5-t51-webview", Default::default())
        .build()
        .unwrap();

    // Substituting the question must consume the token without reaching the loopback endpoint.
    let invoke_qa = |cmd: &str, body: serde_json::Value| {
        get_ipc_response(
            &webview,
            tauri::webview::InvokeRequest {
                cmd: cmd.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.into(),
            },
        )
    };
    let question_preview = invoke_qa(
        "preview_ai_outbound",
        serde_json::json!({"question":"original","evidenceVisitIds":[pub_v1],"includeUrls":false}),
    )
    .unwrap();
    let bound: OutboundAiPreview = match question_preview {
        tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
        other => panic!("unexpected preview response: {other:?}"),
    };
    for (question, message) in [("replacement", "问题"), ("original", "已使用")] {
        let error = invoke_qa(
            "ask_grounded_qa",
            serde_json::json!({
                "question": question,
                "evidenceVisitIds": [pub_v1],
                "includeUrls": false,
                "expectedPolicyRevision": bound.policy_revision,
                "previewToken": bound.preview_token
            }),
        )
        .expect_err("question change and token reuse must both be rejected");
        assert!(error.to_string().contains(message), "{error}");
    }
    assert!(captured_rx.try_recv().is_err());

    let preview_ipc = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "preview_ai_outbound".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "question": "  SQLCipher 如何保障持久性？  ",
                "evidenceVisitIds": [pub_v1, pub_v2, priv_v, hid_v, loop_v, file_v],
                "includeUrls": true
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .expect("preview_ai_outbound must succeed");
    let preview_val: OutboundAiPreview = match preview_ipc {
        tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
        other => panic!("unexpected preview response: {other:?}"),
    };
    assert!(!preview_val.preview_token.is_empty());

    let resp = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "ask_grounded_qa".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "question": "SQLCipher 如何保障持久性？",
                "evidenceVisitIds": [pub_v1, pub_v2, priv_v, hid_v, loop_v, file_v],
                "includeUrls": true,
                "expectedPolicyRevision": preview_val.policy_revision,
                "previewToken": preview_val.preview_token
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .unwrap();
    let answer_json: serde_json::Value = serde_json::from_str(&format!("{:?}", resp))
        .ok()
        .unwrap_or_default();
    let _ = answer_json;

    let wire_bytes = captured_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let wire_text = String::from_utf8_lossy(&wire_bytes);
    assert!(wire_text.contains("SQLCipher 如何保障持久性？"));
    assert!(wire_text.contains("Rusqlite SQLCipher Guide"));
    for sentinel in [
        "PRIVATE_SENTINEL_ACCOUNT",
        "HIDDEN_SENTINEL_SECRET",
        "LOOPBACK_SENTINEL_ADMIN",
        "FILE_SENTINEL_LOCAL",
        "SECRET_Q_PARAM",
        "/rusqlite/latest",
    ] {
        assert!(
            !wire_text.contains(sentinel),
            "sentinel leaked over wire: {sentinel}"
        );
    }

    // Policy drift invalidates a freshly issued preview token
    let pre_drift_resp = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "preview_ai_outbound".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "question": "stale policy test",
                "evidenceVisitIds": [pub_v1],
                "includeUrls": false
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .unwrap();
    let pre_drift: OutboundAiPreview = match pre_drift_resp {
        tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
        other => panic!("unexpected preview response: {other:?}"),
    };
    vault
        .with_conn(|conn| add_privacy_rule(conn, "another.private.example", "private"))
        .unwrap();
    let stale_err = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "ask_grounded_qa".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "question": "stale policy test",
                "evidenceVisitIds": [pub_v1],
                "includeUrls": false,
                "expectedPolicyRevision": pre_drift.policy_revision,
                "previewToken": pre_drift.preview_token
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .expect_err("stale policy revision must be rejected");
    assert!(stale_err.to_string().contains("隐私策略"));

    // Unreachable endpoint degrades safely to local search fallback
    vault
        .with_conn(|conn| set_setting(conn, "ai_base_url", "http://127.0.0.1:9/v1"))
        .unwrap();
    let fb_preview_resp = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "preview_ai_outbound".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "question": "endpoint down test",
                "evidenceVisitIds": [pub_v1],
                "includeUrls": false
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .unwrap();
    let fb_preview: OutboundAiPreview = match fb_preview_resp {
        tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
        other => panic!("unexpected preview response: {other:?}"),
    };
    let fallback_resp = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "ask_grounded_qa".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "question": "endpoint down test",
                "evidenceVisitIds": [pub_v1],
                "includeUrls": false,
                "expectedPolicyRevision": fb_preview.policy_revision,
                "previewToken": fb_preview.preview_token
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .expect("endpoint outage should return structured local-fallback refusal");
    let fb_val = match fallback_resp {
        tauri::ipc::InvokeResponseBody::Json(s) => {
            serde_json::from_str::<serde_json::Value>(&s).unwrap()
        }
        _ => panic!("expected JSON response"),
    };
    assert_eq!(fb_val["refused"], serde_json::json!(true));
    assert_eq!(fb_val["fallback_to_local_search"], serde_json::json!(true));

    vault.lock().unwrap();
    drop(webview);
    drop(app);
    drop(vault);
    let _ = std::fs::remove_dir_all(root);
}

// ============================================================================
// T52: Fingerprinted Semantic Embeddings v2, Dedup, Cancel, RRF Gain, Lexical Fallback
// ============================================================================

#[test]
fn t52_semantic_v2_fingerprint_isolation_dedup_cancel_rrf_and_lexical_fallback() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();
    let src = seed_base_source(&conn);
    let now = 1_750_200_000_000i64;

    // Fingerprint uniqueness across endpoint / model / dimension / redaction version
    let fp_a = compute_model_fingerprint("https://api.example/v1", "emb-a", 4, REDACTION_VERSION);
    let fp_b = compute_model_fingerprint("https://api.other/v1", "emb-a", 4, REDACTION_VERSION);
    let fp_c = compute_model_fingerprint("https://api.example/v1", "emb-b", 4, REDACTION_VERSION);
    let fp_d = compute_model_fingerprint("https://api.example/v1", "emb-a", 8, REDACTION_VERSION);
    let fp_e = compute_model_fingerprint("https://api.example/v1", "emb-a", 4, "g5-redaction-v2");
    assert_ne!(fp_a, fp_b);
    assert_ne!(fp_a, fp_c);
    assert_ne!(fp_a, fp_d);
    assert_ne!(fp_a, fp_e);

    // Seed: (1) rare old document with synonym wording, (2) lexical-match doc, (3) private doc
    let (rare_url, rare_visit) = insert_visited_url(
        &conn,
        src,
        "https://archive.example/durable-journal",
        "Write Ahead Log Crash Consistency Notes",
        "archive.example",
        now - 86_400_000 * 60,
        "t52-rare",
    );
    let (lex_url, _v2) = insert_visited_url(
        &conn,
        src,
        "https://docs.example/backup-guide",
        "Database Disaster Recovery Guide",
        "docs.example",
        now,
        "t52-lex",
    );
    let (_priv_url, _v3) = insert_visited_url(
        &conn,
        src,
        "https://secret.corp.example/disaster",
        "Private Disaster Recovery Plan",
        "secret.corp.example",
        now + 1000,
        "t52-priv",
    );
    add_privacy_rule(&conn, "secret.corp.example", "private").unwrap();

    let base_url = "https://api.example/v1";
    let model = "emb-a";

    // Collect candidates: sensitive skipped, 2 public eligible
    let (rev, cands, skipped_unchanged, skipped_sensitive) =
        collect_pending_embedding_candidates(&conn, base_url, model, false, 50).unwrap();
    assert_eq!(cands.len(), 2);
    assert_eq!(skipped_unchanged, 0);
    assert_eq!(skipped_sensitive, 1);

    // Cancellation stops before saving any vectors
    let cancel_true = AtomicBool::new(true);
    let dummy_records: Vec<(i64, String, Vec<f32>)> = cands
        .iter()
        .map(|c| (c.url_id, c.text_sha256.clone(), vec![1.0, 0.0, 0.0, 0.0]))
        .collect();
    let (_fp, saved_cancelled, was_cancelled) = save_embedding_vectors_v2(
        &mut conn,
        rev,
        base_url,
        model,
        &dummy_records,
        Some(&cancel_true),
    )
    .unwrap();
    assert!(was_cancelled);
    assert_eq!(saved_cancelled, 0);

    // Save real distinct vectors for rare_url vs lex_url
    let records: Vec<(i64, String, Vec<f32>)> = cands
        .iter()
        .map(|c| {
            let v = if c.url_id == rare_url {
                vec![0.98, 0.20, 0.0, 0.0]
            } else {
                vec![0.10, 0.99, 0.0, 0.0]
            };
            (c.url_id, c.text_sha256.clone(), v)
        })
        .collect();
    let (saved_fp, saved_count, cancelled) =
        save_embedding_vectors_v2(&mut conn, rev, base_url, model, &records, None).unwrap();
    assert!(!cancelled);
    assert_eq!(saved_count, 2);
    assert_eq!(saved_fp, fp_a);

    // Content SHA-256 deduplication skips both unchanged pages on second pass
    let (_rev2, cands2, skipped_unchanged2, _) =
        collect_pending_embedding_candidates(&conn, base_url, model, false, 50).unwrap();
    assert!(cands2.is_empty());
    assert_eq!(skipped_unchanged2, 2);

    // Pure lexical query "Disaster Recovery" does NOT match rare_url; semantic RRF DOES recall rare_url!
    let lex_only =
        semantic_search_with_rrf(&conn, "Disaster Recovery", base_url, model, None, 10, None)
            .unwrap();
    assert!(!lex_only.semantic_used);
    assert!(lex_only.degraded_to_lexical);
    assert!(lex_only.degradation_reason.is_some());
    assert!(lex_only.items.iter().any(|i| i.url_id == lex_url));
    assert!(!lex_only.items.iter().any(|i| i.url_id == rare_url));

    let query_vec_near_rare = [0.99f32, 0.14, 0.0, 0.0];
    let rrf_res = semantic_search_with_rrf(
        &conn,
        "Disaster Recovery",
        base_url,
        model,
        Some(&query_vec_near_rare),
        10,
        None,
    )
    .unwrap();
    assert!(rrf_res.semantic_used);
    assert!(!rrf_res.degraded_to_lexical);
    assert!(
        rrf_res
            .items
            .iter()
            .any(|i| i.url_id == rare_url && i.semantic_rank.is_some()),
        "RRF semantic branch must recall rare synonym document"
    );

    // Switching model name NEVER mixes old fingerprint vectors -> degrades explicitly to lexical!
    let switched_res = semantic_search_with_rrf(
        &conn,
        "Disaster Recovery",
        base_url,
        "emb-b",
        Some(&query_vec_near_rare),
        10,
        None,
    )
    .unwrap();
    assert!(!switched_res.semantic_used);
    assert!(switched_res.degraded_to_lexical);
    assert!(!switched_res.items.iter().any(|i| i.url_id == rare_url));

    // Status reports 2 stale vectors under emb-b, and purge cleans them up
    let st_b = get_semantic_index_status(&conn, base_url, "emb-b").unwrap();
    assert_eq!(st_b.indexed_current_fingerprint, 0);
    assert_eq!(st_b.stale_fingerprint_vectors, 2);
    let purged = purge_stale_embedding_vectors_v2(&conn, base_url, "emb-b").unwrap();
    assert_eq!(purged, 2);

    // Re-save for deletion cleanup check
    let (rev3, cands3, _, _) =
        collect_pending_embedding_candidates(&conn, base_url, model, false, 50).unwrap();
    let rec3: Vec<_> = cands3
        .into_iter()
        .map(|c| (c.url_id, c.text_sha256, vec![1.0, 0.0, 0.0, 0.0]))
        .collect();
    save_embedding_vectors_v2(&mut conn, rev3, base_url, model, &rec3, None).unwrap();
    delete_visits(&conn, &[rare_visit]).unwrap();
    let remaining_rare_vec: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM embedding_vectors_v2 WHERE url_id = ?1",
            params![rare_url],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        remaining_rare_vec, 0,
        "0-visit deletion must purge embedding_vectors_v2"
    );
}

// ============================================================================
// T53: Two MCP Clients over JSON-RPC 2.0 Stdio, Workspace Scope, Vault Lock, Quota, Expiry, Revoke
// ============================================================================

#[test]
fn t53_mcp_two_clients_stdio_vault_lock_workspace_scope_quota_expiry_and_revocation() {
    let root = std::env::temp_dir().join(format!("browsory_g5_t53_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let vault = create_unlocked_vault(root.clone());

    let (ws_a_id, url_in_ws, url_outside_ws, url_private, url_deleted_id, v_deleted) = vault
        .with_conn(|conn| {
            let src = seed_base_source(conn);
            let now = 1_750_300_000_000i64;
            let (u_in, _v1) = insert_visited_url(
                conn,
                src,
                "https://docs.rs/tauri/latest?secret=strip-me",
                "Tauri Architecture Notes",
                "docs.rs",
                now,
                "t53-in",
            );
            // Insert >3 KiB body to test 2 KiB excerpt truncation
            let long_body = format!("Tauri architecture excerpt. {}", "A".repeat(3500));
            conn.execute(
                "INSERT INTO page_contents(url_id, plain_text, extracted_at) VALUES(?1, ?2, ?3)",
                params![u_in, &long_body, now],
            )?;

            let (u_out, _v2) = insert_visited_url(
                conn,
                src,
                "https://other.example/tauri-outside",
                "Tauri Outside Workspace",
                "other.example",
                now + 1000,
                "t53-out",
            );
            let (u_priv, _v3) = insert_visited_url(
                conn,
                src,
                "https://private.corp.example/tauri-secret",
                "Tauri Private Corp Secret",
                "private.corp.example",
                now + 2000,
                "t53-priv",
            );
            let (u_del, v_del) = insert_visited_url(
                conn,
                src,
                "https://gone.example/tauri-old",
                "Tauri Deleted Page",
                "gone.example",
                now + 3000,
                "t53-del",
            );
            add_privacy_rule(conn, "private.corp.example", "private")?;

            let ws = create_workspace(conn, "Tauri Research", Some("Scoped workspace"))?;
            add_workspace_item(
                conn,
                WorkspaceItemInput {
                    workspace_id: ws.id,
                    url_id: Some(u_in),
                    doc_uuid: None,
                    pinned_version_id: None,
                    quote_anchor: None,
                    quote_text: None,
                    note: Some("Pinned for MCP".into()),
                    tags: vec![],
                },
            )?;
            Ok((ws.id, u_in, u_out, u_priv, u_del, v_del))
        })
        .unwrap();

    // Disallowed write/SQL action must be rejected at grant creation
    vault
        .with_conn(|conn| {
            assert!(create_mcp_grant(
                conn,
                "bad-agent",
                None,
                &["delete_visits".to_string()],
                Some(600),
                None,
                None,
                None
            )
            .is_err());
            assert!(create_mcp_grant(
                conn,
                "sql-agent",
                None,
                &["sql".to_string()],
                Some(600),
                None,
                None,
                None
            )
            .is_err());
            Ok(())
        })
        .unwrap();

    // Client Alpha: scoped to Workspace A, search + read_excerpt, 2048 B excerpt cap
    let alpha = vault
        .with_conn(|conn| {
            create_mcp_grant(
                conn,
                "client-alpha",
                Some(ws_a_id),
                &["search".into(), "read_excerpt".into()],
                Some(600),
                Some(20),
                Some(2048),
                Some(102400),
            )
        })
        .unwrap();

    // Client Beta: unscoped, search ONLY, tiny 1024 B session byte quota
    let beta = vault
        .with_conn(|conn| {
            create_mcp_grant(
                conn,
                "client-beta",
                None,
                &["search".into()],
                Some(600),
                Some(5),
                Some(512),
                Some(1024),
            )
        })
        .unwrap();

    // Verify list_mcp_grants lists both active grants
    let grants = vault.with_read_conn(list_mcp_grants).unwrap();
    assert_eq!(grants.len(), 2);
    assert!(grants.iter().all(|g| g.active));

    // Delete url_deleted_id before MCP calls to test stale/old ID rejection
    vault
        .with_conn(|conn| {
            delete_visits(conn, &[v_deleted])?;
            Ok(())
        })
        .unwrap();

    // Run Client Alpha over real JSON-RPC 2.0 stdio transport
    let alpha_requests = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search","arguments":{"query":"Tauri"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"read_excerpt","arguments":{"url_id":url_in_ws}}}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"read_excerpt","arguments":{"url_id":url_outside_ws}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"read_excerpt","arguments":{"url_id":url_private}}}),
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_excerpt","arguments":{"url_id":url_deleted_id}}}),
        serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"exec_sql","arguments":{"sql":"SELECT * FROM urls"}}}),
    ];
    let stdin_payload = alpha_requests
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut stdout_buf = Vec::new();
    serve_mcp_stdio(
        &vault,
        &alpha.bearer_token,
        BufReader::new(Cursor::new(stdin_payload.as_bytes())),
        &mut stdout_buf,
    )
    .unwrap();
    let alpha_resps: Vec<serde_json::Value> = String::from_utf8(stdout_buf)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(alpha_resps.len(), 8);
    assert_eq!(
        alpha_resps[1]["result"]["tools"].as_array().unwrap().len(),
        2
    );

    // Search in workspace A returns ONLY url_in_ws (never outside, private, or deleted!)
    let search_text = alpha_resps[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let hits: Vec<serde_json::Value> = serde_json::from_str(search_text).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["url_id"], serde_json::json!(url_in_ws));

    // read_excerpt on url_in_ws succeeds and truncates to <= 2048 bytes
    let excerpt_text = alpha_resps[3]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let excerpt_obj: serde_json::Value = serde_json::from_str(excerpt_text).unwrap();
    assert_eq!(excerpt_obj["truncated"], serde_json::json!(true));
    assert!(excerpt_obj["byte_len"].as_u64().unwrap() <= 2048);

    // Out-of-workspace, private, deleted, and exec_sql ALL rejected with JSON-RPC error!
    assert!(
        alpha_resps[4]["error"].is_object(),
        "outside workspace must be rejected"
    );
    assert!(
        alpha_resps[5]["error"].is_object(),
        "private URL must be rejected"
    );
    assert!(
        alpha_resps[6]["error"].is_object(),
        "deleted URL must be rejected"
    );
    assert!(
        alpha_resps[7]["error"].is_object(),
        "exec_sql must be rejected"
    );

    // Client Beta: read_excerpt rejected (action not granted), quota enforced on repeated search!
    vault
        .with_conn_mut(|conn| {
            let err_ungranted = execute_mcp_action(
                conn,
                &beta.bearer_token,
                "read_excerpt",
                &serde_json::json!({"url_id": url_in_ws}),
            )
            .expect_err("client-beta lacks read_excerpt");
            assert!(err_ungranted.to_string().contains("未包含动作"));

            // Exhaust 1024 B session byte quota
            let mut hit_quota = false;
            for _ in 0..20 {
                match execute_mcp_action(
                    conn,
                    &beta.bearer_token,
                    "search",
                    &serde_json::json!({"query": "Tauri"}),
                ) {
                    Ok(_) => {}
                    Err(e) if e.to_string().contains("配额") => {
                        hit_quota = true;
                        break;
                    }
                    Err(e) => panic!("unexpected error: {e}"),
                }
            }
            assert!(
                hit_quota,
                "session byte quota must terminate over-quota calls"
            );
            Ok(())
        })
        .unwrap();

    // Expiry check on Client Alpha
    vault
        .with_conn(|conn| {
            conn.execute(
                "UPDATE mcp_grants SET expires_at = 1 WHERE grant_id = ?1",
                params![&alpha.grant.grant_id],
            )?;
            Ok(())
        })
        .unwrap();
    let expired_err = vault
        .with_conn_mut(|conn| {
            execute_mcp_action(
                conn,
                &alpha.bearer_token,
                "search",
                &serde_json::json!({"query": "Tauri"}),
            )
        })
        .expect_err("expired grant must be rejected");
    assert!(expired_err.to_string().contains("过期"));

    // Issue fresh grant, test immediate revocation AND vault lock rejection!
    let gamma = vault
        .with_conn(|conn| {
            create_mcp_grant(
                conn,
                "client-gamma",
                None,
                &["search".into()],
                Some(600),
                Some(10),
                Some(1024),
                Some(10240),
            )
        })
        .unwrap();
    // Lock vault -> stdio MCP fails closed with 0 bytes leaked!
    vault.lock().unwrap();
    let locked_req = format!(
        "{}\n{}\n",
        serde_json::json!({"jsonrpc":"2.0","id":10,"method":"tools/list"}),
        serde_json::json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"search","arguments":{"query":"Tauri"}}})
    );
    let mut locked_out = Vec::new();
    serve_mcp_stdio(
        &vault,
        &gamma.bearer_token,
        BufReader::new(Cursor::new(locked_req.as_bytes())),
        &mut locked_out,
    )
    .unwrap();
    let locked_resps: Vec<serde_json::Value> = String::from_utf8(locked_out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        locked_resps[0]["error"].is_object(),
        "tools/list must reject when locked"
    );
    assert!(
        locked_resps[1]["error"].is_object(),
        "tools/call must reject when locked"
    );
    assert!(
        !String::from_utf8_lossy(&locked_resps[1].to_string().into_bytes()).contains("Tauri"),
        "0 bytes of history may leak while locked"
    );

    // Revocation check on fresh unlocked vault
    let vault2 = create_unlocked_vault(root.join("v2"));
    let delta = vault2
        .with_conn(|conn| {
            create_mcp_grant(
                conn,
                "client-delta",
                None,
                &["search".into()],
                Some(600),
                Some(10),
                Some(1024),
                Some(10240),
            )
        })
        .unwrap();
    let revoked = vault2
        .with_conn(|conn| revoke_mcp_grant(conn, &delta.grant.grant_id))
        .unwrap();
    assert!(revoked);
    let revoked_err = vault2
        .with_conn_mut(|conn| {
            execute_mcp_action(
                conn,
                &delta.bearer_token,
                "search",
                &serde_json::json!({"query": "Tauri"}),
            )
        })
        .expect_err("revoked grant must be rejected immediately");
    assert!(revoked_err.to_string().contains("撤回"));

    vault2.lock().unwrap();
    drop(vault2);
    drop(vault);
    let _ = std::fs::remove_dir_all(root);
}

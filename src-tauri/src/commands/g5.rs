//! G5 IPC commands:
//! - T50: Explainable local topic suggestions (generate / list / accept / reject / revert)
//! - T51: Grounded AI Q&A with explicit outbound redaction preview & strict citation verification
//! - T52: Model-fingerprinted, deduplicated semantic embeddings v2 & RRF hybrid search with lexical fallback
//! - T53: Local read-only MCP grants & bounded tool dispatch

use tauri::State;

use crate::agent_bridge::{
    create_mcp_grant as bridge_create_mcp_grant, execute_mcp_action as bridge_execute_mcp_action,
    list_mcp_grants as bridge_list_mcp_grants, revoke_mcp_grant as bridge_revoke_mcp_grant,
    McpGrantIssued, McpGrantSummary, McpToolCallResult,
};
use crate::ai::embedding::{
    fetch_embeddings, validate_embedding_batch_size, validate_embedding_result_limit,
};
use crate::ai::grounded_qa::{
    call_grounded_qa_endpoint, verify_and_record_grounded_answer, GroundedQaAnswer,
    OutboundAiPreview,
};
use crate::ai::knowledge::{
    generate_topic_suggestions as repo_generate_topic_suggestions,
    list_topic_suggestions as repo_list_topic_suggestions,
    respond_topic_suggestion as repo_respond_topic_suggestion, TopicSuggestionItem,
};
use crate::ai::semantic::{
    collect_pending_embedding_candidates, compute_model_fingerprint_prefix,
    get_semantic_index_status as repo_get_semantic_index_status, purge_stale_embedding_vectors_v2,
    save_embedding_vectors_v2, semantic_search_with_rrf, SemanticBatchIndexReport,
    SemanticIndexStatus, SemanticSearchResponse, REDACTION_VERSION,
};
use crate::commands::ai::{get_ai_credentials, get_embedding_credentials};
use crate::database::repository::get_privacy_policy_revision;
use crate::database::DbState;
use crate::error::{AppError, AppResult};
use crate::process::jobs::{create_job, global_job_registry, update_job, JobSubmitOutcome};

// -------------------- T50: Local Explainable Topic Suggestions --------------------

#[tauri::command]
pub async fn generate_topic_suggestions(
    limit: Option<usize>,
    db: State<'_, DbState>,
) -> AppResult<Vec<TopicSuggestionItem>> {
    let operation = db.begin_operation()?;
    let cap = limit.unwrap_or(100);
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn_mut(|conn| repo_generate_topic_suggestions(conn, cap));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_topic_suggestions(
    status: Option<String>,
    limit: Option<usize>,
    db: State<'_, DbState>,
) -> AppResult<Vec<TopicSuggestionItem>> {
    let operation = db.begin_operation()?;
    let cap = limit.unwrap_or(100);
    super::blocking::run(move || {
        operation.check()?;
        let result = operation
            .with_read_conn(|conn| repo_list_topic_suggestions(conn, status.as_deref(), cap));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn respond_topic_suggestion(
    suggestion_id: i64,
    decision: String,
    db: State<'_, DbState>,
) -> AppResult<TopicSuggestionItem> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation
            .with_conn_mut(|conn| repo_respond_topic_suggestion(conn, suggestion_id, &decision));
        operation.check()?;
        result
    })
    .await?
}

// -------------------- T51: Grounded AI Q&A --------------------

#[tauri::command]
pub async fn preview_ai_outbound(
    question: String,
    evidence_visit_ids: Vec<i64>,
    include_urls: bool,
    db: State<'_, DbState>,
) -> AppResult<OutboundAiPreview> {
    let operation = db.begin_operation()?;
    let session_generation = operation.session_generation();
    let app_dir = db.app_dir.clone();
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| {
            let (base_url, model, _) = get_ai_credentials(conn, &app_dir)?;
            crate::ai::grounded_qa::issue_bound_ai_preview(
                conn,
                &question,
                &evidence_visit_ids,
                include_urls,
                session_generation,
                &base_url,
                &model,
            )
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn ask_grounded_qa(
    question: String,
    evidence_visit_ids: Vec<i64>,
    include_urls: bool,
    expected_policy_revision: i64,
    preview_token: String,
    db: State<'_, DbState>,
) -> AppResult<GroundedQaAnswer> {
    let trimmed_q = question.trim().to_string();
    if trimmed_q.is_empty() {
        return Err(AppError::Parse("请输入问题内容".into()));
    }
    let operation = db.begin_operation()?;
    let session_generation = operation.session_generation();
    operation
        .run(async {
            let app_dir = db.app_dir.clone();
            let preview_question = trimmed_q.clone();
            let (preview, base_url, model, api_key) =
                super::blocking::with_operation(&operation, move |op| {
                    op.with_read_conn(|conn| {
                        let (base_url, model, api_key) = get_ai_credentials(conn, &app_dir)?;
                        let preview = crate::ai::grounded_qa::consume_and_verify_ai_preview(
                            conn,
                            &preview_question,
                            &preview_token,
                            session_generation,
                            &base_url,
                            &model,
                            &evidence_visit_ids,
                            include_urls,
                            expected_policy_revision,
                        )?;
                        Ok((preview, base_url, model, api_key))
                    })
                })
                .await?;

            // Empty evidence -> deterministic refusal without outbound network request
            if preview.evidence.is_empty() {
                let q_clone = trimmed_q.clone();
                let preview_clone = preview.clone();
                return super::blocking::with_operation(&operation, move |op| {
                    op.with_conn(|conn| {
                        verify_and_record_grounded_answer(conn, &q_clone, &preview_clone, "")
                    })
                })
                .await;
            }

            crate::commands::settings::validate_ai_endpoint(&base_url)
                .map_err(AppError::Security)?;

            // Re-verify policy revision immediately before sending outbound bytes
            let pre_send_rev = super::blocking::with_operation(&operation, move |op| {
                op.with_read_conn(get_privacy_policy_revision)
            })
            .await?;
            if pre_send_rev != expected_policy_revision {
                return Err(AppError::Security(
                    "发送前检测到隐私规则或删除记录变更，已取消外发请求".into(),
                ));
            }

            let raw_answer =
                call_grounded_qa_endpoint(&base_url, &api_key, &model, &trimmed_q, &preview).await;

            match raw_answer {
                Ok(text) => {
                    let q_clone = trimmed_q.clone();
                    let preview_clone = preview.clone();
                    super::blocking::with_operation(&operation, move |op| {
                        op.with_conn(|conn| {
                            verify_and_record_grounded_answer(conn, &q_clone, &preview_clone, &text)
                        })
                    })
                    .await
                }
                Err(err) => {
                    // Per SECURITY.md: outbound failure degrades safely to local search with explanation
                    let fallback_msg = format!(
                        "AI 端点请求失败（{}），已安全降级为本地检索模式，未返回无依据回答。",
                        err
                    );
                    let q_clone = trimmed_q.clone();
                    let rev = preview.policy_revision;
                    super::blocking::with_operation(&operation, move |op| {
                        op.with_conn(|conn| {
                            let current_rev = get_privacy_policy_revision(conn)?;
                            if current_rev != rev {
                                return Err(AppError::Security(
                                    "隐私策略在请求期间变更，已作废本次会话".into(),
                                ));
                            }
                            conn.execute(
                                "INSERT INTO ai_qa_sessions(question, answer, refused, policy_revision, citations_json, created_at)
                                 VALUES(?1, ?2, 1, ?3, '[]', ?4)",
                                rusqlite::params![
                                    &q_clone,
                                    &fallback_msg,
                                    current_rev,
                                    jiff::Timestamp::now().as_millisecond()
                                ],
                            )?;
                            Ok(GroundedQaAnswer {
                                question: q_clone,
                                answer: fallback_msg,
                                refused: true,
                                refusal_reason: Some("endpoint_unavailable_fallback_local".into()),
                                policy_revision: current_rev,
                                citations: vec![],
                                fallback_to_local_search: true,
                            })
                        })
                    })
                    .await
                }
            }
        })
        .await?
}

// -------------------- T52: Fingerprinted Semantic Embeddings v2 & RRF Search --------------------

#[tauri::command]
pub async fn get_semantic_index_status(db: State<'_, DbState>) -> AppResult<SemanticIndexStatus> {
    let operation = db.begin_operation()?;
    let app_dir = db.app_dir.clone();
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| {
            let (base_url, model, _) = get_embedding_credentials(conn, &app_dir)?;
            repo_get_semantic_index_status(conn, &base_url, &model)
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn index_embeddings_v2_batch(
    batch_size: Option<usize>,
    db: State<'_, DbState>,
) -> AppResult<SemanticBatchIndexReport> {
    let operation = db.begin_operation()?;
    operation
        .run(async {
            let limit = validate_embedding_batch_size(batch_size)?;
            let app_dir = db.app_dir.clone();
            let (base_url, emb_model, api_key) =
                super::blocking::with_operation(&operation, move |op| {
                    op.with_read_conn(|conn| get_embedding_credentials(conn, &app_dir))
                })
                .await?;
            crate::commands::settings::validate_ai_endpoint(&base_url)
                .map_err(AppError::Security)?;

            let is_local = crate::commands::settings::is_local_ai_endpoint(&base_url);
            let job_id = super::blocking::with_operation(&operation, move |op| {
                op.with_conn(|conn| {
                    create_job(
                        conn,
                        "semantic_index_v2",
                        "增量构建语义向量索引 (v2)",
                        limit as u64,
                    )
                })
            })
            .await?;
            let handle = match global_job_registry()
                .try_register(job_id.clone(), Some("semantic_index_v2"))?
            {
                JobSubmitOutcome::Acquired(h) => h,
                JobSubmitOutcome::Coalesced { active_job_id } => {
                    let jid_dup = job_id.clone();
                    let _ = super::blocking::with_operation(&operation, move |op| {
                        op.with_conn(|conn| {
                            update_job(
                                conn,
                                &jid_dup,
                                0,
                                Some("cancelled"),
                                Some("已有运行中的语义向量索引任务，已合并跳过"),
                            )
                        })
                    })
                    .await;
                    return Err(AppError::Other(format!(
                        "已有正在运行的语义向量索引任务 ({active_job_id})"
                    )));
                }
            };
            let cancel_token = handle.cancel_token();

            let base_for_collect = base_url.clone();
            let model_for_collect = emb_model.clone();
            let (policy_rev, candidates, skipped_unchanged, skipped_sensitive) =
                super::blocking::with_operation(&operation, move |op| {
                    op.with_read_conn(|conn| {
                        collect_pending_embedding_candidates(
                            conn,
                            &base_for_collect,
                            &model_for_collect,
                            is_local,
                            limit,
                        )
                    })
                })
                .await?;

            if candidates.is_empty() {
                let jid_done = job_id.clone();
                let _ = super::blocking::with_operation(&operation, move |op| {
                    op.with_conn(|conn| {
                        update_job(
                            conn,
                            &jid_done,
                            0,
                            Some("completed"),
                            Some("所有候选页面内容指纹均已最新"),
                        )
                    })
                })
                .await;
                return Ok(SemanticBatchIndexReport {
                    model_fingerprint: compute_model_fingerprint_prefix(
                        &base_url,
                        &emb_model,
                        REDACTION_VERSION,
                    ),
                    indexed_count: 0,
                    skipped_unchanged_count: skipped_unchanged,
                    skipped_sensitive_count: skipped_sensitive,
                    cancelled: false,
                });
            }

            if handle.is_cancelled() {
                let jid_c = job_id.clone();
                let _ = super::blocking::with_operation(&operation, move |op| {
                    op.with_conn(|conn| {
                        update_job(conn, &jid_c, 0, Some("cancelled"), Some("用户已取消"))
                    })
                })
                .await;
                return Ok(SemanticBatchIndexReport {
                    model_fingerprint: compute_model_fingerprint_prefix(
                        &base_url,
                        &emb_model,
                        REDACTION_VERSION,
                    ),
                    indexed_count: 0,
                    skipped_unchanged_count: skipped_unchanged,
                    skipped_sensitive_count: skipped_sensitive,
                    cancelled: true,
                });
            }

            // Re-verify policy revision before outbound call
            let pre_send_rev = super::blocking::with_operation(&operation, move |op| {
                op.with_read_conn(get_privacy_policy_revision)
            })
            .await?;
            if pre_send_rev != policy_rev {
                let jid_rev = job_id.clone();
                let _ = super::blocking::with_operation(&operation, move |op| {
                    op.with_conn(|conn| {
                        update_job(
                            conn,
                            &jid_rev,
                            0,
                            Some("cancelled"),
                            Some("发送向量请求前隐私规则或删除记录已变更"),
                        )
                    })
                })
                .await;
                return Err(AppError::Security(
                    "发送向量请求前隐私规则或删除记录已变更，已取消本次批次".into(),
                ));
            }

            let text_refs: Vec<&str> = candidates
                .iter()
                .map(|c| c.redacted_text.as_str())
                .collect();
            let embeddings = fetch_embeddings(&base_url, &api_key, &emb_model, &text_refs).await;
            let embeddings = match embeddings {
                Ok(v) => v,
                Err(err) => {
                    let jid_f = job_id.clone();
                    let msg = err.to_string();
                    let _ = super::blocking::with_operation(&operation, move |op| {
                        op.with_conn(|conn| update_job(conn, &jid_f, 0, Some("failed"), Some(&msg)))
                    })
                    .await;
                    return Err(err);
                }
            };

            let records: Vec<(i64, String, Vec<f32>)> = candidates
                .into_iter()
                .zip(embeddings)
                .map(|(c, vec)| (c.url_id, c.text_sha256, vec))
                .collect();
            let base_for_save = base_url.clone();
            let model_for_save = emb_model.clone();
            let cancel_for_save = cancel_token.clone();
            let save_res = super::blocking::with_operation(&operation, move |op| {
                op.with_conn_mut(|conn| {
                    save_embedding_vectors_v2(
                        conn,
                        policy_rev,
                        &base_for_save,
                        &model_for_save,
                        &records,
                        Some(cancel_for_save.as_ref()),
                    )
                })
            })
            .await;
            let (fp, saved, cancelled) = match save_res {
                Ok(v) => v,
                Err(err) => {
                    let jid_f = job_id.clone();
                    let msg = err.to_string();
                    let _ = super::blocking::with_operation(&operation, move |op| {
                        op.with_conn(|conn| update_job(conn, &jid_f, 0, Some("failed"), Some(&msg)))
                    })
                    .await;
                    return Err(err);
                }
            };

            let jid_end = job_id.clone();
            let final_status = if cancelled { "cancelled" } else { "completed" };
            let _ = super::blocking::with_operation(&operation, move |op| {
                op.with_conn(|conn| {
                    update_job(conn, &jid_end, saved as u64, Some(final_status), None)
                })
            })
            .await;

            Ok(SemanticBatchIndexReport {
                model_fingerprint: fp,
                indexed_count: saved,
                skipped_unchanged_count: skipped_unchanged,
                skipped_sensitive_count: skipped_sensitive,
                cancelled,
            })
        })
        .await?
}

#[tauri::command]
pub async fn purge_stale_semantic_vectors(db: State<'_, DbState>) -> AppResult<usize> {
    let operation = db.begin_operation()?;
    let app_dir = db.app_dir.clone();
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn(|conn| {
            let (base_url, model, _) = get_embedding_credentials(conn, &app_dir)?;
            purge_stale_embedding_vectors_v2(conn, &base_url, &model)
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn semantic_search_v2(
    query: String,
    limit: Option<usize>,
    use_semantic: Option<bool>,
    db: State<'_, DbState>,
) -> AppResult<SemanticSearchResponse> {
    let operation = db.begin_operation()?;
    operation
        .run(async {
            let lim = validate_embedding_result_limit(limit, 20)?;
            let trimmed = query.trim().to_string();
            let app_dir = db.app_dir.clone();
            let (base_url, emb_model, api_key, policy_rev) =
                super::blocking::with_operation(&operation, move |op| {
                    op.with_read_conn(|conn| {
                        let (b, m, k) = get_embedding_credentials(conn, &app_dir)?;
                        let rev = get_privacy_policy_revision(conn)?;
                        Ok((b, m, k, rev))
                    })
                })
                .await?;

            let mut query_vector: Option<Vec<f32>> = None;
            let mut semantic_error: Option<String> = None;

            if use_semantic.unwrap_or(false) && !trimmed.is_empty() {
                if let Err(err) = crate::commands::settings::validate_ai_endpoint(&base_url) {
                    semantic_error = Some(format!("语义端点校验失败（{err}），已回退词法检索"));
                } else {
                    let is_local = crate::commands::settings::is_local_ai_endpoint(&base_url);
                    if api_key.trim().is_empty() && !is_local {
                        semantic_error = Some("未配置云端向量 API 密钥，已回退词法检索".into());
                    } else {
                        let safe_query =
                            crate::ai::privacy::sanitize_prompt_for_ai(&trimmed, is_local);
                        match fetch_embeddings(
                            &base_url,
                            &api_key,
                            &emb_model,
                            &[safe_query.as_str()],
                        )
                        .await
                        {
                            Ok(mut vecs) => {
                                query_vector = vecs.pop();
                            }
                            Err(err) => {
                                semantic_error =
                                    Some(format!("查询向量生成失败（{err}），已回退词法检索"));
                            }
                        }
                    }
                }
            }

            let base_q = base_url.clone();
            let model_q = emb_model.clone();
            super::blocking::with_operation(&operation, move |op| {
                op.with_read_conn(|conn| {
                    let current_rev = get_privacy_policy_revision(conn)?;
                    if current_rev != policy_rev {
                        return Err(AppError::Security(
                            "隐私策略或删除记录在检索期间变更，已作废在途语义检索结果".into(),
                        ));
                    }
                    semantic_search_with_rrf(
                        conn,
                        &trimmed,
                        &base_q,
                        &model_q,
                        query_vector.as_deref(),
                        lim,
                        semantic_error,
                    )
                })
            })
            .await
        })
        .await?
}

// -------------------- T53: Local Read-Only MCP Grants & Dispatch --------------------

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_mcp_grant(
    client_name: String,
    workspace_id: Option<i64>,
    allowed_actions: Vec<String>,
    ttl_seconds: Option<i64>,
    max_results_per_call: Option<i64>,
    max_excerpt_bytes: Option<i64>,
    max_session_bytes: Option<i64>,
    db: State<'_, DbState>,
) -> AppResult<McpGrantIssued> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn(|conn| {
            bridge_create_mcp_grant(
                conn,
                &client_name,
                workspace_id,
                &allowed_actions,
                ttl_seconds,
                max_results_per_call,
                max_excerpt_bytes,
                max_session_bytes,
            )
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_mcp_grants(db: State<'_, DbState>) -> AppResult<Vec<McpGrantSummary>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(bridge_list_mcp_grants);
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn revoke_mcp_grant(grant_id: String, db: State<'_, DbState>) -> AppResult<bool> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn(|conn| bridge_revoke_mcp_grant(conn, &grant_id));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn execute_mcp_tool_call(
    grant_token: String,
    action: String,
    arguments: serde_json::Value,
    db: State<'_, DbState>,
) -> AppResult<McpToolCallResult> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn_mut(|conn| {
            bridge_execute_mcp_action(conn, &grant_token, &action, &arguments)
        });
        operation.check()?;
        result
    })
    .await?
}

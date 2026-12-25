use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tauri::State;

type AnalyticsCacheKey = (
    u64,
    i64,
    i64,
    i64,
    Option<u32>,
    Option<i64>,
    Option<i64>,
    bool,
);

fn analytics_cache() -> &'static Mutex<HashMap<AnalyticsCacheKey, AnalyticsSummary>> {
    static CACHE: OnceLock<Mutex<HashMap<AnalyticsCacheKey, AnalyticsSummary>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

use crate::database::models::{
    AnalyticsSummary, DomainDetail, DomainDynamics, ForgetCommitResult, ForgetPreview,
    HistoryFilter, HistoryFilterSource, HistoryPageResult, LinkHealthStatus, OnThisDayResult,
    ResearchSession, ResumeSuggestion, SmartCollection, TakeoutImportSummary, VisitDetail,
    WebMemoryAnswer, WebsiteRankingItem,
};
use crate::database::repository::{
    create_smart_collection as repo_create_smart_collection,
    delete_smart_collection as repo_delete_smart_collection,
    delete_visits_checked as repo_delete_visits,
    get_analytics_summary_with_options as repo_get_analytics_summary_with_options,
    get_domain_detail as repo_get_domain_detail, get_domain_dynamics as repo_get_domain_dynamics,
    get_on_this_day as repo_get_on_this_day, get_privacy_policy_revision,
    get_research_sessions as repo_get_research_sessions,
    get_research_sessions_for_ai as repo_get_research_sessions_for_ai,
    get_visit_detail as repo_get_visit_detail, get_website_ranking as repo_get_website_ranking,
    is_url_excluded_for_ai, is_url_hidden, list_smart_collections as repo_list_smart_collections,
    query_history,
};
use crate::database::DbState;
use crate::error::AppResult;

#[tauri::command]
pub async fn get_history_page(
    filter: HistoryFilter,
    db: State<'_, DbState>,
) -> AppResult<HistoryPageResult> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| query_history(conn, &filter));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_history_filter_sources(
    db: State<'_, DbState>,
) -> AppResult<Vec<HistoryFilterSource>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(
            crate::database::repository::history_query::list_history_filter_sources,
        );
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_visit_detail(
    visit_id: i64,
    db: State<'_, DbState>,
) -> AppResult<Option<VisitDetail>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| repo_get_visit_detail(conn, visit_id));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn delete_visits(visit_ids: Vec<i64>, db: State<'_, DbState>) -> AppResult<u32> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let conn_arc = operation.connection()?;
            let conn = conn_arc.lock()?;
            repo_delete_visits(&conn, &visit_ids, || operation.check())
        })();
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn preview_forget(
    url_id: i64,
    include_variants: Option<bool>,
    delete_retained_references: Option<bool>,
    db: State<'_, DbState>,
) -> AppResult<ForgetPreview> {
    let operation = db.begin_operation()?;
    let session_generation = operation.session_generation();
    let include_variants = include_variants.unwrap_or(false);
    let delete_retained_references = delete_retained_references.unwrap_or(true);
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| {
            crate::database::repository::deletion::preview_forget_page_with_options(
                conn,
                url_id,
                include_variants,
                delete_retained_references,
                session_generation,
            )
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn commit_forget(
    preview_token: String,
    expected_url_id: i64,
    expected_include_variants: bool,
    expected_delete_retained_references: Option<bool>,
    db: State<'_, DbState>,
) -> AppResult<ForgetCommitResult> {
    let operation = db.begin_operation()?;
    let session_generation = operation.session_generation();
    super::blocking::run(move || {
        operation.check()?;
        let result = (|| {
            let conn_arc = operation.connection()?;
            let mut conn = conn_arc.lock()?;
            crate::database::repository::deletion::commit_forget_page_with_options(
                &mut conn,
                &preview_token,
                session_generation,
                Some(expected_url_id),
                Some(expected_include_variants),
                expected_delete_retained_references,
            )
        })();
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn search_v2(
    request: crate::search::SearchV2Request,
    db: State<'_, DbState>,
) -> AppResult<crate::search::SearchV2Response> {
    let operation = db.begin_operation()?;
    let cancelled = operation.cancellation_probe();
    super::blocking::run(move || {
        operation.check()?;
        let result =
            operation.with_read_conn(|conn| crate::search::search_v2(conn, &request, cancelled));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_analytics(
    days: Option<u32>,
    start_time: Option<i64>,
    end_time: Option<i64>,
    summary_only: Option<bool>,
    db: State<'_, DbState>,
) -> AppResult<AnalyticsSummary> {
    let operation = db.begin_operation()?;
    let session_gen = operation.session_generation();
    let summary_flag = summary_only.unwrap_or(false);
    super::blocking::run(move || {
        operation.check()?;
        let (policy_rev, visit_count, max_visit_id) = operation.with_read_conn(|conn| {
            let rev = get_privacy_policy_revision(conn)?;
            let (cnt, max_id): (i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM visits",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((rev, cnt, max_id))
        })?;
        let cache_key = (
            session_gen,
            policy_rev,
            visit_count,
            max_visit_id,
            days,
            start_time,
            end_time,
            summary_flag,
        );
        if let Ok(guard) = analytics_cache().lock() {
            if let Some(cached) = guard.get(&cache_key) {
                let mut hit = cached.clone();
                hit.from_cache = true;
                operation.check()?;
                return Ok(hit);
            }
        }
        let mut summary = operation.with_read_conn(|conn| {
            repo_get_analytics_summary_with_options(conn, start_time, end_time, days, summary_flag)
        })?;
        summary.policy_revision = policy_rev;
        summary.from_cache = false;
        operation.check()?;
        if let Ok(mut guard) = analytics_cache().lock() {
            // Keep cache strictly bounded and purge older sessions/policy revisions.
            guard.retain(|k, _| k.0 == session_gen && k.1 == policy_rev);
            if guard.len() >= 32 {
                guard.clear();
            }
            guard.insert(cache_key, summary.clone());
        }
        Ok(summary)
    })
    .await?
}

#[tauri::command]
pub async fn export_history(
    options: crate::export::ExportOptions,
    db: State<'_, DbState>,
) -> AppResult<usize> {
    let operation = db.begin_operation()?;
    let app_dir = db.app_dir.clone();
    super::blocking::run(move || {
        operation.check()?;
        super::export_destination::validate(&app_dir, std::path::Path::new(&options.file_path))?;

        let result = operation.with_read_conn(|conn| {
            crate::export::export_history_to_file_checked(conn, &options, || operation.check())
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn toggle_favorite(url_id: i64, db: State<'_, DbState>) -> AppResult<bool> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let conn_arc = operation.connection()?;
            let conn = conn_arc.lock()?;
            crate::database::repository::toggle_favorite(&conn, url_id)
        })();
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_tags(db: State<'_, DbState>) -> AppResult<Vec<crate::database::models::TagItem>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(crate::database::repository::list_tags);
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn add_tag_to_url(
    url_id: i64,
    tag_name: String,
    db: State<'_, DbState>,
) -> AppResult<()> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let conn_arc = operation.connection()?;
            let conn = conn_arc.lock()?;
            crate::database::repository::add_tag_to_url(&conn, url_id, &tag_name)
        })();
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn remove_tag_from_url(
    url_id: i64,
    tag_name: String,
    db: State<'_, DbState>,
) -> AppResult<()> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let conn_arc = operation.connection()?;
            let conn = conn_arc.lock()?;
            crate::database::repository::remove_tag_from_url(&conn, url_id, &tag_name)
        })();
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_research_sessions(
    days: Option<u32>,
    limit: Option<u32>,
    db: State<'_, DbState>,
) -> AppResult<Vec<ResearchSession>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| {
            repo_get_research_sessions(conn, days, limit.unwrap_or(50).clamp(1, 500))
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_website_ranking(
    start_time: Option<i64>,
    end_time: Option<i64>,
    limit: Option<u32>,
    db: State<'_, DbState>,
) -> AppResult<Vec<WebsiteRankingItem>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation
            .with_read_conn(|conn| repo_get_website_ranking(conn, start_time, end_time, limit));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_domain_detail(
    domain: String,
    start_time: Option<i64>,
    end_time: Option<i64>,
    db: State<'_, DbState>,
) -> AppResult<DomainDetail> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation
            .with_read_conn(|conn| repo_get_domain_detail(conn, &domain, start_time, end_time));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_domain_dynamics(
    start_time: Option<i64>,
    end_time: Option<i64>,
    db: State<'_, DbState>,
) -> AppResult<DomainDynamics> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result =
            operation.with_read_conn(|conn| repo_get_domain_dynamics(conn, start_time, end_time));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_on_this_day(
    target_date: Option<String>,
    year: Option<i32>,
    page: Option<u32>,
    page_size: Option<u32>,
    db: State<'_, DbState>,
) -> AppResult<OnThisDayResult> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation
            .with_read_conn(|conn| repo_get_on_this_day(conn, target_date, year, page, page_size));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_smart_collections(db: State<'_, DbState>) -> AppResult<Vec<SmartCollection>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(repo_list_smart_collections);
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn create_smart_collection(
    name: String,
    query: String,
    filter_json: Option<String>,
    db: State<'_, DbState>,
) -> AppResult<SmartCollection> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let conn_arc = operation.connection()?;
            let conn = conn_arc.lock()?;
            repo_create_smart_collection(&conn, &name, &query, filter_json.as_deref())
        })();
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn delete_smart_collection(id: i64, db: State<'_, DbState>) -> AppResult<()> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let conn_arc = operation.connection()?;
            let conn = conn_arc.lock()?;
            repo_delete_smart_collection(&conn, id)
        })();
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn ask_web_memory(
    question: String,
    db: State<'_, DbState>,
) -> Result<WebMemoryAnswer, String> {
    // Keep the legacy IPC shape for older clients, but never assemble or send
    // evidence outside the one-use preview flow in g5::ask_grounded_qa.
    let _operation = db.begin_operation().map_err(|e| e.to_string())?;
    drop(question);
    Err("AI_PREVIEW_REQUIRED".into())
}

#[tauri::command]
pub async fn get_resume_suggestion(db: State<'_, DbState>) -> Result<ResumeSuggestion, String> {
    let operation = db.begin_operation().map_err(|e| e.to_string())?;
    let db_state = db.inner().clone();
    operation.run(async {

    let (policy_rev, latest_session) = super::blocking::with_operation(&operation, |operation| {
        operation.with_read_conn(|conn| {
            let rev = get_privacy_policy_revision(conn)?;
            let item = repo_get_research_sessions_for_ai(conn, Some(7), 1)?
                .into_iter()
                .next();
            Ok((rev, item))
        })
    }).await.map_err(|e| e.to_string())?;

    let session = match latest_session {
        Some(s) => s,
        None => {
            return Err("近期暂无连续的研究会话记录，无法生成续研建议".to_string());
        }
    };

    let start_time_str = jiff::Timestamp::from_millisecond(session.start_time)
        .map(|dt| dt.strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();

    let duration_mins = (session.duration_secs / 60).max(1);

    let system_prompt = "你是一个高效的个人研究助理与认知续航助手。\n\
        用户提供其最近一次连续研究探索会话（Research Session）的概要信息。\n\
        请给出精准的【断点续研建议】，包含两部分：\n\
        1. 简要说明用户当时在研究/解决什么核心议题（1-2句话）；\n\
        2. 列出 3 点最具操作性的下一步续研行动建议（每点以 - 开头）。\n\
        输出格式请保持简洁规范，无需多余寒暄。";

    let prompt = format!(
        "最近会话时间：{}\n持续时长：约 {} 分钟\n访问页面数：{} 个\n核心主导域名：{}\n代表性网页标题：{}\n浏览器：{}\n\n请为用户生成断点续研与下一步探索建议：",
        start_time_str,
        duration_mins,
        session.visit_count,
        session.dominant_domain,
        session.sample_title,
        session.browser
    );

    let ai_text = crate::commands::settings::execute_ai_completion_checked(
        prompt,
        Some(system_prompt.to_string()),
        policy_rev,
        &db_state,
        &operation,
    )
    .await?;

    let mut next_steps = Vec::new();
    let mut summary_lines = Vec::new();

    for line in ai_text.lines() {
        let trimmed = line.trim();
        let is_numbered = trimmed.chars().next().is_some_and(|c| c.is_ascii_digit())
            && trimmed.chars().nth(1) == Some('.');

        if trimmed.starts_with('-') || trimmed.starts_with('*') || is_numbered {
            next_steps.push(
                trimmed
                    .trim_start_matches(|c: char| {
                        c == '-' || c == '*' || c.is_ascii_digit() || c == '.' || c == ' '
                    })
                    .to_string(),
            );
        } else if !trimmed.is_empty() {
            summary_lines.push(trimmed);
        }
    }

    let summary = if summary_lines.is_empty() {
        format!(
            "您在 {} 集中研读了关于 {} 的内容（{} 个页面）。",
            start_time_str, session.dominant_domain, session.visit_count
        )
    } else {
        summary_lines.join("\n")
    };

    if next_steps.is_empty() {
        next_steps.push(format!(
            "继续深入阅读 {} 相关文档与资源",
            session.dominant_domain
        ));
        next_steps.push("回顾该会话中停留时间最长的重要页面".to_string());
        next_steps.push("整理核心结论或将其保存至个人笔记".to_string());
    }

    Ok(ResumeSuggestion {
        session,
        summary,
        next_steps,
    })

    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn import_takeout_file(
    file_path: String,
    db: State<'_, DbState>,
) -> Result<TakeoutImportSummary, String> {
    let operation = db.begin_operation().map_err(|e| e.to_string())?;
    super::blocking::run(move || {
        operation.check().map_err(|e| e.to_string())?;
        let probe = operation.cancellation_probe();
        // Parsing owns no live connection, so readers remain available.
        let prepared = crate::history::takeout::prepare_google_takeout_file_checked(
            std::path::Path::new(&file_path),
            probe.clone(),
        )
        .map_err(|e| e.to_string())?;
        operation.check().map_err(|e| e.to_string())?;
        let conn_arc = operation.connection().map_err(|e| e.to_string())?;
        let mut conn = conn_arc.lock().map_err(|e| e.to_string())?;
        let result =
            crate::history::takeout::commit_google_takeout_file(&mut conn, prepared, probe)
                .map_err(|e| e.to_string());
        operation.check().map_err(|e| e.to_string())?;
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn check_link_health(
    url_id: i64,
    db: State<'_, DbState>,
) -> Result<LinkHealthStatus, String> {
    let operation = db.begin_operation().map_err(|e| e.to_string())?;
    operation
        .run(async {
            let (url, policy_rev) = super::blocking::with_operation(&operation, move |operation| {
                operation.with_read_conn(|conn| {
                    let rev = get_privacy_policy_revision(conn)?;
                    let row: Option<(String, String, bool)> =
                        rusqlite::OptionalExtension::optional(conn.query_row(
                            "SELECT u.url, COALESCE(u.domain, ''),
                                        EXISTS(SELECT 1 FROM visits v WHERE v.url_id = u.id)
                                 FROM urls u WHERE u.id = ?1",
                            rusqlite::params![url_id],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, i64>(2)? == 1,
                                ))
                            },
                        ))?;
                    let Some((url, domain, has_visits)) = row else {
                        return Err(crate::error::AppError::Other("未找到目标链接记录".into()));
                    };
                    if !has_visits {
                        return Err(crate::error::AppError::Security(
                            "该链接已无有效访问记录，禁止外发探测".into(),
                        ));
                    }
                    if is_url_excluded_for_ai(conn, &domain, &url)? {
                        return Err(crate::error::AppError::Security(
                            "该链接受隐私规则或非公开协议保护，禁止外发探测".into(),
                        ));
                    }
                    Ok((url, rev))
                })
            })
            .await
            .map_err(|e| e.to_string())?;

            let (status_code, is_alive, error_message) =
                crate::history::health::probe_url_status_for_operation(&url, &operation).await;
            let now = jiff::Timestamp::now().as_millisecond();
            let wayback_url = crate::history::health::build_wayback_url(&url);

            let write_error = error_message.clone();
            let verify_url = url.clone();
            super::blocking::with_operation(&operation, move |operation| {
                operation.with_conn(|conn| {
                    let current_rev = get_privacy_policy_revision(conn)?;
                    if current_rev != policy_rev {
                        return Err(crate::error::AppError::Security(
                            "隐私规则或删除记录在探测期间发生变更，已放弃写入状态".into(),
                        ));
                    }
                    let row: Option<(String, String, bool)> =
                        rusqlite::OptionalExtension::optional(conn.query_row(
                            "SELECT u.url, COALESCE(u.domain, ''),
                                    EXISTS(SELECT 1 FROM visits v WHERE v.url_id = u.id)
                             FROM urls u WHERE u.id = ?1",
                            rusqlite::params![url_id],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, i64>(2)? == 1,
                                ))
                            },
                        ))?;
                    let Some((current_url, current_domain, has_visits)) = row else {
                        return Err(crate::error::AppError::Security(
                            "目标链接在探测期间已删除，已放弃写入状态".into(),
                        ));
                    };
                    if !has_visits
                        || current_url != verify_url
                        || is_url_excluded_for_ai(conn, &current_domain, &current_url)?
                    {
                        return Err(crate::error::AppError::Security(
                            "目标链接已受隐私规则保护或失去活跃访问记录，已放弃写入状态".into(),
                        ));
                    }
                    conn.execute(
                        r#"
            INSERT INTO link_health (url_id, status_code, is_alive, last_checked_at, error_message)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(url_id) DO UPDATE SET
                status_code = excluded.status_code,
                is_alive = excluded.is_alive,
                last_checked_at = excluded.last_checked_at,
                error_message = excluded.error_message
            "#,
                        rusqlite::params![
                            url_id,
                            status_code.map(|c| c as i64),
                            if is_alive { 1 } else { 0 },
                            now,
                            write_error
                        ],
                    )
                    .map_err(Into::into)
                })
            })
            .await
            .map_err(|e| e.to_string())?;

            Ok(LinkHealthStatus {
                url_id,
                url,
                status_code,
                is_alive,
                last_checked_at: now,
                error_message,
                wayback_url,
            })
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_link_health(
    url_id: i64,
    db: State<'_, DbState>,
) -> Result<Option<LinkHealthStatus>, String> {
    let operation = db.begin_operation().map_err(|e| e.to_string())?;
    super::blocking::run(move || {
        operation.check().map_err(|error| error.to_string())?;
        let result = operation
            .with_read_conn(|conn| {
                let row: Option<(String, String, bool)> =
                    rusqlite::OptionalExtension::optional(conn.query_row(
                        "SELECT u.url, COALESCE(u.domain, ''),
                                EXISTS(SELECT 1 FROM visits v WHERE v.url_id = u.id)
                         FROM urls u WHERE u.id = ?1",
                        rusqlite::params![url_id],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, i64>(2)? == 1,
                            ))
                        },
                    ))?;
                let Some((url, domain, has_visits)) = row else {
                    return Ok(None);
                };
                if !has_visits || is_url_hidden(conn, &domain, &url)? {
                    return Ok(None);
                }
                crate::history::health::get_url_health(conn, url_id)
            })
            .map_err(|e| e.to_string());
        operation.check().map_err(|e| e.to_string())?;
        result
    })
    .await
    .map_err(|error| error.to_string())?
}

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// Maximum concurrent + queued background jobs tracked by the process runtime (ARCHITECTURE.md).
pub const MAX_BACKGROUND_QUEUE_CAPACITY: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundJob {
    pub id: String,
    pub job_type: String,
    pub title: String,
    pub status: String,
    pub progress_current: u64,
    pub progress_total: u64,
    pub message: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Default)]
struct RuntimeRegistryState {
    active: HashMap<String, Arc<AtomicBool>>,
    dedup_keys: HashMap<String, String>,
    coalesced_rechecks: HashSet<String>,
}

/// Process-wide background job execution registry providing bounded capacity,
/// dedup coalescing, and live cooperative cancellation tokens (T22).
pub struct JobRuntimeRegistry {
    state: Mutex<RuntimeRegistryState>,
}

pub enum JobSubmitOutcome<'a> {
    Acquired(JobExecutionHandle<'a>),
    Coalesced { active_job_id: String },
}

pub struct JobExecutionHandle<'a> {
    registry: &'a JobRuntimeRegistry,
    job_id: String,
    dedup_key: Option<String>,
    cancelled: Arc<AtomicBool>,
}

impl<'a> JobExecutionHandle<'a> {
    pub fn job_id(&self) -> &str {
        &self.job_id
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    /// Consumes and reports whether a duplicate request arrived while this job was running.
    pub fn take_coalesced_recheck(&self) -> bool {
        let Some(key) = &self.dedup_key else {
            return false;
        };
        self.registry
            .state
            .lock()
            .map(|mut guard| guard.coalesced_rechecks.remove(key))
            .unwrap_or(false)
    }
}

impl Drop for JobExecutionHandle<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.registry.state.lock() {
            guard.active.remove(&self.job_id);
            if let Some(key) = &self.dedup_key {
                if guard.dedup_keys.get(key).map(String::as_str) == Some(self.job_id.as_str()) {
                    guard.dedup_keys.remove(key);
                }
            }
        }
    }
}

impl JobRuntimeRegistry {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RuntimeRegistryState::default()),
        }
    }

    pub fn try_register(
        &self,
        job_id: impl Into<String>,
        dedup_key: Option<&str>,
    ) -> AppResult<JobSubmitOutcome<'_>> {
        let job_id = job_id.into();
        let mut guard = self
            .state
            .lock()
            .map_err(|_| AppError::System("后台作业注册表锁不可用".into()))?;
        if let Some(key) = dedup_key {
            if let Some(existing_id) = guard.dedup_keys.get(key).cloned() {
                guard.coalesced_rechecks.insert(key.to_string());
                return Ok(JobSubmitOutcome::Coalesced {
                    active_job_id: existing_id,
                });
            }
        }
        if guard.active.len() >= MAX_BACKGROUND_QUEUE_CAPACITY {
            return Err(AppError::Sync(format!(
                "BUSY: 后台作业队列已达上限 ({MAX_BACKGROUND_QUEUE_CAPACITY})，请稍候重试"
            )));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        guard.active.insert(job_id.clone(), cancelled.clone());
        if let Some(key) = dedup_key {
            guard.dedup_keys.insert(key.to_string(), job_id.clone());
        }
        Ok(JobSubmitOutcome::Acquired(JobExecutionHandle {
            registry: self,
            job_id,
            dedup_key: dedup_key.map(str::to_string),
            cancelled,
        }))
    }

    pub fn request_cancel(&self, job_id: &str) -> bool {
        self.state
            .lock()
            .ok()
            .and_then(|guard| {
                guard.active.get(job_id).map(|flag| {
                    flag.store(true, Ordering::Release);
                    true
                })
            })
            .unwrap_or(false)
    }

    pub fn active_count(&self) -> usize {
        self.state.lock().map(|g| g.active.len()).unwrap_or(0)
    }
}

impl Default for JobRuntimeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL_JOB_REGISTRY: OnceLock<JobRuntimeRegistry> = OnceLock::new();

pub fn global_job_registry() -> &'static JobRuntimeRegistry {
    GLOBAL_JOB_REGISTRY.get_or_init(JobRuntimeRegistry::new)
}

/// Marks orphaned `queued`/`running`/`cancelling` DB jobs from a previous crash or restart
/// as `interrupted` so startup state is honest and idempotent local jobs can be resumed (T22).
pub fn recover_interrupted_jobs(conn: &Connection) -> AppResult<usize> {
    let now = jiff::Timestamp::now().as_millisecond();
    let affected = conn.execute(
        r#"
        UPDATE background_jobs
        SET status = 'interrupted',
            message = '应用重启前未完成，已标记为中断，可安全重新执行',
            updated_at = ?1
        WHERE status IN ('queued', 'running', 'cancelling')
        "#,
        params![now],
    )?;
    Ok(affected)
}

pub fn create_job(conn: &Connection, job_type: &str, title: &str, total: u64) -> AppResult<String> {
    let job_id = format!("job_{}", Uuid::new_v4());
    let now = jiff::Timestamp::now().as_millisecond();

    conn.execute(
        r#"
        INSERT INTO background_jobs (id, job_type, title, status, progress_current, progress_total, message, created_at, updated_at)
        VALUES (?1, ?2, ?3, 'running', 0, ?4, '任务已启动', ?5, ?5)
        "#,
        params![job_id, job_type, title, total as i64, now],
    )?;

    Ok(job_id)
}

pub fn update_job(
    conn: &Connection,
    job_id: &str,
    current: u64,
    status: Option<&str>,
    message: Option<&str>,
) -> AppResult<()> {
    let now = jiff::Timestamp::now().as_millisecond();
    let status_val = status.unwrap_or("running");

    conn.execute(
        r#"
        UPDATE background_jobs
        SET progress_current = ?1,
            status = ?2,
            message = COALESCE(?3, message),
            updated_at = ?4
        WHERE id = ?5
        "#,
        params![current as i64, status_val, message, now, job_id],
    )?;

    Ok(())
}

pub fn cancel_job(conn: &Connection, job_id: &str) -> AppResult<()> {
    let was_live = global_job_registry().request_cancel(job_id);
    let now = jiff::Timestamp::now().as_millisecond();
    let target_status = if was_live { "cancelling" } else { "cancelled" };
    let msg = if was_live {
        "正在取消运行中的后台任务..."
    } else {
        "任务已被用户手动取消"
    };
    conn.execute(
        r#"
        UPDATE background_jobs
        SET status = ?1,
            message = ?2,
            updated_at = ?3
        WHERE id = ?4 AND status IN ('queued', 'running', 'cancelling')
        "#,
        params![target_status, msg, now, job_id],
    )?;
    Ok(())
}

pub fn list_jobs(conn: &Connection, limit: u32) -> AppResult<Vec<BackgroundJob>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT id, job_type, title, status, progress_current, progress_total, message, created_at, updated_at
        FROM background_jobs
        ORDER BY updated_at DESC
        LIMIT ?1
        "#,
    )?;

    let rows = stmt.query_map(params![limit], |r| {
        Ok(BackgroundJob {
            id: r.get(0)?,
            job_type: r.get(1)?,
            title: r.get(2)?,
            status: r.get(3)?,
            progress_current: r.get::<_, i64>(4)? as u64,
            progress_total: r.get::<_, i64>(5)? as u64,
            message: r.get(6)?,
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
        })
    })?;

    Ok(rows.flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations::run_migrations;

    #[test]
    fn test_background_jobs_crud() {
        let mut conn = Connection::open_in_memory().unwrap();
        run_migrations(&mut conn).unwrap();

        let job_id = create_job(&conn, "embedding", "生成页面向量索引", 100).unwrap();

        let jobs = list_jobs(&conn, 10).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].status, "running");
        assert_eq!(jobs[0].progress_total, 100);

        update_job(&conn, &job_id, 45, Some("running"), Some("已处理 45%")).unwrap();
        let jobs2 = list_jobs(&conn, 10).unwrap();
        assert_eq!(jobs2[0].progress_current, 45);
        assert_eq!(jobs2[0].message.as_deref(), Some("已处理 45%"));

        cancel_job(&conn, &job_id).unwrap();
        let jobs3 = list_jobs(&conn, 10).unwrap();
        assert_eq!(jobs3[0].status, "cancelled");
    }
}

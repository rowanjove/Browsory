use std::path::Path;
use std::time::{Duration, SystemTime};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};

pub const MAX_LOG_RETENTION_DAYS: u64 = 7;
pub const MAX_LOG_FILES: usize = 14;
pub const MAX_TOTAL_LOG_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LogPruneSummary {
    pub removed_files: usize,
    pub removed_bytes: u64,
    pub remaining_files: usize,
    pub remaining_bytes: u64,
}

/// Enforces retention period, file count, and total byte caps on log files in `logs_dir`.
/// Ignores symlinks and subdirectories.
pub fn prune_logs_dir(logs_dir: &Path) -> LogPruneSummary {
    prune_logs_dir_with_limits(
        logs_dir,
        Duration::from_secs(MAX_LOG_RETENTION_DAYS * 24 * 3600),
        MAX_LOG_FILES,
        MAX_TOTAL_LOG_BYTES,
    )
}

pub fn prune_logs_dir_with_limits(
    logs_dir: &Path,
    max_age: Duration,
    max_files: usize,
    max_total_bytes: u64,
) -> LogPruneSummary {
    let mut summary = LogPruneSummary::default();
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return summary;
    };
    let now = SystemTime::now();
    let mut kept: Vec<(std::path::PathBuf, SystemTime, u64)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(Some(meta)) = crate::security::fs_boundary::plain_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let size = meta.len();
        let expired = now
            .duration_since(modified)
            .map(|age| age > max_age)
            .unwrap_or(false);
        if expired {
            if std::fs::remove_file(&path).is_ok() {
                summary.removed_files += 1;
                summary.removed_bytes = summary.removed_bytes.saturating_add(size);
            }
            continue;
        }
        kept.push((path, modified, size));
    }

    // Keep newest files first; remove oldest files once count or byte caps are exceeded.
    kept.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let mut running_files = 0usize;
    let mut running_bytes = 0u64;
    for (path, _, size) in kept {
        let exceeds_count = running_files >= max_files;
        let exceeds_bytes = running_bytes.saturating_add(size) > max_total_bytes;
        if exceeds_count || exceeds_bytes {
            if std::fs::remove_file(&path).is_ok() {
                summary.removed_files += 1;
                summary.removed_bytes = summary.removed_bytes.saturating_add(size);
            }
            continue;
        }
        running_files += 1;
        running_bytes = running_bytes.saturating_add(size);
    }

    summary.remaining_files = running_files;
    summary.remaining_bytes = running_bytes;
    summary
}

/// Sets up both console and rolling file logging.
/// Returns WorkerGuard that must be held alive for the lifetime of the application.
pub fn setup_logging(logs_dir: &Path) -> Option<WorkerGuard> {
    setup_logging_with_prefix(logs_dir, "browsory.log")
}

/// Sets up separate rolling file logging for headless auto-sync runs to avoid
/// log handle contention with the main GUI process.
pub fn setup_headless_logging(logs_dir: &Path) -> Option<WorkerGuard> {
    setup_logging_with_prefix(logs_dir, "browsory-autosync.log")
}

fn setup_logging_with_prefix(logs_dir: &Path, file_prefix: &str) -> Option<WorkerGuard> {
    let _ = std::fs::create_dir_all(logs_dir);
    let _ = prune_logs_dir(logs_dir);

    // 1. Rolling file appender: daily rotation in logs_dir
    let file_appender = tracing_appender::rolling::daily(logs_dir, file_prefix);
    let (non_blocking_file, guard) = tracing_appender::non_blocking(file_appender);

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    // Console layer
    let console_layer = tracing_subscriber::fmt::layer()
        .with_target(false)
        .with_filter(EnvFilter::new("info"));

    // File layer
    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(non_blocking_file)
        .with_filter(env_filter);

    let subscriber = tracing_subscriber::registry()
        .with(console_layer)
        .with(file_layer);

    if subscriber.try_init().is_ok() {
        Some(guard)
    } else {
        None
    }
}

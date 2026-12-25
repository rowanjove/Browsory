use sha2::{Digest, Sha256};

pub fn calculate_event_hash(
    source_id: i64,
    source_visit_id: i64,
    visit_time: i64,
    url: &str,
) -> String {
    let mut hasher = Sha256::new();
    let payload = format!(
        "{}:{}:{}:{}",
        source_id,
        source_visit_id,
        visit_time,
        url.trim()
    );
    hasher.update(payload.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Stable versioned event key independent of local integer `source_id` (T21).
pub fn calculate_identity_event_key(
    source_uuid: &str,
    epoch: i64,
    native_id: i64,
    visit_time: i64,
    normalized_url: &str,
) -> String {
    let mut hasher = Sha256::new();
    let payload = format!(
        "v2:{}:{}:{}:{}:{}",
        source_uuid.trim(),
        epoch,
        native_id,
        visit_time,
        normalized_url.trim()
    );
    hasher.update(payload.as_bytes());
    format!("{:x}", hasher.finalize())
}

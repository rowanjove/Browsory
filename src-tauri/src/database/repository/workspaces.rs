//! T43 Research Workspaces: collections, pinned document version citations, annotations,
//! merge/split operations, broken/missing source reference detection, and readable research bundle export.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use uuid::Uuid;

use crate::database::repository::{is_url_excluded_for_ai, is_url_hidden};
use crate::error::{AppError, AppResult};
use crate::history::health::is_non_public_url;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchWorkspace {
    pub id: i64,
    pub workspace_uuid: String,
    pub name: String,
    pub description: Option<String>,
    pub item_count: u64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceItemInput {
    pub workspace_id: i64,
    pub url_id: Option<i64>,
    pub doc_uuid: Option<String>,
    pub pinned_version_id: Option<i64>,
    pub quote_anchor: Option<String>,
    pub quote_text: Option<String>,
    pub note: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceItemDetail {
    pub id: i64,
    pub workspace_id: i64,
    pub url_id: Option<i64>,
    pub url: Option<String>,
    pub title: Option<String>,
    pub doc_uuid: Option<String>,
    pub pinned_version_id: Option<i64>,
    pub pinned_version_number: Option<i64>,
    pub pinned_version_sha256: Option<String>,
    pub quote_anchor: Option<String>,
    pub quote_text: Option<String>,
    pub note: Option<String>,
    pub tags: Vec<String>,
    /// "valid" | "url_deleted_version_pinned" | "reference_missing"
    pub reference_status: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceBundleReport {
    pub workspace_name: String,
    pub exported_items: usize,
    pub broken_references: usize,
    #[serde(default)]
    pub excluded_private_count: usize,
    pub output_path: String,
}

pub fn create_workspace(
    conn: &Connection,
    name: &str,
    description: Option<&str>,
) -> AppResult<ResearchWorkspace> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AppError::Parse("研究工作区名称不能为空".into()));
    }
    let uuid = Uuid::new_v4().to_string();
    let now = jiff::Timestamp::now().as_millisecond();
    conn.execute(
        "INSERT INTO workspaces(workspace_uuid, name, description, created_at, updated_at)
         VALUES(?1, ?2, ?3, ?4, ?4)",
        params![&uuid, trimmed, description, now],
    )?;
    let id = conn.last_insert_rowid();
    Ok(ResearchWorkspace {
        id,
        workspace_uuid: uuid,
        name: trimmed.to_string(),
        description: description.map(str::to_string),
        item_count: 0,
        created_at: now,
        updated_at: now,
    })
}

pub fn list_workspaces(conn: &Connection) -> AppResult<Vec<ResearchWorkspace>> {
    let mut stmt = conn.prepare(
        "SELECT w.id, w.workspace_uuid, w.name, w.description, w.created_at, w.updated_at
         FROM workspaces w
         ORDER BY w.updated_at DESC, w.id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, workspace_uuid, name, description, created_at, updated_at) = row?;
        // Use the exact same visibility/ownership filter as `list_workspace_items` so counts never leak hidden items.
        let item_count = list_workspace_items(conn, id)?.len() as u64;
        out.push(ResearchWorkspace {
            id,
            workspace_uuid,
            name,
            description,
            item_count,
            created_at,
            updated_at,
        });
    }
    Ok(out)
}

pub fn delete_workspace(conn: &Connection, workspace_id: i64) -> AppResult<bool> {
    let now = jiff::Timestamp::now().as_millisecond();
    // Atomically revoke all MCP grants scoped to this workspace before deleting it (ADR 15, Item 04).
    conn.execute_batch("SAVEPOINT sp_delete_workspace")?;
    let res = (|| -> AppResult<bool> {
        conn.execute(
            "UPDATE mcp_grants SET revoked_at = COALESCE(revoked_at, ?1) WHERE workspace_id = ?2",
            params![now, workspace_id],
        )?;
        let changed = conn.execute(
            "DELETE FROM workspaces WHERE id = ?1",
            params![workspace_id],
        )?;
        Ok(changed > 0)
    })();
    match res {
        Ok(v) => {
            conn.execute_batch("RELEASE SAVEPOINT sp_delete_workspace")?;
            Ok(v)
        }
        Err(e) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT sp_delete_workspace; RELEASE SAVEPOINT sp_delete_workspace",
            );
            Err(e)
        }
    }
}

pub fn add_workspace_item(
    conn: &Connection,
    input: WorkspaceItemInput,
) -> AppResult<WorkspaceItemDetail> {
    let mut resolved_url_meta: Option<(String, String)> = None;
    if let Some(uid) = input.url_id {
        let Some((url, domain)) = conn
            .query_row(
                "SELECT url, COALESCE(domain, '') FROM urls WHERE id = ?1",
                params![uid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Err(AppError::Other("指定的网址记录不存在".into()));
        };
        if is_url_hidden(conn, &domain, &url)? {
            return Err(AppError::Security(
                "该网址命中隐藏规则，拒绝加入研究工作区".into(),
            ));
        }
        resolved_url_meta = Some((url, domain));
    }

    let mut resolved_doc_meta: Option<(Option<i64>, String, String)> = None;
    if let Some(ref doc_uuid) = input.doc_uuid {
        let Some((doc_url_id, canonical_url, doc_domain)) = conn
            .query_row(
                "SELECT url_id, canonical_url, COALESCE(domain, '') FROM documents WHERE doc_uuid = ?1",
                params![doc_uuid],
                |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        else {
            return Err(AppError::Other("指定的归档文档不存在".into()));
        };
        if is_url_hidden(conn, &doc_domain, &canonical_url)? {
            return Err(AppError::Security(
                "关联归档文档命中隐藏规则，拒绝加入研究工作区".into(),
            ));
        }
        if let Some(duid) = doc_url_id {
            if let Some((du, dd)) = conn
                .query_row(
                    "SELECT url, COALESCE(domain, '') FROM urls WHERE id = ?1",
                    params![duid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                if is_url_hidden(conn, &dd, &du)? {
                    return Err(AppError::Security(
                        "归档文档所属网址命中隐藏规则，拒绝加入研究工作区".into(),
                    ));
                }
            }
        }
        // Ownership check: if both url_id and doc_uuid are provided, they MUST belong to the same URL.
        if let Some(uid) = input.url_id {
            let same_url_id = doc_url_id == Some(uid);
            let same_canonical = resolved_url_meta
                .as_ref()
                .is_some_and(|(u, _)| u == &canonical_url);
            if !same_url_id && !same_canonical {
                return Err(AppError::Security(
                    "网址与归档文档归属不一致，拒绝混合引用".into(),
                ));
            }
        }
        resolved_doc_meta = Some((doc_url_id, canonical_url, doc_domain));
    }

    if let Some(ver_id) = input.pinned_version_id {
        let Some((ver_doc_uuid, ver_doc_url_id, ver_canonical, ver_domain)) = conn
            .query_row(
                "SELECT dv.doc_uuid, d.url_id, d.canonical_url, COALESCE(d.domain, '')
                 FROM document_versions dv
                 JOIN documents d ON d.doc_uuid = dv.doc_uuid
                 WHERE dv.id = ?1",
                params![ver_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        else {
            return Err(AppError::Other("指定的固定文档版本不存在".into()));
        };
        if is_url_hidden(conn, &ver_domain, &ver_canonical)? {
            return Err(AppError::Security(
                "固定版本所属文档命中隐藏规则，拒绝加入研究工作区".into(),
            ));
        }
        if let Some(vduid) = ver_doc_url_id {
            if let Some((vu, vd)) = conn
                .query_row(
                    "SELECT url, COALESCE(domain, '') FROM urls WHERE id = ?1",
                    params![vduid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                if is_url_hidden(conn, &vd, &vu)? {
                    return Err(AppError::Security(
                        "固定版本关联网址命中隐藏规则，拒绝加入研究工作区".into(),
                    ));
                }
            }
        }
        if let Some(ref doc_uuid) = input.doc_uuid {
            if &ver_doc_uuid != doc_uuid {
                return Err(AppError::Security(
                    "固定文档版本不属于指定归档文档，拒绝混合引用".into(),
                ));
            }
        }
        if let Some(uid) = input.url_id {
            let same_url_id = ver_doc_url_id == Some(uid);
            let same_canonical = resolved_url_meta
                .as_ref()
                .is_some_and(|(u, _)| u == &ver_canonical);
            if !same_url_id && !same_canonical {
                return Err(AppError::Security(
                    "固定文档版本与指定网址归属不一致，拒绝混合引用".into(),
                ));
            }
        }
        let _ = &resolved_doc_meta;
    }

    let now = jiff::Timestamp::now().as_millisecond();
    let tags_json = serde_json::to_string(&input.tags)?;
    conn.execute(
        "INSERT INTO workspace_items(
            workspace_id, url_id, doc_uuid, pinned_version_id,
            quote_anchor, quote_text, note, tags_json, created_at, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            input.workspace_id,
            input.url_id,
            input.doc_uuid.as_deref(),
            input.pinned_version_id,
            input.quote_anchor.as_deref(),
            input.quote_text.as_deref(),
            input.note.as_deref(),
            &tags_json,
            now
        ],
    )?;
    let id = conn.last_insert_rowid();
    let _ = conn.execute(
        "UPDATE workspaces SET updated_at = ?1 WHERE id = ?2",
        params![now, input.workspace_id],
    );
    let items = list_workspace_items(conn, input.workspace_id)?;
    items
        .into_iter()
        .find(|it| it.id == id)
        .ok_or_else(|| AppError::System("无法读取新创建的工作区条目".into()))
}

pub fn list_workspace_items(
    conn: &Connection,
    workspace_id: i64,
) -> AppResult<Vec<WorkspaceItemDetail>> {
    let mut stmt = conn.prepare(
        "SELECT wi.id, wi.workspace_id, wi.url_id,
                u.url, u.title, COALESCE(u.domain, ''),
                wi.doc_uuid, d.url_id, d.canonical_url, d.title, COALESCE(d.domain, ''),
                du.url, COALESCE(du.domain, ''),
                wi.pinned_version_id, dv.version_number, dv.content_sha256,
                dv.doc_uuid, vd.url_id, vd.canonical_url, COALESCE(vd.domain, ''),
                vdu.url, COALESCE(vdu.domain, ''),
                wi.quote_anchor, wi.quote_text, wi.note, wi.tags_json,
                wi.created_at, wi.updated_at
         FROM workspace_items wi
         LEFT JOIN urls u ON u.id = wi.url_id
         LEFT JOIN documents d ON d.doc_uuid = wi.doc_uuid
         LEFT JOIN urls du ON du.id = d.url_id
         LEFT JOIN document_versions dv ON dv.id = wi.pinned_version_id
         LEFT JOIN documents vd ON vd.doc_uuid = dv.doc_uuid
         LEFT JOIN urls vdu ON vdu.id = vd.url_id
         WHERE wi.workspace_id = ?1
         ORDER BY wi.sort_order ASC, wi.created_at DESC",
    )?;
    struct RawItemRow {
        id: i64,
        ws_id: i64,
        url_id: Option<i64>,
        live_url: Option<String>,
        live_title: Option<String>,
        live_domain: String,
        doc_uuid: Option<String>,
        doc_url_id: Option<i64>,
        doc_url: Option<String>,
        doc_title: Option<String>,
        doc_domain: String,
        doc_linked_url: Option<String>,
        doc_linked_domain: String,
        pinned_version_id: Option<i64>,
        pinned_version_number: Option<i64>,
        pinned_version_sha256: Option<String>,
        ver_doc_uuid: Option<String>,
        ver_doc_url_id: Option<i64>,
        ver_doc_url: Option<String>,
        ver_doc_domain: String,
        ver_linked_url: Option<String>,
        ver_linked_domain: String,
        quote_anchor: Option<String>,
        quote_text: Option<String>,
        note: Option<String>,
        tags_json: Option<String>,
        created_at: i64,
        updated_at: i64,
    }
    let rows = stmt.query_map(params![workspace_id], |r| {
        Ok(RawItemRow {
            id: r.get(0)?,
            ws_id: r.get(1)?,
            url_id: r.get(2)?,
            live_url: r.get(3)?,
            live_title: r.get(4)?,
            live_domain: r.get(5)?,
            doc_uuid: r.get(6)?,
            doc_url_id: r.get(7)?,
            doc_url: r.get(8)?,
            doc_title: r.get(9)?,
            doc_domain: r.get(10)?,
            doc_linked_url: r.get(11)?,
            doc_linked_domain: r.get(12)?,
            pinned_version_id: r.get(13)?,
            pinned_version_number: r.get(14)?,
            pinned_version_sha256: r.get(15)?,
            ver_doc_uuid: r.get(16)?,
            ver_doc_url_id: r.get(17)?,
            ver_doc_url: r.get(18)?,
            ver_doc_domain: r.get(19)?,
            ver_linked_url: r.get(20)?,
            ver_linked_domain: r.get(21)?,
            quote_anchor: r.get(22)?,
            quote_text: r.get(23)?,
            note: r.get(24)?,
            tags_json: r.get(25)?,
            created_at: r.get(26)?,
            updated_at: r.get(27)?,
        })
    })?;

    let mut out = Vec::new();
    for row in rows {
        let r = row?;

        // Check EVERY referenced object individually against hidden rules (ADR 15, Item 06).
        if let Some(ref u) = r.live_url {
            if is_url_hidden(conn, &r.live_domain, u)? {
                continue;
            }
        }
        if let Some(ref du) = r.doc_url {
            if is_url_hidden(conn, &r.doc_domain, du)? {
                continue;
            }
        }
        if let Some(ref dlu) = r.doc_linked_url {
            if is_url_hidden(conn, &r.doc_linked_domain, dlu)? {
                continue;
            }
        }
        if let Some(ref vu) = r.ver_doc_url {
            if is_url_hidden(conn, &r.ver_doc_domain, vu)? {
                continue;
            }
        }
        if let Some(ref vlu) = r.ver_linked_url {
            if is_url_hidden(conn, &r.ver_linked_domain, vlu)? {
                continue;
            }
        }

        // Defense-in-depth against mixed-ownership rows in pre-v24 databases:
        // if url_id and doc_uuid/pinned_version_id refer to different URLs, refuse to expose mixed row.
        if let (Some(uid), Some(ref du)) = (r.url_id, &r.doc_url) {
            let same_id = r.doc_url_id == Some(uid);
            let same_url = r.live_url.as_deref() == Some(du.as_str());
            if !same_id && !same_url {
                continue;
            }
        }
        if let (Some(ref d_uuid), Some(ref vd_uuid)) = (&r.doc_uuid, &r.ver_doc_uuid) {
            if d_uuid != vd_uuid {
                continue;
            }
        }
        if let (Some(uid), Some(ref vu)) = (r.url_id, &r.ver_doc_url) {
            let same_id = r.ver_doc_url_id == Some(uid);
            let same_url = r.live_url.as_deref() == Some(vu.as_str());
            if !same_id && !same_url {
                continue;
            }
        }

        let effective_url = r
            .live_url
            .clone()
            .or_else(|| r.doc_url.clone())
            .or_else(|| r.ver_doc_url.clone());
        let title = r.live_title.clone().or(r.doc_title);

        let reference_status = if r.live_url.is_some()
            && (r.pinned_version_id.is_none() || r.pinned_version_number.is_some())
        {
            "valid".to_string()
        } else if r.live_url.is_none() && r.pinned_version_number.is_some() {
            "url_deleted_version_pinned".to_string()
        } else {
            "reference_missing".to_string()
        };

        let tags: Vec<String> = r
            .tags_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default();

        out.push(WorkspaceItemDetail {
            id: r.id,
            workspace_id: r.ws_id,
            url_id: r.url_id,
            url: effective_url,
            title,
            doc_uuid: r.doc_uuid,
            pinned_version_id: r.pinned_version_id,
            pinned_version_number: r.pinned_version_number,
            pinned_version_sha256: r.pinned_version_sha256,
            quote_anchor: r.quote_anchor,
            quote_text: r.quote_text,
            note: r.note,
            tags,
            reference_status,
            created_at: r.created_at,
            updated_at: r.updated_at,
        });
    }
    Ok(out)
}

/// Merges all items from `source_workspace_id` into `target_workspace_id` and removes the source workspace.
/// Transactionally revokes any MCP grants scoped to `source_workspace_id` so deleting the source
/// workspace can NEVER widen their permissions (ADR 15, Item 04).
pub fn merge_workspaces(
    conn: &mut Connection,
    source_workspace_id: i64,
    target_workspace_id: i64,
) -> AppResult<usize> {
    if source_workspace_id == target_workspace_id {
        return Err(AppError::Parse("不能将研究工作区合并到自身".into()));
    }
    let tx = conn.transaction()?;
    // An empty source has no item FK to catch a destination removed after confirmation.
    let existing: i64 = tx.query_row(
        "SELECT COUNT(*) FROM workspaces WHERE id IN (?1, ?2)",
        params![source_workspace_id, target_workspace_id],
        |row| row.get(0),
    )?;
    if existing != 2 {
        return Err(AppError::Parse(
            "源或目标工作区已不存在，请刷新后重试".into(),
        ));
    }
    let now = jiff::Timestamp::now().as_millisecond();
    tx.execute(
        "UPDATE mcp_grants SET revoked_at = COALESCE(revoked_at, ?1) WHERE workspace_id = ?2",
        params![now, source_workspace_id],
    )?;
    let moved = tx.execute(
        "UPDATE workspace_items SET workspace_id = ?1, updated_at = ?2 WHERE workspace_id = ?3",
        params![target_workspace_id, now, source_workspace_id],
    )?;
    let updated = tx.execute(
        "UPDATE workspaces SET updated_at = ?1 WHERE id = ?2",
        params![now, target_workspace_id],
    )?;
    let deleted = tx.execute(
        "DELETE FROM workspaces WHERE id = ?1",
        params![source_workspace_id],
    )?;
    if updated != 1 || deleted != 1 {
        return Err(AppError::Parse("工作区合并未完成，已回滚".into()));
    }
    tx.commit()?;
    Ok(moved)
}

/// Splits selected `item_ids` out of an existing workspace into a newly created workspace.
pub fn split_workspace(
    conn: &mut Connection,
    new_name: &str,
    item_ids: &[i64],
) -> AppResult<ResearchWorkspace> {
    let mut unique_ids = Vec::with_capacity(item_ids.len());
    let mut seen = std::collections::HashSet::with_capacity(item_ids.len());
    for &id in item_ids {
        if seen.insert(id) {
            unique_ids.push(id);
        }
    }
    if unique_ids.is_empty() {
        return Err(AppError::Parse("请选择至少一条资料以拆分研究工作区".into()));
    }

    let tx = conn.transaction()?;
    let mut source_workspace_ids = std::collections::HashSet::new();
    for &id in &unique_ids {
        type SplitCheckRow = (
            i64,
            Option<String>,
            String,
            Option<String>,
            String,
            Option<String>,
            String,
            Option<String>,
            String,
            Option<String>,
            String,
        );
        let row: Option<SplitCheckRow> = tx
            .query_row(
                "SELECT wi.workspace_id,
                        u.url, COALESCE(u.domain, ''),
                        d.canonical_url, COALESCE(d.domain, ''),
                        du.url, COALESCE(du.domain, ''),
                        vd.canonical_url, COALESCE(vd.domain, ''),
                        vdu.url, COALESCE(vdu.domain, '')
                 FROM workspace_items wi
                 LEFT JOIN urls u ON u.id = wi.url_id
                 LEFT JOIN documents d ON d.doc_uuid = wi.doc_uuid
                 LEFT JOIN urls du ON du.id = d.url_id
                 LEFT JOIN document_versions dv ON dv.id = wi.pinned_version_id
                 LEFT JOIN documents vd ON vd.doc_uuid = dv.doc_uuid
                 LEFT JOIN urls vdu ON vdu.id = vd.url_id
                 WHERE wi.id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                    ))
                },
            )
            .optional()?;
        let Some((ws_id, u, ud, dc, dd, du, dud, vdc, vdd, vdu, vdud)) = row else {
            return Err(AppError::Parse(
                "部分待拆分的工作区条目不存在，已取消拆分".into(),
            ));
        };
        for (url_opt, dom) in [
            (u.as_deref(), ud.as_str()),
            (dc.as_deref(), dd.as_str()),
            (du.as_deref(), dud.as_str()),
            (vdc.as_deref(), vdd.as_str()),
            (vdu.as_deref(), vdud.as_str()),
        ] {
            if let Some(url_str) = url_opt {
                if is_url_hidden(&tx, dom, url_str)? {
                    return Err(AppError::Security(
                        "待拆分条目命中隐藏隐私规则，拒绝拆分".into(),
                    ));
                }
            }
        }
        source_workspace_ids.insert(ws_id);
    }

    let ws = create_workspace(&tx, new_name, Some("从已有研究工作区拆分"))?;
    let now = jiff::Timestamp::now().as_millisecond();
    let mut moved = 0usize;
    for &id in &unique_ids {
        moved += tx.execute(
            "UPDATE workspace_items SET workspace_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![ws.id, now, id],
        )?;
    }
    if moved != unique_ids.len() {
        return Err(AppError::Parse("工作区条目拆分未完成，已回滚".into()));
    }
    for src_ws_id in source_workspace_ids {
        tx.execute(
            "UPDATE workspaces SET updated_at = ?1 WHERE id = ?2",
            params![now, src_ws_id],
        )?;
    }
    tx.commit()?;
    Ok(ResearchWorkspace {
        item_count: moved as u64,
        ..ws
    })
}

/// Exports a self-contained readable JSON research bundle.
/// By default (`include_private = false`), excludes both hidden AND private items (ADR 15, Item 06).
pub fn export_workspace_bundle(
    conn: &Connection,
    workspace_id: i64,
    output_path: &Path,
) -> AppResult<WorkspaceBundleReport> {
    export_workspace_bundle_with_options(conn, workspace_id, output_path, false)
}

pub fn export_workspace_bundle_with_options(
    conn: &Connection,
    workspace_id: i64,
    output_path: &Path,
    include_private: bool,
) -> AppResult<WorkspaceBundleReport> {
    let ws: (String, Option<String>) = conn
        .query_row(
            "SELECT name, description FROM workspaces WHERE id = ?1",
            params![workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::Other("未找到指定研究工作区".into()))?;

    let all_visible = list_workspace_items(conn, workspace_id)?;
    let mut items = Vec::with_capacity(all_visible.len());
    let mut excluded_private_count = 0usize;

    for item in all_visible {
        if !include_private {
            if let Some(ref u) = item.url {
                let host = url::Url::parse(u)
                    .ok()
                    .and_then(|p| p.host_str().map(str::to_lowercase))
                    .unwrap_or_default();
                if is_url_excluded_for_ai(conn, &host, u)? || is_non_public_url(u) {
                    excluded_private_count += 1;
                    continue;
                }
            }
        }
        items.push(item);
    }

    let broken_references = items
        .iter()
        .filter(|i| i.reference_status != "valid")
        .count();

    let payload = serde_json::json!({
        "format": "browsory-research-bundle-v1",
        "exported_at": jiff::Timestamp::now().as_millisecond(),
        "workspace_name": ws.0,
        "description": ws.1,
        "include_private": include_private,
        "excluded_private_count": excluded_private_count,
        "item_count": items.len(),
        "broken_references": broken_references,
        "items": items,
    });
    if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = parent.join(format!(
        ".browsory-workspace-bundle-{}.tmp",
        uuid::Uuid::new_v4()
    ));
    let bytes = serde_json::to_vec_pretty(&payload)?;
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&stage, output_path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&stage);
    }
    write_res?;

    Ok(WorkspaceBundleReport {
        workspace_name: ws.0,
        exported_items: items.len(),
        broken_references,
        excluded_private_count,
        output_path: output_path.to_string_lossy().to_string(),
    })
}

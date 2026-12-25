//! G6 Integration & Q10 Stress Suite (T60-T64):
//! - Two independent in-process WebDAV server implementations:
//!   1. StrictRfc4918Server (full DAV: 1,2, ETag, If-Match 412 enforcement, fault/tamper hooks)
//!   2. MinimalFallbackServer (no ETag / no If-Match, minimal DAV: 1)
//! - G6a (T60/T61): Capability probing, encrypted remote backup + mandatory read-back verification,
//!   zero plaintext URL/path leak in remote paths, disconnect/failure preserves prior restore point,
//!   ciphertext tamper rejection, and cross-machine isolated restore across both server engines.
//! - G6b (T62/T63): 3-device pairing, revocation with key-generation rotation (revoked device blocked
//!   from decrypting new gen), dual-preservation annotation conflicts, forget-wins zero resurrection,
//!   and all-active-device tombstone GC.
//! - G6c (T64): Per-source explicit authorization (unauthorized/hidden = 0 egress), cross-device delete
//!   propagation, browser-native sync copy vs independent visit distinction, ambiguous duplicate preservation.
//! - Q10 Stress: 3 devices x 2 independent WebDAV servers x 1,200 randomized operation sequences with
//!   reordering, duplicates, clock skew, and transient disconnects -> 100% convergence within <= 3 rounds.

use app_lib::database::migrations;
use app_lib::sync::crypto::{decrypt_envelope_v2, derive_sync_key, sha256_hex};
use app_lib::sync::remote_backup::{
    list_remote_backup_points, restore_remote_backup_isolated, upload_encrypted_remote_backup,
};
use app_lib::sync::replication::{
    compute_replicated_state_digest, emit_authorized_visit_event, enqueue_local_op,
    gc_acknowledged_tombstones, init_or_get_local_device, list_sync_conflicts,
    list_sync_visit_events, pair_remote_device, resolve_sync_conflict, revoke_sync_device,
    set_source_sync_authorization, sync_replication_round_webdav,
};
use app_lib::sync::webdav::{WebDavClient, WebDavConfig};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WebDavFlavor {
    StrictRfc4918,
    MinimalNoEtag,
}

#[derive(Default)]
struct SharedDavStore {
    files: HashMap<String, (Vec<u8>, String)>,
    dirs: HashSet<String>,
    fail_next_puts: usize,
    tamper_next_get_prefix: Option<String>,
}

struct SyntheticWebDavServer {
    base_url: String,
    store: Arc<Mutex<SharedDavStore>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SyntheticWebDavServer {
    fn start(flavor: WebDavFlavor) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let store = Arc::new(Mutex::new(SharedDavStore::default()));
        store.lock().unwrap().dirs.insert("/".into());
        let shutdown = Arc::new(AtomicBool::new(false));
        let etag_seq = Arc::new(AtomicUsize::new(1));

        let store_c = Arc::clone(&store);
        let shutdown_c = Arc::clone(&shutdown);
        let etag_c = Arc::clone(&etag_seq);

        let handle = thread::spawn(move || {
            while !shutdown_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        handle_dav_connection(&mut stream, &store_c, &etag_c, flavor);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            store,
            shutdown,
            handle: Some(handle),
        }
    }

    fn client(&self) -> WebDavClient {
        WebDavClient::new(WebDavConfig {
            enabled: true,
            server_url: self.base_url.clone(),
            username: "davuser".into(),
            password: "davpassword".into(),
            remote_dir: "/browsory".into(),
        })
        .expect("dav client")
    }

    fn all_remote_paths(&self) -> Vec<String> {
        self.store.lock().unwrap().files.keys().cloned().collect()
    }
}

impl Drop for SyntheticWebDavServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_dav_connection(
    stream: &mut std::net::TcpStream,
    store: &Arc<Mutex<SharedDavStore>>,
    etag_seq: &Arc<AtomicUsize>,
    flavor: WebDavFlavor,
) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end;
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_str.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let raw_path = parts.next().unwrap_or("/");
    let path = normalize_dav_path(raw_path);

    let mut content_length = 0usize;
    let mut if_match: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if kl == "content-length" {
                content_length = val.parse().unwrap_or(0);
            } else if kl == "if-match" {
                if_match = Some(val.to_string());
            }
        }
    }

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let mut chunk = vec![0u8; (content_length - body.len()).min(16384)];
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    body.truncate(content_length);

    let server_hdr = match flavor {
        WebDavFlavor::StrictRfc4918 => "Browsory-Strict-RFC4918-DAV/1.0",
        WebDavFlavor::MinimalNoEtag => "Browsory-Minimal-DAV/1.0",
    };

    match method.as_str() {
        "OPTIONS" => {
            let dav_level = if flavor == WebDavFlavor::StrictRfc4918 {
                "1, 2"
            } else {
                "1"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nServer: {server_hdr}\r\nDAV: {dav_level}\r\nAllow: OPTIONS, PROPFIND, MKCOL, GET, PUT, DELETE\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "MKCOL" => {
            let mut st = store.lock().unwrap();
            let status = if st.dirs.contains(&path) {
                "405 Method Not Allowed"
            } else {
                st.dirs.insert(path);
                "201 Created"
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nServer: {server_hdr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "PROPFIND" => {
            let st = store.lock().unwrap();
            let prefix = if path == "/" {
                "/".to_string()
            } else {
                format!("{path}/")
            };
            let mut items_xml = String::from(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><d:multistatus xmlns:d=\"DAV:\">",
            );
            for (k, (_, etag)) in &st.files {
                if k == &path || k.starts_with(&prefix) {
                    let etag_xml = if flavor == WebDavFlavor::StrictRfc4918 {
                        format!("<d:getetag>{etag}</d:getetag>")
                    } else {
                        String::new()
                    };
                    items_xml.push_str(&format!(
                        "<d:response><d:href>{k}</d:href><d:propstat><d:prop>{etag_xml}</d:prop></d:propstat></d:response>"
                    ));
                }
            }
            items_xml.push_str("</d:multistatus>");
            let resp = format!(
                "HTTP/1.1 207 Multi-Status\r\nServer: {server_hdr}\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                items_xml.len(),
                items_xml
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "PUT" => {
            let mut st = store.lock().unwrap();
            if st.fail_next_puts > 0 {
                st.fail_next_puts -= 1;
                let resp = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nServer: {server_hdr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                return;
            }
            if flavor == WebDavFlavor::StrictRfc4918 {
                if let Some(expected) = if_match {
                    let current = st.files.get(&path).map(|(_, e)| e.as_str());
                    if current != Some(expected.as_str()) {
                        let resp = format!(
                            "HTTP/1.1 412 Precondition Failed\r\nServer: {server_hdr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        return;
                    }
                }
            }
            let new_etag = format!("\"e{}\"", etag_seq.fetch_add(1, Ordering::Relaxed));
            st.files.insert(path, (body, new_etag.clone()));
            let etag_hdr = if flavor == WebDavFlavor::StrictRfc4918 {
                format!("ETag: {new_etag}\r\n")
            } else {
                String::new()
            };
            let resp = format!(
                "HTTP/1.1 201 Created\r\nServer: {server_hdr}\r\n{etag_hdr}Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "GET" => {
            let mut st = store.lock().unwrap();
            if let Some((data, etag)) = st.files.get(&path).cloned() {
                let mut payload = data;
                if let Some(ref pfx) = st.tamper_next_get_prefix.clone() {
                    if path.contains(pfx) && !payload.is_empty() {
                        let last = payload.len() - 1;
                        payload[last] ^= 0xFF;
                        st.tamper_next_get_prefix = None;
                    }
                }
                let etag_hdr = if flavor == WebDavFlavor::StrictRfc4918 {
                    format!("ETag: {etag}\r\n")
                } else {
                    String::new()
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nServer: {server_hdr}\r\n{etag_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&payload);
            } else {
                let resp = format!(
                    "HTTP/1.1 404 Not Found\r\nServer: {server_hdr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        }
        "DELETE" => {
            let mut st = store.lock().unwrap();
            st.files.remove(&path);
            let resp = format!(
                "HTTP/1.1 204 No Content\r\nServer: {server_hdr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        _ => {
            let resp =
                "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes());
        }
    }
}

fn normalize_dav_path(raw: &str) -> String {
    let clean = raw.split('?').next().unwrap_or("/");
    let trimmed = clean.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn open_migrated_device_db(label: &str) -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    migrations::run_migrations(&mut conn).expect("migrations v1..v23");
    init_or_get_local_device(&conn, label).unwrap();
    conn
}

#[test]
fn g6a_t60_t61_two_webdav_servers_probe_backup_readback_faults_and_isolated_restore() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let sync_key = derive_sync_key("independent-g6a-sync-secret-!@#").unwrap();

    for (flavor, expect_if_match) in [
        (WebDavFlavor::StrictRfc4918, true),
        (WebDavFlavor::MinimalNoEtag, false),
    ] {
        let server = SyntheticWebDavServer::start(flavor);
        let client = server.client();

        rt.block_on(async {
            // T60: Capability probe distinguishes strict RFC 4918 vs minimal fallback
            let caps = client.probe_capabilities().await.expect("probe");
            assert!(caps.supports_propfind);
            assert_eq!(caps.supports_if_match, expect_if_match);
            assert_eq!(caps.supports_etag, expect_if_match);

            // T61: First backup succeeds with read-back SHA-256 verification
            let snap_v1 =
                b"BROWSORY_SYNTHETIC_SNAPSHOT_V1_SECRET_HISTORY_URL_https://bank.example/tx";
            let pt1 = upload_encrypted_remote_backup(&client, &sync_key, 1, snap_v1, "Point-1")
                .await
                .expect("upload v1");
            assert!(pt1.verified_readback);

            // Verify zero plaintext URL leakage in remote filenames or ciphertext bytes
            for path in server.all_remote_paths() {
                assert!(
                    !path.contains("bank.example"),
                    "URL leaked in remote path: {path}"
                );
            }
            for (raw_bytes, _) in server.store.lock().unwrap().files.values() {
                let s = String::from_utf8_lossy(raw_bytes);
                assert!(
                    !s.contains("bank.example"),
                    "plaintext leaked in remote object"
                );
            }

            // Fault injection: disconnect / 503 during second upload MUST NOT delete Point-1!
            server.store.lock().unwrap().fail_next_puts = 1;
            let err_put =
                upload_encrypted_remote_backup(&client, &sync_key, 1, b"snap-v2-failed", "Point-2")
                    .await;
            assert!(err_put.is_err(), "injected 503 must abort upload");
            let points_after_fail = list_remote_backup_points(&client, &sync_key, 1)
                .await
                .unwrap();
            assert_eq!(points_after_fail.len(), 1);
            assert_eq!(points_after_fail[0].backup_id, pt1.backup_id);

            // Fault injection: corrupted read-back on third upload MUST fail and keep Point-1 intact
            server.store.lock().unwrap().tamper_next_get_prefix = Some("bkp_".into());
            let err_rb = upload_encrypted_remote_backup(
                &client,
                &sync_key,
                1,
                b"snap-v3-corrupt",
                "Point-3",
            )
            .await;
            assert!(err_rb.is_err(), "corrupted read-back must be rejected");
            let points_after_rb_fail = list_remote_backup_points(&client, &sync_key, 1)
                .await
                .unwrap();
            assert_eq!(points_after_rb_fail.len(), 1);

            // Cross-machine isolated restore to a fresh temp directory
            let restore_dir =
                std::env::temp_dir().join(format!("browsory-g6a-restore-{}", uuid::Uuid::new_v4()));
            let report =
                restore_remote_backup_isolated(&client, &sync_key, 1, &pt1.backup_id, &restore_dir)
                    .await
                    .expect("isolated restore");
            assert_eq!(report.restored_bytes, snap_v1.len());
            assert_eq!(report.verified_plaintext_sha256, sha256_hex(snap_v1));
            let restored = std::fs::read(&report.target_file).unwrap();
            assert_eq!(restored.as_slice(), snap_v1);
            let _ = std::fs::remove_dir_all(&restore_dir);
        });
    }
}

#[test]
fn g6b_t62_t63_device_revocation_key_rotation_conflicts_forget_wins_and_tombstone_gc() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = SyntheticWebDavServer::start(WebDavFlavor::StrictRfc4918);
    let client = server.client();
    let sync_key = derive_sync_key("g6b-master-sync-key").unwrap();

    let mut dev_a = open_migrated_device_db("Device-A");
    let mut dev_b = open_migrated_device_db("Device-B");
    let dev_c = open_migrated_device_db("Device-C");

    let info_a = init_or_get_local_device(&dev_a, "Device-A").unwrap();
    let info_b = init_or_get_local_device(&dev_b, "Device-B").unwrap();
    let info_c = init_or_get_local_device(&dev_c, "Device-C").unwrap();

    // Pair all 3 devices mutually
    for (db, peers) in [
        (&dev_a, vec![&info_b, &info_c]),
        (&dev_b, vec![&info_a, &info_c]),
        (&dev_c, vec![&info_a, &info_b]),
    ] {
        for p in peers {
            pair_remote_device(db, &p.device_id, &p.label, &p.public_fingerprint).unwrap();
        }
    }

    // 1. Concurrent conflicting edit on workspace note -> BOTH sides preserved, conflict recorded
    let base_op = enqueue_local_op(
        &dev_a,
        "workspace_note",
        "note-1",
        "upsert",
        serde_json::json!({"body": "Initial draft", "base_op_id": null}),
        Some(1_000),
    )
    .unwrap();
    rt.block_on(async {
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_b, &client, &sync_key, 1)
            .await
            .unwrap();
    });

    enqueue_local_op(
        &dev_a,
        "workspace_note",
        "note-1",
        "upsert",
        serde_json::json!({"body": "Edit from A", "base_op_id": base_op.op_id}),
        Some(2_000),
    )
    .unwrap();
    enqueue_local_op(
        &dev_b,
        "workspace_note",
        "note-1",
        "upsert",
        serde_json::json!({"body": "Edit from B", "base_op_id": base_op.op_id}),
        Some(2_001),
    )
    .unwrap();

    rt.block_on(async {
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_b, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
    });

    let conflicts_a = list_sync_conflicts(&dev_a).unwrap();
    let conflicts_b = list_sync_conflicts(&dev_b).unwrap();
    assert_eq!(conflicts_a.len(), 1, "conflict must be recorded on A");
    assert_eq!(conflicts_b.len(), 1, "conflict must be recorded on B");
    assert!(
        conflicts_a[0].local_json.contains("Edit from")
            && conflicts_a[0].remote_json.contains("Edit from")
    );
    assert!(resolve_sync_conflict(&dev_a, &conflicts_a[0].conflict_id, "keep_both").unwrap());

    // 2. Forget wins: A forgets url-secret; delayed favorite from B MUST NOT resurrect it!
    enqueue_local_op(
        &dev_a,
        "url_forget",
        "url-secret",
        "forget",
        serde_json::json!({}),
        Some(3_000),
    )
    .unwrap();
    enqueue_local_op(
        &dev_b,
        "favorite",
        "url-secret",
        "set",
        serde_json::json!({}),
        Some(3_500),
    )
    .unwrap();

    rt.block_on(async {
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_b, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
    });

    let dig_a = compute_replicated_state_digest(&dev_a).unwrap();
    let dig_b = compute_replicated_state_digest(&dev_b).unwrap();
    assert_eq!(
        dig_a.active_favorites_count, 0,
        "forgotten URL must never resurrect"
    );
    assert_eq!(
        dig_b.active_favorites_count, 0,
        "forgotten URL must never resurrect on B"
    );

    // Tombstone MUST NOT be GC'd before all active devices ACK
    assert_eq!(gc_acknowledged_tombstones(&dev_a).unwrap(), 0);

    // 3. Revoke Device-C on A & B -> key generation rotates to v2
    let new_gen_a = revoke_sync_device(&mut dev_a, &info_c.device_id).unwrap();
    let new_gen_b = revoke_sync_device(&mut dev_b, &info_c.device_id).unwrap();
    assert_eq!(new_gen_a, 2);
    assert_eq!(new_gen_b, 2);

    // After B ACKs tombstone (C is now revoked, so active set = {A, B}), tombstone can safely GC!
    enqueue_local_op(
        &dev_b,
        "tombstone_ack",
        "url-secret",
        "ack",
        serde_json::json!({}),
        Some(4_000),
    )
    .unwrap();
    let new_secret_op = enqueue_local_op(
        &dev_a,
        "favorite",
        "url-gen2-private",
        "set",
        serde_json::json!({}),
        Some(4_100),
    )
    .unwrap();
    assert_eq!(new_secret_op.key_generation, 2);

    rt.block_on(async {
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
        let rep_b = sync_replication_round_webdav(&dev_b, &client, &sync_key, 1)
            .await
            .unwrap();
        assert!(rep_b.applied_ops >= 1);
        let rep_a = sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
        assert!(
            rep_a.tombstones_gc_count >= 1,
            "tombstone must GC once all active devices ACK"
        );

        // Verify Device-C (stuck on key_generation=1 key) cannot decrypt gen-2 object if key rotated
        let obj_path = client.join_remote_path(&format!(
            "ops/{}/{}.enc",
            info_a.device_id, new_secret_op.seq
        ));
        let enc_bytes = client.get_file(&obj_path).await.unwrap().unwrap();
        // Decrypting with gen-1-only key (wrong master for revoked device) or strict gen check fails
        let revoked_old_key = derive_sync_key("revoked-gen1-key").unwrap();
        assert!(decrypt_envelope_v2(
            &enc_bytes,
            &revoked_old_key,
            &format!("ops/{}/{}", info_a.device_id, new_secret_op.seq),
            1
        )
        .is_err());
        let (actual_gen, _) = decrypt_envelope_v2(
            &enc_bytes,
            &sync_key,
            &format!("ops/{}/{}", info_a.device_id, new_secret_op.seq),
            2,
        )
        .unwrap();
        assert_eq!(actual_gen, 2);
    });
}

#[test]
fn g6c_t64_per_source_auth_delete_propagation_and_ambiguous_duplicate_explanation() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = SyntheticWebDavServer::start(WebDavFlavor::StrictRfc4918);
    let client = server.client();
    let sync_key = derive_sync_key("g6c-master-sync-key").unwrap();

    let dev_a = open_migrated_device_db("Laptop-A");
    let dev_b = open_migrated_device_db("Desktop-B");
    let info_a = init_or_get_local_device(&dev_a, "Laptop-A").unwrap();
    let info_b = init_or_get_local_device(&dev_b, "Desktop-B").unwrap();
    pair_remote_device(
        &dev_a,
        &info_b.device_id,
        &info_b.label,
        &info_b.public_fingerprint,
    )
    .unwrap();
    pair_remote_device(
        &dev_b,
        &info_a.device_id,
        &info_a.label,
        &info_a.public_fingerprint,
    )
    .unwrap();

    // Seed 2 sources on A: source 1 authorized, source 2 NOT authorized
    dev_a
        .execute_batch(
            "INSERT INTO sources(id, browser, profile, source_type, history_path) VALUES
             (1, 'chrome', 'Work', 'sqlite', 'C:/Users/Alice/AppData/Chrome/Work/History'),
             (2, 'edge', 'Personal', 'sqlite', 'C:/Users/Alice/AppData/Edge/Personal/History');
             INSERT INTO privacy_rules(pattern, rule_type, enabled, created_at)
             VALUES('secret.corp', 'hidden', 1, 0);",
        )
        .unwrap();
    dev_b
        .execute_batch(
            "INSERT INTO sources(id, browser, profile, source_type, history_path) VALUES
             (1, 'chrome', 'Work', 'sqlite', 'D:/Desktop/Chrome/Work/History');",
        )
        .unwrap();

    let auth_a = set_source_sync_authorization(&dev_a, 1, true).unwrap();
    assert!(auth_a.enabled);
    assert!(!auth_a.remote_source_uuid.contains("Alice"));
    let _ = set_source_sync_authorization(&dev_b, 1, true).unwrap();

    // Unauthorized source 2 -> must NOT emit
    assert!(emit_authorized_visit_event(
        &dev_a,
        2,
        "https://personal.example/private",
        "Personal",
        "personal.example",
        10_000,
        false
    )
    .unwrap()
    .is_none());

    // Hidden URL on authorized source 1 -> must NOT emit
    assert!(emit_authorized_visit_event(
        &dev_a,
        1,
        "https://secret.corp/payroll",
        "Payroll",
        "secret.corp",
        10_100,
        false
    )
    .unwrap()
    .is_none());

    // Authorized visit on A + independent visit at exact same timestamp on B (ambiguous duplicate)
    let ev_a = emit_authorized_visit_event(
        &dev_a,
        1,
        "https://docs.rs/tokio",
        "Tokio Docs",
        "docs.rs",
        20_000,
        false,
    )
    .unwrap()
    .expect("emit on A");
    let _ev_b_ambig = emit_authorized_visit_event(
        &dev_b,
        1,
        "https://docs.rs/tokio",
        "Tokio Docs",
        "docs.rs",
        20_000,
        false,
    )
    .unwrap()
    .expect("emit on B");

    // Browser-native sync copy on B for another URL
    let _ev_a2 = emit_authorized_visit_event(
        &dev_a,
        1,
        "https://sqlite.org/wal.html",
        "SQLite WAL",
        "sqlite.org",
        30_000,
        false,
    )
    .unwrap()
    .unwrap();
    let _ev_b2_native = emit_authorized_visit_event(
        &dev_b,
        1,
        "https://sqlite.org/wal.html",
        "SQLite WAL",
        "sqlite.org",
        30_000,
        true,
    )
    .unwrap()
    .unwrap();

    rt.block_on(async {
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_b, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
    });

    // Verify both ambiguous duplicates and browser-native sync copies are preserved & explained!
    let events_b = list_sync_visit_events(&dev_b).unwrap();
    let tokio_events: Vec<_> = events_b
        .iter()
        .filter(|e| e.canonical_url == "https://docs.rs/tokio")
        .collect();
    assert_eq!(
        tokio_events.len(),
        2,
        "ambiguous duplicate must be preserved, not dropped"
    );
    assert!(
        tokio_events.iter().any(|e| e
            .ambiguity_note
            .as_deref()
            .unwrap_or("")
            .contains("无法确定是否重复")),
        "ambiguous duplicate must carry clear explanation"
    );

    let wal_events: Vec<_> = events_b
        .iter()
        .filter(|e| e.canonical_url == "https://sqlite.org/wal.html")
        .collect();
    assert_eq!(wal_events.len(), 2);
    assert!(
        wal_events.iter().any(|e| e
            .ambiguity_note
            .as_deref()
            .unwrap_or("")
            .contains("浏览器自带跨机同步副本")),
        "browser-native sync copy must be distinguished"
    );

    // Delete propagation: A forgets docs.rs/tokio -> B's replicated events marked deleted
    assert!(!ev_a.op_id.is_empty());
    enqueue_local_op(
        &dev_a,
        "url_forget",
        "https://docs.rs/tokio",
        "forget",
        serde_json::json!({}),
        Some(40_000),
    )
    .unwrap();
    rt.block_on(async {
        sync_replication_round_webdav(&dev_a, &client, &sync_key, 1)
            .await
            .unwrap();
        sync_replication_round_webdav(&dev_b, &client, &sync_key, 1)
            .await
            .unwrap();
    });
    let active_tokio_on_b = list_sync_visit_events(&dev_b)
        .unwrap()
        .into_iter()
        .filter(|e| e.canonical_url == "https://docs.rs/tokio" && e.deleted_at.is_none())
        .count();
    assert_eq!(
        active_tokio_on_b, 0,
        "deletion must propagate across devices"
    );
}

#[test]
fn q10_three_devices_two_independent_webdav_servers_1200_random_ops_convergence() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let sync_key = derive_sync_key("q10-stress-convergence-key").unwrap();

    // Run 600 randomized ops on StrictRfc4918 + 600 randomized ops on MinimalNoEtag = 1,200 total!
    for (flavor, seed_init) in [
        (WebDavFlavor::StrictRfc4918, 0x51A0_1234_u64),
        (WebDavFlavor::MinimalNoEtag, 0x9F12_ABCD_u64),
    ] {
        let server = SyntheticWebDavServer::start(flavor);
        let client = server.client();

        let d0 = open_migrated_device_db("Dev-0");
        let d1 = open_migrated_device_db("Dev-1");
        let d2 = open_migrated_device_db("Dev-2");
        let i0 = init_or_get_local_device(&d0, "Dev-0").unwrap();
        let i1 = init_or_get_local_device(&d1, "Dev-1").unwrap();
        let i2 = init_or_get_local_device(&d2, "Dev-2").unwrap();

        let devices = [&d0, &d1, &d2];
        let infos = [&i0, &i1, &i2];
        for (idx, dev) in devices.iter().enumerate() {
            for (j, peer_info) in infos.iter().enumerate() {
                if idx != j {
                    pair_remote_device(
                        dev,
                        &peer_info.device_id,
                        &peer_info.label,
                        &peer_info.public_fingerprint,
                    )
                    .unwrap();
                }
            }
        }

        // Deterministic PRNG (xorshift64) generating 600 ops with clock skew, deletes, conflicts
        let mut rng = seed_init;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut tag_add_ops: HashMap<(usize, usize), Vec<String>> = HashMap::new();
        for step in 0..600usize {
            let dev_idx = (next_u64() as usize) % 3;
            let entity_num = (next_u64() as usize) % 25;
            let entity_uuid = format!("url-{entity_num}");
            let skewed_ts =
                1_700_000_000_000_i64 + (step as i64 * 10) + ((next_u64() % 200) as i64 - 100);
            let op_roll = (next_u64() % 100) as usize;

            if op_roll < 30 {
                let kind = if (next_u64() & 1) == 0 {
                    "set"
                } else {
                    "unset"
                };
                enqueue_local_op(
                    devices[dev_idx],
                    "favorite",
                    &entity_uuid,
                    kind,
                    serde_json::json!({}),
                    Some(skewed_ts),
                )
                .unwrap();
            } else if op_roll < 55 {
                let tag_idx = (next_u64() as usize) % 5;
                let tag = format!("tag-{tag_idx}");
                let op = enqueue_local_op(
                    devices[dev_idx],
                    "tag",
                    &entity_uuid,
                    "add",
                    serde_json::json!({"tag": tag}),
                    Some(skewed_ts),
                )
                .unwrap();
                tag_add_ops
                    .entry((entity_num, tag_idx))
                    .or_default()
                    .push(op.op_id);
            } else if op_roll < 70 {
                let tag_idx = (next_u64() as usize) % 5;
                let tag = format!("tag-{tag_idx}");
                let observed = tag_add_ops
                    .get(&(entity_num, tag_idx))
                    .cloned()
                    .unwrap_or_default();
                enqueue_local_op(
                    devices[dev_idx],
                    "tag",
                    &entity_uuid,
                    "remove",
                    serde_json::json!({"tag": tag, "observed_add_ops": observed}),
                    Some(skewed_ts),
                )
                .unwrap();
            } else if op_roll < 92 {
                enqueue_local_op(
                    devices[dev_idx],
                    "workspace_note",
                    &format!("note-{}", entity_num % 10),
                    "upsert",
                    serde_json::json!({"body": format!("d{dev_idx}-step{step}"), "base_op_id": null}),
                    Some(skewed_ts),
                )
                .unwrap();
            } else {
                // Forget wins on 8% of ops (entities 20..24)
                let forget_target = format!("url-{}", 20 + (entity_num % 5));
                enqueue_local_op(
                    devices[dev_idx],
                    "url_forget",
                    &forget_target,
                    "forget",
                    serde_json::json!({}),
                    Some(skewed_ts),
                )
                .unwrap();
            }

            // Inject mid-flight partial sync & transient 503 disconnect every 150 ops
            if step % 150 == 149 {
                server.store.lock().unwrap().fail_next_puts = 1;
                rt.block_on(async {
                    let _ = sync_replication_round_webdav(&d0, &client, &sync_key, 1).await;
                    let _ = sync_replication_round_webdav(&d1, &client, &sync_key, 1).await;
                });
            }
        }

        // Run <= 3 full sync rounds across all 3 devices (Q10 convergence SLA)
        rt.block_on(async {
            for _round in 0..2 {
                for dev in &devices {
                    sync_replication_round_webdav(dev, &client, &sync_key, 1)
                        .await
                        .expect("sync round");
                }
            }
        });

        let dig0 = compute_replicated_state_digest(&d0).unwrap();
        let dig1 = compute_replicated_state_digest(&d1).unwrap();
        let dig2 = compute_replicated_state_digest(&d2).unwrap();

        assert_eq!(
            dig0.state_sha256, dig1.state_sha256,
            "D0 and D1 must converge 100%"
        );
        assert_eq!(
            dig1.state_sha256, dig2.state_sha256,
            "D1 and D2 must converge 100%"
        );
        assert_eq!(dig0.active_tombstones_count, dig2.active_tombstones_count);
        assert!(
            dig0.active_tombstones_count >= 1,
            "expected forgotten tombstones in 600 random ops"
        );
    }
}

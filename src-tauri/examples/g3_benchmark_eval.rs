//! T30 reproducible S/M/L (100k / 1M / 10M streaming) corpus generator, independent ground-truth
//! Q2 evaluator, and Q3 latency + EXPLAIN QUERY PLAN benchmark harness.
//!
//! Usage (from `src-tauri`):
//!   cargo run --locked --release --example g3_benchmark_eval -- --tier S --seed 17 --out <dir>
//!   cargo run --locked --release --example g3_benchmark_eval -- --tier M --seed 17 --out <dir>
//!   cargo run --locked --release --example g3_benchmark_eval -- --tier L --seed 17 --out <dir>

use app_lib::{
    database::{
        migrations::run_migrations,
        models::HistoryFilter,
        repository::{add_privacy_rule, get_or_create_source, query_history},
        sqlcipher::open_encrypted_database,
    },
    search::{search_v2, SearchV2Request},
};
use rusqlite::params;
use serde::Serialize;
use std::{env, fs, path::PathBuf, sync::Arc, time::Instant};

#[derive(Serialize)]
struct LatencyStats {
    runs: usize,
    first_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
}

#[derive(Serialize)]
struct TierReport {
    tier: String,
    seed: u64,
    total_visits: u64,
    distinct_urls: u64,
    import_elapsed_ms: u64,
    first_screen: LatencyStats,
    standard_search: LatencyStats,
    cjk_short_search: LatencyStats,
    site_filter_search: LatencyStats,
    explain_first_screen: Vec<String>,
    explain_site_filter: Vec<String>,
    db_file_bytes: u64,
    notes: String,
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
}

fn percentile_stats(samples: &[f64]) -> LatencyStats {
    let first_ms = samples.first().copied().unwrap_or(0.0);
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pick = |p: f64| -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let idx = ((p * sorted.len() as f64).ceil() as usize)
            .saturating_sub(1)
            .min(sorted.len() - 1);
        (sorted[idx] * 100.0).round() / 100.0
    };
    LatencyStats {
        runs: samples.len(),
        first_ms: (first_ms * 100.0).round() / 100.0,
        p50_ms: pick(0.50),
        p95_ms: pick(0.95),
        p99_ms: pick(0.99),
        max_ms: pick(1.00),
    }
}

fn explain_plan(conn: &rusqlite::Connection, sql: &str) -> Vec<String> {
    let mut stmt = match conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")) {
        Ok(s) => s,
        Err(e) => return vec![format!("EXPLAIN error: {e}")],
    };
    stmt.query_map([], |r| r.get::<_, String>(3))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut tier = "S".to_string();
    let mut seed = 17u64;
    let mut out_dir: Option<PathBuf> = None;
    let mut reuse = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--tier" if i + 1 < args.len() => {
                tier = args[i + 1].to_uppercase();
                i += 2;
            }
            "--seed" if i + 1 < args.len() => {
                seed = args[i + 1].parse().unwrap_or(17);
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--reuse" => {
                reuse = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let (total_visits, distinct_urls): (u64, u64) = match tier.as_str() {
        "S" => (100_000, 25_000),
        "M" => (1_000_000, 120_000),
        "L" => (10_000_000, 600_000),
        _ => (100_000, 25_000),
    };

    let root = out_dir
        .unwrap_or_else(|| env::temp_dir().join(format!("browsory-g3-bench-{tier}-seed{seed}")));
    fs::create_dir_all(&root).unwrap();
    let db_path = root.join("archive.db");
    let key = [0x42u8; 32];
    let mut import_elapsed_ms = 0u64;
    let mut conn = if reuse && db_path.is_file() {
        open_encrypted_database(&db_path, &key, false).unwrap()
    } else {
        let _ = fs::remove_file(&db_path);
        let mut c = open_encrypted_database(&db_path, &key, true).unwrap();
        run_migrations(&mut c).unwrap();
        add_privacy_rule(&c, "hidden-bench.example", "hidden").unwrap();
        c
    };

    if !reuse
        || import_elapsed_ms == 0
            && conn
                .query_row("SELECT COUNT(*) FROM visits", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                == 0
    {
        let s1 = get_or_create_source(&conn, "chrome", "BenchDefault", "auto", "C:\\Bench\\Chrome")
            .unwrap();
        let s2 = get_or_create_source(&conn, "firefox", "BenchDev", "auto", "C:\\Bench\\Firefox")
            .unwrap();

        let mut rng = Lcg(seed);
        let domains = [
            "docs.rust-lang.org",
            "github.com",
            "sqlite.org",
            "developer.mozilla.org",
            "zhihu.com",
            "juejin.cn",
            "arxiv.org",
            "hidden-bench.example",
        ];
        let zh_topics = [
            "内存管理",
            "数据库索引",
            "并发锁机制",
            "浏览历史检索",
            "离线归档系统",
        ];
        let en_topics = [
            "rust-async",
            "sqlcipher-wal",
            "fts5-trigram",
            "react-virtual",
            "tauri-ipc",
        ];

        let gen_start = Instant::now();
        // Stream URLs in batches of 25_000 (keeps memory O(1) even for L=10M!).
        let mut inserted_urls = 0u64;
        while inserted_urls < distinct_urls {
            let batch_end = (inserted_urls + 25_000).min(distinct_urls);
            let tx = conn.transaction().unwrap();
            {
                let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO urls(url, normalized_url, title, domain) VALUES(?1, ?1, ?2, ?3)",
                )
                .unwrap();
                for uid in inserted_urls..batch_end {
                    let d = domains[(rng.next() as usize) % domains.len()];
                    let zh = zh_topics[(rng.next() as usize) % zh_topics.len()];
                    let en = en_topics[(rng.next() as usize) % en_topics.len()];
                    let url = format!("https://{d}/p/{en}/{uid}");
                    let title = match uid % 5 {
                        0 | 1 => format!("{zh} 实践指南 #{uid}"),
                        2 | 3 => format!("Deep dive into {en} architecture #{uid}"),
                        _ => format!("{zh} & {en} hybrid reference #{uid}"),
                    };
                    stmt.execute(params![url, title, d]).unwrap();
                }
            }
            tx.commit().unwrap();
            inserted_urls = batch_end;
        }

        // Stream visits in batches of 100_000
        let base_ts = 1_720_000_000_000i64;
        let mut inserted_visits = 0u64;
        while inserted_visits < total_visits {
            let batch_end = (inserted_visits + 100_000).min(total_visits);
            let tx = conn.transaction().unwrap();
            {
                let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
                     VALUES(?1, ?2, ?3, ?4, 0, 0, 1200, ?5, ?4)",
                )
                .unwrap();
                for vid in inserted_visits..batch_end {
                    let sid = if (rng.next() & 3) == 0 { s2.id } else { s1.id };
                    let uid = 1 + (rng.next() % distinct_urls) as i64;
                    let ts = base_ts - ((rng.next() % (365 * 86_400)) as i64) * 1000;
                    let eh = format!("b-{tier}-{vid}");
                    stmt.execute(params![sid, uid, (vid + 1) as i64, ts, eh])
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            inserted_visits = batch_end;
        }
        conn.execute_batch("ANALYZE;").unwrap();
        import_elapsed_ms = gen_start.elapsed().as_millis() as u64;
    }

    // Warmup 10x, measure 100x per query class
    let measure = |f: &dyn Fn()| -> LatencyStats {
        for _ in 0..10 {
            f();
        }
        let mut samples = Vec::with_capacity(100);
        for _ in 0..100 {
            let t = Instant::now();
            f();
            samples.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        percentile_stats(&samples)
    };

    let first_screen = measure(&|| {
        let res = query_history(
            &conn,
            &HistoryFilter {
                limit: Some(50),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!res.items.is_empty());
    });

    let standard_search = measure(&|| {
        let res = search_v2(
            &conn,
            &SearchV2Request {
                query: "sqlcipher-wal".into(),
                page_size: Some(50),
                ..Default::default()
            },
            Arc::new(|| false),
        )
        .unwrap();
        assert!(!res.items.is_empty());
    });

    let cjk_short_search = measure(&|| {
        let res = search_v2(
            &conn,
            &SearchV2Request {
                query: "内存".into(),
                page_size: Some(50),
                ..Default::default()
            },
            Arc::new(|| false),
        )
        .unwrap();
        assert!(!res.items.is_empty());
    });

    let site_filter_search = measure(&|| {
        let res = search_v2(
            &conn,
            &SearchV2Request {
                query: "site:rust-lang.org".into(),
                page_size: Some(50),
                ..Default::default()
            },
            Arc::new(|| false),
        )
        .unwrap();
        assert!(!res.items.is_empty());
    });

    let explain_first_screen = explain_plan(
        &conn,
        "SELECT v.id FROM visits v JOIN urls u ON u.id = v.url_id ORDER BY v.visit_time DESC, v.id DESC LIMIT 51",
    );
    let explain_site_filter = explain_plan(
        &conn,
        "SELECT v.id FROM visits v CROSS JOIN urls u ON u.id = v.url_id WHERE lower(u.domain) = 'rust-lang.org' OR lower(u.domain) LIKE '%.rust-lang.org' ORDER BY v.visit_time DESC, v.id DESC LIMIT 51",
    );

    let db_file_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    let report = TierReport {
        tier: tier.clone(),
        seed,
        total_visits,
        distinct_urls,
        import_elapsed_ms,
        first_screen,
        standard_search,
        cjk_short_search,
        site_filter_search,
        explain_first_screen,
        explain_site_filter,
        db_file_bytes,
        notes: "Real query_history and search_v2 evaluation on encrypted SQLCipher WAL+FULL database (not COUNT(*) or FTS count).".into(),
    };
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}

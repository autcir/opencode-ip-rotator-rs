use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

pub struct Db {
    path: PathBuf,
    lock: Mutex<()>,
}

impl Db {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        Ok(conn)
    }

    pub fn init(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        match self.conn() {
            Ok(conn) => {
                let _ = conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS ip_history (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        timestamp DATETIME DEFAULT CURRENT_TIMESTAMP,
                        ip TEXT NOT NULL,
                        country TEXT,
                        city TEXT,
                        flag TEXT
                    );
                    CREATE TABLE IF NOT EXISTS active_flow_leases (
                        id TEXT PRIMARY KEY,
                        expires_at REAL NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS quota_observations (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        timestamp DATETIME DEFAULT CURRENT_TIMESTAMP,
                        ip TEXT,
                        tokens INTEGER NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS model_usage (
                        model_name TEXT PRIMARY KEY,
                        requests INTEGER DEFAULT 0,
                        prompt_tokens INTEGER DEFAULT 0,
                        completion_tokens INTEGER DEFAULT 0,
                        total_tokens INTEGER DEFAULT 0,
                        estimated_cost_usd REAL DEFAULT 0.0
                    );",
                );
                let has_city = conn
                    .prepare("PRAGMA table_info(ip_history)")
                    .and_then(|mut stmt| {
                        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
                        let mut found = false;
                        for name in rows.flatten() {
                            if name == "city" {
                                found = true;
                            }
                        }
                        Ok(found)
                    })
                    .unwrap_or(true);
                if !has_city {
                    let _ = conn.execute("ALTER TABLE ip_history ADD COLUMN city TEXT", []);
                    log::info!("Migrated ip_history: added city column");
                }
                log::info!("Database initialized at {}", self.path.display());
            }
            Err(err) => log::error!("Failed to initialize database: {err}"),
        }
    }

    pub fn acquire_flow_lease(&self, lease_id: &str, ttl_seconds: u64) -> bool {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let expires = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
            + ttl_seconds as f64;
        match self.conn() {
            Ok(conn) => conn
                .execute(
                    "INSERT OR REPLACE INTO active_flow_leases (id, expires_at) VALUES (?1, ?2)",
                    params![lease_id, expires],
                )
                .map(|_| true)
                .unwrap_or_else(|err| {
                    log::warn!("Failed to acquire flow lease: {err}");
                    false
                }),
            Err(err) => {
                log::warn!("Failed to acquire flow lease: {err}");
                false
            }
        }
    }

    pub fn release_flow_lease(&self, lease_id: &str) -> bool {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        match self.conn() {
            Ok(conn) => conn
                .execute(
                    "DELETE FROM active_flow_leases WHERE id = ?1",
                    params![lease_id],
                )
                .map(|_| true)
                .unwrap_or_else(|err| {
                    log::warn!("Failed to release flow lease: {err}");
                    false
                }),
            Err(err) => {
                log::warn!("Failed to release flow lease: {err}");
                false
            }
        }
    }

    pub fn has_active_flow_leases(&self) -> bool {
        if !self.path.exists() {
            return false;
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        match self.conn() {
            Ok(conn) => {
                let _ = conn.execute(
                    "DELETE FROM active_flow_leases WHERE expires_at <= ?1",
                    params![now],
                );
                match conn.query_row("SELECT 1 FROM active_flow_leases LIMIT 1", [], |_| Ok(())) {
                    Ok(()) => true,
                    Err(rusqlite::Error::QueryReturnedNoRows) => false,
                    Err(err) => {
                        let text = err.to_string().to_ascii_lowercase();
                        if text.contains("no such table") {
                            false
                        } else {
                            log::warn!("Unable to inspect active stream leases: {err}");
                            true
                        }
                    }
                }
            }
            Err(err) => {
                log::warn!("Unable to inspect active stream leases: {err}");
                false
            }
        }
    }

    pub fn record_ip(&self, ip: &str, country: &str, city: &str, flag: &str) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(conn) = self.conn()
            && let Err(err) = conn.execute(
                "INSERT INTO ip_history (ip, country, city, flag) VALUES (?1, ?2, ?3, ?4)",
                params![ip, country, city, flag],
            )
        {
            log::warn!("Failed to record IP history: {err}");
        }
    }

    /// Read-only for the dashboard; kept compiled without the dashboard
    /// feature so tests keep exercising them.
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    pub fn get_recent_ips(&self, limit: usize) -> Vec<Value> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        if let Ok(conn) = self.conn()
            && let Ok(mut stmt) = conn.prepare(
                "SELECT timestamp, ip, country, city, flag FROM ip_history ORDER BY id DESC LIMIT ?1",
            ) {
                let rows = stmt.query_map(params![limit as i64], |row| {
                    Ok(json!({
                        "timestamp": row.get::<_, Option<String>>(0)?,
                        "ip": row.get::<_, String>(1)?,
                        "country": row.get::<_, Option<String>>(2)?,
                        "city": row.get::<_, Option<String>>(3)?,
                        "flag": row.get::<_, Option<String>>(4)?,
                    }))
                });
                if let Ok(rows) = rows {
                    for row in rows.flatten() {
                        out.push(row);
                    }
                }
            }
        out
    }

    pub fn record_quota_observation(&self, ip: &str, tokens: u64) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(conn) = self.conn()
            && let Err(err) = conn.execute(
                "INSERT INTO quota_observations (ip, tokens) VALUES (?1, ?2)",
                params![ip, tokens as i64],
            )
        {
            log::warn!("Failed to record quota observation: {err}");
        }
    }

    pub fn max_quota_observation(&self) -> u64 {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(conn) = self.conn()
            && let Ok(value) = conn.query_row(
                "SELECT COALESCE(MAX(tokens), 0) FROM quota_observations",
                [],
                |row| row.get::<_, i64>(0),
            )
        {
            return value.max(0) as u64;
        }
        0
    }

    pub fn get_quota_observations(&self, limit: usize) -> Vec<Value> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        if let Ok(conn) = self.conn()
            && let Ok(mut stmt) = conn.prepare(
                "SELECT timestamp, ip, tokens FROM quota_observations ORDER BY id DESC LIMIT ?1",
            )
            && let Ok(rows) = stmt.query_map(params![limit as i64], |row| {
                Ok(json!({
                    "timestamp": row.get::<_, Option<String>>(0)?,
                    "ip": row.get::<_, Option<String>>(1)?,
                    "tokens": row.get::<_, i64>(2)?,
                }))
            })
        {
            for row in rows.flatten() {
                out.push(row);
            }
        }
        out
    }

    pub fn record_usage(
        &self,
        model_name: &str,
        prompt_tokens: i64,
        completion_tokens: i64,
        cost: f64,
    ) {
        let total = prompt_tokens + completion_tokens;
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(conn) = self.conn()
            && let Err(err) = conn.execute(
                "INSERT INTO model_usage (model_name, requests, prompt_tokens, completion_tokens, total_tokens, estimated_cost_usd)
                 VALUES (?1, 1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(model_name) DO UPDATE SET
                    requests = requests + 1,
                    prompt_tokens = prompt_tokens + excluded.prompt_tokens,
                    completion_tokens = completion_tokens + excluded.completion_tokens,
                    total_tokens = total_tokens + excluded.total_tokens,
                    estimated_cost_usd = estimated_cost_usd + excluded.estimated_cost_usd",
                params![model_name, prompt_tokens, completion_tokens, total, cost],
            ) {
                log::warn!("Failed to record model usage: {err}");
            }
    }

    /// Read-only for the dashboard; kept compiled without the dashboard
    /// feature so tests keep exercising them.
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    pub fn load_all_usage(&self) -> Map<String, Value> {
        let mut out = Map::new();
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(conn) = self.conn()
            && let Ok(mut stmt) = conn.prepare(
                "SELECT model_name, requests, prompt_tokens, completion_tokens, total_tokens, estimated_cost_usd FROM model_usage",
            )
                && let Ok(rows) = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        json!({
                            "requests": row.get::<_, i64>(1)?,
                            "prompt_tokens": row.get::<_, i64>(2)?,
                            "completion_tokens": row.get::<_, i64>(3)?,
                            "total_tokens": row.get::<_, i64>(4)?,
                            "estimated_cost_usd": row.get::<_, f64>(5)?,
                        }),
                    ))
                }) {
                    for (name, value) in rows.flatten() {
                        out.insert(name, value);
                    }
                }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

    fn temp_db() -> PathBuf {
        let n = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "opencode-ip-rotator-db-test-{}-{}.db",
            std::process::id(),
            n
        ))
    }

    fn cleanup(path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn quota_observations_roundtrip_and_keep_maximum() {
        let path = temp_db();
        let db = Db::new(path.clone());
        db.init();
        assert_eq!(db.max_quota_observation(), 0);
        db.record_quota_observation("1.1.1.1", 1_000);
        db.record_quota_observation("2.2.2.2", 5_000);
        assert_eq!(db.max_quota_observation(), 5_000);
        let rows = db.get_quota_observations(10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["tokens"], 5_000);
        cleanup(&path);
    }

    #[test]
    fn ip_history_and_model_usage_roundtrip() {
        let path = temp_db();
        let db = Db::new(path.clone());
        db.init();
        db.record_ip("203.0.113.7", "Italy", "Salerno", "IT");
        let recent = db.get_recent_ips(5);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0]["ip"], "203.0.113.7");
        assert_eq!(recent[0]["country"], "Italy");

        db.record_usage("big-pickle", 10, 5, 0.0);
        db.record_usage("big-pickle", 20, 5, 0.0);
        let usage = db.load_all_usage();
        assert_eq!(usage["big-pickle"]["requests"], 2);
        assert_eq!(usage["big-pickle"]["prompt_tokens"], 30);
        assert_eq!(usage["big-pickle"]["completion_tokens"], 10);
        assert_eq!(usage["big-pickle"]["total_tokens"], 40);
        cleanup(&path);
    }

    #[test]
    fn flow_leases_block_rotation_only_while_active() {
        let path = temp_db();
        let db = Db::new(path.clone());
        db.init();
        assert!(!db.has_active_flow_leases());
        assert!(db.acquire_flow_lease("lease-1", 60));
        assert!(db.has_active_flow_leases());
        assert!(db.release_flow_lease("lease-1"));
        assert!(!db.has_active_flow_leases());
        cleanup(&path);
    }
}

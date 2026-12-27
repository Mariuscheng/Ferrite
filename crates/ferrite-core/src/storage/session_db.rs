use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};

use crate::config::Config;
use crate::session::SessionSnapshot;
use crate::telemetry::now_millis;

/// Embedded SQLite store (`<AppData>/ferrite/ferrite.db`) for sessions and telemetry.
pub struct SessionDb {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl SessionDb {
    pub fn open_default() -> Result<Self> {
        Self::open(Config::config_dir().join("ferrite.db"))
    }

    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create SQLite parent dir {:?}", parent))?;
        }

        let conn = Connection::open(&path)
            .with_context(|| format!("Failed to open SQLite database {:?}", path))?;

        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                workspace_root TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                metadata_json TEXT NOT NULL,
                messages_json TEXT NOT NULL,
                telemetry_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_updated
                ON sessions (updated_at_ms DESC);
            "#,
        )
        .context("Failed to initialize Ferrite SQLite schema")?;

        Ok(Self {
            path,
            conn: Mutex::new(conn),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Upsert a full session snapshot.
    pub fn save_snapshot(&self, snapshot: &SessionSnapshot) -> Result<()> {
        let now = now_millis() as i64;
        let created_at_ms = snapshot
            .metadata
            .get("created_at")
            .and_then(|v| v.parse::<i64>().ok())
            .map(|secs| secs.saturating_mul(1000))
            .unwrap_or(now);

        let metadata_json = serde_json::to_string(&snapshot.metadata)?;
        let messages_json = serde_json::to_string(&snapshot.messages)?;
        let telemetry_json = serde_json::to_string(&snapshot.telemetry)?;

        let conn = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        conn.execute(
            r#"
            INSERT INTO sessions (
                id, title, workspace_root, created_at_ms, updated_at_ms,
                metadata_json, messages_json, telemetry_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                workspace_root = excluded.workspace_root,
                updated_at_ms = excluded.updated_at_ms,
                metadata_json = excluded.metadata_json,
                messages_json = excluded.messages_json,
                telemetry_json = excluded.telemetry_json
            "#,
            params![
                snapshot.id,
                snapshot.title,
                snapshot.workspace_root,
                created_at_ms,
                now,
                metadata_json,
                messages_json,
                telemetry_json
            ],
        )
        .with_context(|| format!("Failed to upsert session '{}'", snapshot.id))?;

        Ok(())
    }

    /// Load all sessions whose `updated_at_ms` is within `max_age_secs` (or all if `None`).
    pub fn load_snapshots(&self, max_age_secs: Option<u64>) -> Result<Vec<SessionSnapshot>> {
        let cutoff_ms: i64 = match max_age_secs {
            Some(secs) => (now_millis().saturating_sub(secs.saturating_mul(1000))) as i64,
            None => 0,
        };

        let conn = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if max_age_secs.is_some() {
            let _ = conn.execute(
                "DELETE FROM sessions WHERE updated_at_ms < ?1",
                params![cutoff_ms],
            );
        }

        let mut stmt = conn.prepare(
            r#"
            SELECT id, title, workspace_root, metadata_json, messages_json, telemetry_json
            FROM sessions
            ORDER BY created_at_ms ASC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let title: String = row.get(1)?;
            let workspace_root: String = row.get(2)?;
            let metadata_json: String = row.get(3)?;
            let messages_json: String = row.get(4)?;
            let telemetry_json: String = row.get(5)?;
            Ok((
                id,
                title,
                workspace_root,
                metadata_json,
                messages_json,
                telemetry_json,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows.flatten() {
            let (id, title, workspace_root, metadata_json, messages_json, telemetry_json) = row;
            let metadata = serde_json::from_str(&metadata_json).unwrap_or_default();
            let messages = serde_json::from_str(&messages_json).unwrap_or_default();
            let telemetry = serde_json::from_str(&telemetry_json).unwrap_or_default();
            out.push(SessionSnapshot {
                id,
                title,
                workspace_root,
                messages,
                metadata,
                telemetry,
            });
        }
        Ok(out)
    }

    /// Delete a session by id.
    pub fn delete_session(&self, session_id: &str) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rows = conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        Ok(rows > 0)
    }

    /// One-time migration helper: import legacy `sessions/*.json` files into SQLite
    /// and remove the migrated JSON files on success.
    pub fn migrate_legacy_json_dir(&self, legacy_dir: &Path) -> usize {
        if !legacy_dir.exists() {
            return 0;
        }
        let mut migrated = 0usize;
        if let Ok(entries) = fs::read_dir(legacy_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(snapshot) = serde_json::from_str::<SessionSnapshot>(&content) {
                        if self.save_snapshot(&snapshot).is_ok() {
                            let _ = fs::remove_file(&path);
                            migrated += 1;
                        }
                    }
                }
            }
        }
        migrated
    }
}

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ferrite_protocol::{ShadowSnapshotRecord, SnapshotFileEntry};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::telemetry::now_millis;
use crate::tools::ToolRegistry;

/// Result of reverting a shadow snapshot transaction.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RevertReport {
    pub tx_id: String,
    pub restored_files: Vec<String>,
    pub removed_new_files: Vec<String>,
}

/// AppData-backed shadow snapshot manager (`<AppData>/ferrite/snapshots/`).
///
/// Replaces workspace-polluting `.ferrite-bak` files and works uniformly for
/// both text source files and binary assets (DOCX / XLSX / PPTX / PDF / PNG).
#[derive(Debug, Clone)]
pub struct ShadowSnapshotStore {
    root: PathBuf,
}

impl ShadowSnapshotStore {
    pub fn default_store() -> Self {
        Self::new(Config::config_dir().join("snapshots"))
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn workspace_bucket(&self, workspace_root: &str) -> PathBuf {
        let canonical = Path::new(workspace_root)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(workspace_root));
        let normalized = canonical.to_string_lossy().to_lowercase();
        let mut hasher = Sha256::new();
        hasher.update(normalized.as_bytes());
        let hash = hex::encode(hasher.finalize());
        self.root.join(&hash[..16])
    }

    fn tx_dir(&self, workspace_root: &str, tx_id: &str) -> Result<PathBuf> {
        if tx_id.is_empty()
            || tx_id.contains('/')
            || tx_id.contains('\\')
            || tx_id.contains("..")
        {
            anyhow::bail!("Invalid transaction id '{}'", tx_id);
        }
        Ok(self.workspace_bucket(workspace_root).join(tx_id))
    }

    /// Snapshot one or more workspace-relative file paths *before* modifying them.
    /// Files that do not yet exist are recorded with `existed_before = false` so
    /// reverting the transaction deletes newly created files cleanly.
    pub fn capture_before_edit(
        &self,
        workspace_root: &str,
        rel_paths: &[&str],
        tool: &str,
        summary: &str,
    ) -> Result<ShadowSnapshotRecord> {
        let timestamp_ms = now_millis();
        let short_uuid = uuid::Uuid::new_v4().simple().to_string();
        let tx_id = format!("tx-{}-{}", timestamp_ms, &short_uuid[..8]);
        let tx_dir = self.tx_dir(workspace_root, &tx_id)?;
        let files_dir = tx_dir.join("files");
        fs::create_dir_all(&files_dir)
            .with_context(|| format!("Failed to create snapshot dir {:?}", files_dir))?;

        let mut entries = Vec::with_capacity(rel_paths.len());
        for (idx, rel_path) in rel_paths.iter().enumerate() {
            let full_path = ToolRegistry::resolve_workspace_path(
                workspace_root,
                rel_path,
                "shadow_snapshot",
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            let normalized_rel = rel_path.replace('\\', "/");
            if full_path.exists() && full_path.is_file() {
                let bytes = fs::read(&full_path)
                    .with_context(|| format!("Failed to read {:?} for snapshot", full_path))?;
                let mut hasher = Sha256::new();
                hasher.update(&bytes);
                let sha256 = hex::encode(hasher.finalize());

                let backup_name = format!("{:04}.bin", idx);
                let backup_path = files_dir.join(&backup_name);
                fs::write(&backup_path, &bytes)
                    .with_context(|| format!("Failed to write backup {:?}", backup_path))?;

                entries.push(SnapshotFileEntry {
                    rel_path: normalized_rel,
                    existed_before: true,
                    backup_rel_path: Some(format!("files/{}", backup_name)),
                    sha256_before: Some(sha256),
                });
            } else {
                entries.push(SnapshotFileEntry {
                    rel_path: normalized_rel,
                    existed_before: false,
                    backup_rel_path: None,
                    sha256_before: None,
                });
            }
        }

        let record = ShadowSnapshotRecord {
            tx_id,
            timestamp_ms,
            workspace_root: workspace_root.to_string(),
            tool: tool.to_string(),
            summary: summary.to_string(),
            files: entries,
        };

        let manifest_path = tx_dir.join("manifest.json");
        let manifest_json = serde_json::to_string_pretty(&record)?;
        fs::write(&manifest_path, manifest_json)
            .with_context(|| format!("Failed to write snapshot manifest {:?}", manifest_path))?;

        Ok(record)
    }

    /// List snapshot transactions for a workspace, newest first.
    pub fn list_snapshots(&self, workspace_root: &str) -> Result<Vec<ShadowSnapshotRecord>> {
        let bucket = self.workspace_bucket(workspace_root);
        if !bucket.exists() {
            return Ok(Vec::new());
        }

        let mut records = Vec::new();
        for entry in fs::read_dir(&bucket)? {
            let entry = entry?;
            let manifest_path = entry.path().join("manifest.json");
            if manifest_path.is_file() {
                if let Ok(text) = fs::read_to_string(&manifest_path) {
                    if let Ok(record) = serde_json::from_str::<ShadowSnapshotRecord>(&text) {
                        records.push(record);
                    }
                }
            }
        }

        records.sort_by_key(|a| std::cmp::Reverse(a.timestamp_ms));
        Ok(records)
    }

    /// Atomically revert all files recorded in `tx_id`.
    pub fn revert_transaction(
        &self,
        workspace_root: &str,
        tx_id: &str,
    ) -> Result<RevertReport> {
        let tx_dir = self.tx_dir(workspace_root, tx_id)?;
        let manifest_path = tx_dir.join("manifest.json");
        let text = fs::read_to_string(&manifest_path)
            .with_context(|| format!("Snapshot transaction '{}' not found", tx_id))?;
        let record: ShadowSnapshotRecord = serde_json::from_str(&text)?;

        let mut restored_files = Vec::new();
        let mut removed_new_files = Vec::new();

        for file_entry in &record.files {
            let full_path = ToolRegistry::resolve_workspace_path(
                workspace_root,
                &file_entry.rel_path,
                "revert_snapshot",
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            if file_entry.existed_before {
                let backup_rel = file_entry
                    .backup_rel_path
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Missing backup path for {}", file_entry.rel_path))?;
                let backup_abs = tx_dir.join(backup_rel);
                let bytes = fs::read(&backup_abs)
                    .with_context(|| format!("Failed to read backup {:?}", backup_abs))?;
                if let Some(parent) = full_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&full_path, bytes)
                    .with_context(|| format!("Failed to restore {:?}", full_path))?;
                restored_files.push(file_entry.rel_path.clone());
            } else if full_path.exists() {
                fs::remove_file(&full_path)
                    .with_context(|| format!("Failed to remove newly created {:?}", full_path))?;
                removed_new_files.push(file_entry.rel_path.clone());
            }
        }

        Ok(RevertReport {
            tx_id: record.tx_id,
            restored_files,
            removed_new_files,
        })
    }

    /// Generate a unified diff between the most recent snapshot of `rel_path`
    /// and its current on-disk UTF-8 content.
    pub fn diff_latest_for_file(&self, workspace_root: &str, rel_path: &str) -> Result<String> {
        let normalized_target = rel_path.replace('\\', "/");
        let snapshots = self.list_snapshots(workspace_root)?;

        for record in snapshots {
            if let Some(entry) = record
                .files
                .iter()
                .find(|f| f.rel_path == normalized_target)
            {
                let full_path = ToolRegistry::resolve_workspace_path(
                    workspace_root,
                    rel_path,
                    "shadow_diff",
                )
                .map_err(|e| anyhow::anyhow!(e))?;

                let old_text = if entry.existed_before {
                    let tx_dir = self.tx_dir(workspace_root, &record.tx_id)?;
                    let backup_rel = entry.backup_rel_path.as_deref().unwrap_or("");
                    fs::read_to_string(tx_dir.join(backup_rel))
                        .unwrap_or_else(|_| String::from("<binary file>"))
                } else {
                    String::new()
                };

                let new_text = fs::read_to_string(&full_path)
                    .unwrap_or_else(|_| String::from("<binary or deleted file>"));

                let diff = similar::TextDiff::from_lines(&old_text, &new_text);
                return Ok(diff
                    .unified_diff()
                    .header(
                        &format!("a/{}", normalized_target),
                        &format!("b/{}", normalized_target),
                    )
                    .context_radius(3)
                    .to_string());
            }
        }

        anyhow::bail!("No shadow snapshot found for '{}'", rel_path)
    }
}

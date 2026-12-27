use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use ferrite_protocol::BlobHandle;
use sha2::{Digest, Sha256};

use crate::config::Config;

/// Default TTL for cached blobs (7 days).
pub const DEFAULT_BLOB_TTL_SECS: u64 = 7 * 24 * 3600;

/// Slice returned by `BlobStore::read_slice`.
#[derive(Debug, Clone)]
pub struct BlobSlice {
    pub blob_id: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub content: String,
    pub has_more: bool,
}

/// Content-addressable local blob store (`<AppData>/ferrite/blobs/`).
///
/// Large tool outputs (>4 KB or >120 lines) are persisted here and replaced
/// inline in conversation history with a short `@blob:<id>` reference + preview,
/// cutting repeated input token costs drastically.
#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    pub fn default_store() -> Self {
        Self::new(Config::config_dir().join("blobs"))
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure_dir(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("Failed to create blob store dir {:?}", self.root))
    }

    fn blob_path(&self, blob_id: &str) -> Result<PathBuf> {
        let cleaned = blob_id.strip_prefix("@blob:").unwrap_or(blob_id).trim();
        if cleaned.is_empty()
            || cleaned.len() > 64
            || !cleaned.chars().all(|c| c.is_ascii_hexdigit())
        {
            anyhow::bail!("Invalid blob id '{}'", blob_id);
        }
        Ok(self.root.join(format!("{}.txt", cleaned)))
    }

    /// Store UTF-8 content and return its deduplicated content-addressed handle.
    pub fn put(&self, content: &str) -> Result<BlobHandle> {
        self.ensure_dir()?;
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        let full_hex = hex::encode(hasher.finalize());
        // 16 hex chars (64 bits) keeps handles short and readable in prompts.
        let blob_id = full_hex[..16].to_string();
        let path = self.blob_path(&blob_id)?;

        if !path.exists() {
            fs::write(&path, content)
                .with_context(|| format!("Failed to write blob {:?}", path))?;
        }

        Ok(BlobHandle {
            blob_id,
            raw_bytes: content.len(),
            raw_lines: content.lines().count(),
        })
    }

    /// Retrieve full text content for a blob id (accepts `id` or `@blob:id`).
    pub fn get(&self, blob_id: &str) -> Result<String> {
        let path = self.blob_path(blob_id)?;
        fs::read_to_string(&path)
            .with_context(|| format!("Blob '{}' not found in {:?}", blob_id, self.root))
    }

    /// Read a line-bounded window from a stored blob (1-based `start_line`).
    pub fn read_slice(
        &self,
        blob_id: &str,
        start_line: usize,
        max_lines: usize,
    ) -> Result<BlobSlice> {
        let raw = self.get(blob_id)?;
        let lines: Vec<&str> = raw.lines().collect();
        let total_lines = lines.len();
        let normalized_id = blob_id
            .strip_prefix("@blob:")
            .unwrap_or(blob_id)
            .trim()
            .to_string();

        if total_lines == 0 {
            return Ok(BlobSlice {
                blob_id: normalized_id,
                start_line: 1,
                end_line: 0,
                total_lines: 0,
                content: String::new(),
                has_more: false,
            });
        }

        let start = start_line.max(1).min(total_lines);
        let limit = max_lines.clamp(1, 300);
        let start_idx = start - 1;
        let end_idx = (start_idx + limit).min(total_lines);

        let mut content = String::new();
        for (offset, line) in lines[start_idx..end_idx].iter().enumerate() {
            content.push_str(&format!("{:>4} | {}\n", start + offset, line));
        }

        Ok(BlobSlice {
            blob_id: normalized_id,
            start_line: start,
            end_line: end_idx,
            total_lines,
            content,
            has_more: end_idx < total_lines,
        })
    }

    /// Delete blobs older than `ttl_secs`. Returns number of files removed.
    pub fn purge_older_than(&self, ttl_secs: u64) -> usize {
        if !self.root.exists() {
            return 0;
        }
        let now = SystemTime::now();
        let ttl = Duration::from_secs(ttl_secs);
        let mut removed = 0usize;

        if let Ok(entries) = fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("txt") {
                    continue;
                }
                if let Ok(meta) = fs::metadata(&path) {
                    if let Ok(modified) = meta.modified() {
                        if let Ok(age) = now.duration_since(modified) {
                            if age > ttl && fs::remove_file(&path).is_ok() {
                                removed += 1;
                            }
                        }
                    }
                }
            }
        }
        removed
    }
}

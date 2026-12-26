//! Ingestion pipeline — mine files into memory with incremental updates.

pub(crate) mod bounded;
pub mod lock;
pub mod permission;
#[allow(dead_code)] // Used by the worker and doctor.
pub(crate) mod queue;
mod scan;
pub(crate) mod status;
pub mod worker;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bootstrap::record_workspace_mine;
use crate::db::schema::Database;
use crate::error::MemoryError;
use crate::mcp::app::App;

const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_CHUNK_CHARS: usize = 2_400;
const CHUNK_OVERLAP_CHARS: usize = 240;
const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct MineManifest {
    version: u32,
    root: String,
    files: HashMap<String, MineManifestEntry>,
}

impl MineManifest {
    /// Recheck every entry against the database before relying on it again.
    fn distrust(&mut self) {
        for entry in self.files.values_mut() {
            entry.verified = false;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MineManifestEntry {
    /// Old manifests were shared by all stores. Trust each legacy fingerprint
    /// only after confirming that its chunks exist in this database.
    #[serde(default)]
    verified: bool,
    content_hash: String,
    chunk_count: usize,
    updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mtime_ns: Option<u64>,
}

impl MineManifestEntry {
    fn matches(
        &self,
        db: &Database,
        root: &Path,
        file: &CandidateFile,
    ) -> Result<bool, MemoryError> {
        if self.content_hash != file.content_hash {
            return Ok(false);
        }
        if self.verified {
            return Ok(true);
        }
        // A different database can have the same chunk count but older text.
        // Compare deterministic row IDs, including the empty set for secrets.
        let prepared = PreparedFile::new(root, root.join(".git").exists(), file)?;
        let expected = prepared
            .chunks
            .iter()
            .enumerate()
            .map(|(index, chunk)| {
                mined_drawer_id(
                    chunk,
                    &prepared.wing,
                    &prepared.room,
                    &prepared.source_file,
                    index,
                )
            })
            .collect::<HashSet<_>>();
        db.with_connection(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id FROM drawers WHERE source_file = ?1 AND added_by = ?2",
            )?;
            let mut rows = stmt.query(rusqlite::params![
                prepared.source_file,
                crate::db::drawers::MINED_ADDED_BY
            ])?;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                if !expected.contains(&row.get::<_, String>(0)?) {
                    return Ok(false);
                }
                count += 1;
            }
            Ok(count == expected.len() && count == self.chunk_count)
        })
    }
}

struct CandidateFile {
    absolute_path: PathBuf,
    content: String,
    content_hash: String,
}

/// Directories that must never be mined regardless of user input.
const BLOCKED_SYSTEM_PREFIXES: &[&str] = &[
    "/etc", "/usr", "/var", "/sys", "/proc", "/dev", "/boot", "/run", "/bin", "/sbin", "/lib",
    "/lib64",
];

pub fn mine_directory(app: &App, path: &str) -> Result<(), MemoryError> {
    mine_directory_if(app, path, |_| Ok(true)).map(|_| ())
}

/// Evaluate the bootstrap predicate under the same lock as the manifest
/// and workspace state writes. False means another caller already mined.
pub(crate) fn mine_directory_if(
    app: &App,
    path: &str,
    should_mine: impl FnOnce(&Path) -> Result<bool, MemoryError>,
) -> Result<bool, MemoryError> {
    // Fail closed on a DB-only `App` (`App::new_server_ready` before warm-up,
    // as read-only hooks open it): its noop embedder would store all-zero
    // vectors no search can match, and the manifest would mark the files done.
    app.ensure_embedder_ready()?;
    let root = PathBuf::from(path);
    if !root.is_dir() {
        return Err(MemoryError::NotFound(format!(
            "Directory not found for mining: {path}"
        )));
    }

    // Canonicalize to resolve symlinks before checking system-path boundaries.
    let root = root.canonicalize().unwrap_or(root);
    let root_str = root.to_string_lossy();
    if BLOCKED_SYSTEM_PREFIXES
        .iter()
        .any(|prefix| root_str == *prefix || root_str.starts_with(&format!("{}/", prefix)))
    {
        return Err(MemoryError::Validation(format!(
            "Mining of system directory '{root_str}' is not allowed"
        )));
    }

    let _lock = match lock::RootLock::acquire_within(
        &app.config.state_dir,
        &root,
        std::time::Duration::from_secs(5),
    ) {
        Ok(lock) => Some(lock),
        Err(MemoryError::Io(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
            tracing::warn!(%e, path = %root.display(), "File locking unsupported, mining without a lock");
            None
        }
        Err(e) => return Err(e),
    };
    if !should_mine(&root)? {
        return Ok(false);
    }
    let (manifest_path, mut manifest) = load_store_manifest(&app.config, &root)?;
    let current_files = collect_candidate_files(&root, include_hidden_paths())?;
    let current_paths: HashSet<String> = current_files
        .iter()
        .map(|file| file.absolute_path.display().to_string())
        .collect();

    let mut pending = std::collections::BTreeSet::new();
    let worker_lost = status::worker_intent(&app.config, &root, &mut pending)?;
    let (journal, manual_lost) = status::ManualJournal::open(&app.config, &root, &mut pending)?;
    let intent_lost = worker_lost || manual_lost;
    if intent_lost {
        manifest.distrust();
        // Survive another interruption before the final save.
        save_manifest(&manifest_path, &manifest)?;
    }
    // Include interrupted first inserts even if no manifest ever listed them.
    pending.extend(
        manifest
            .files
            .keys()
            .filter(|path| !current_paths.contains(path.as_str()))
            .cloned(),
    );
    for file in &current_files {
        let key = file.absolute_path.display().to_string();
        if let Some(entry) = manifest.files.get_mut(&key) {
            if entry.matches(&app.db, &root, file)? {
                entry.verified = true;
                continue;
            }
        }
        pending.insert(key);
    }
    journal.save(&pending)?;
    for removed in pending
        .iter()
        .filter(|path| !current_paths.contains(path.as_str()))
    {
        app.db.delete_drawers_by_source_file(removed)?;
        manifest.files.remove(removed);
    }

    let root_has_git = root.join(".git").exists();

    for file in current_files {
        let source_file = file.absolute_path.display().to_string();
        if !pending.contains(&source_file) {
            continue;
        }

        let prepared = PreparedFile::new(&root, root_has_git, &file)?;
        let embeddings = prepared.embed(&mut |chunks| {
            let mut embedder = app
                .embedder
                .write()
                .map_err(|e| MemoryError::Lock(format!("Embedder lock poisoned: {e}")))?;
            embedder.embed_batch(chunks).map_err(MemoryError::Embed)
        })?;
        prepared.write(&app.db, &embeddings)?;
        manifest.files.insert(
            source_file,
            MineManifestEntry {
                verified: true,
                content_hash: file.content_hash,
                chunk_count: prepared.chunks.len(),
                updated_at: chrono::Utc::now().to_rfc3339(),
                size: None,
                mtime_ns: None,
            },
        );
        app.mark_dirty();
    }

    save_manifest(&manifest_path, &manifest)?;
    if !pending.is_empty() || intent_lost {
        status::clear_worker_intent(&app.config, &root)?;
        journal.clear()?;
    }
    record_workspace_mine(&app.config, &root)?;
    Ok(true)
}

type EmbedBatch<'a> = dyn FnMut(&[&str]) -> Result<Vec<f32>, MemoryError> + 'a;

struct PreparedFile {
    source_file: String,
    wing: String,
    room: String,
    chunks: Vec<String>,
}

impl PreparedFile {
    fn new(root: &Path, root_has_git: bool, file: &CandidateFile) -> Result<Self, MemoryError> {
        let (wing, room) = derive_location(root, &file.absolute_path, root_has_git)?;
        // Empty chunks evict prior rows when a file gains credentials.
        let chunks = if file_contains_secrets(&file.content) {
            tracing::debug!(path = %file.absolute_path.display(), "skipping file: possible secrets detected");
            Vec::new()
        } else {
            chunk_text(&file.content)
        };
        Ok(Self {
            source_file: file.absolute_path.display().to_string(),
            wing,
            room,
            chunks,
        })
    }

    fn embed(&self, embed: &mut EmbedBatch<'_>) -> Result<Vec<f32>, MemoryError> {
        if self.chunks.is_empty() {
            return Ok(Vec::new());
        }
        let refs: Vec<_> = self.chunks.iter().map(String::as_str).collect();
        embed(&refs)
    }

    fn write(&self, db: &Database, embeddings: &[f32]) -> Result<(), MemoryError> {
        let Self {
            source_file,
            wing,
            room,
            chunks,
        } = self;
        // This reads before it writes. A deferred transaction would fail at
        // once, instead of waiting, whenever another process is writing.
        db.with_immediate_transaction(|tx| {
            Database::delete_drawers_by_source_file_tx(tx, source_file)?;
            for (chunk_index, chunk) in chunks.iter().enumerate() {
                let start = chunk_index * ironrace_embed::embedder::EMBED_DIM;
                let end = start + ironrace_embed::embedder::EMBED_DIM;
                let embedding = embeddings.get(start..end).ok_or_else(|| {
                    MemoryError::Validation("Embedding batch length mismatch during mining".into())
                })?;
                let id = mined_drawer_id(chunk, wing, room, source_file, chunk_index);
                Database::insert_drawer_tx(
                    tx,
                    &id,
                    chunk,
                    embedding,
                    wing,
                    room,
                    source_file,
                    crate::db::drawers::MINED_ADDED_BY,
                )?;
            }
            Ok(())
        })
    }
}

fn include_hidden_paths() -> bool {
    std::env::var("IRONMEM_MINE_HIDDEN")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

fn collect_candidate_files(
    root: &Path,
    include_hidden: bool,
) -> Result<Vec<CandidateFile>, MemoryError> {
    let walker = candidate_walk(root, include_hidden);
    let mut files = Vec::new();
    for entry in walker {
        let entry = entry.map_err(|err| MemoryError::Io(std::io::Error::other(err.to_string())))?;
        let path = entry.path();
        if !path.is_file() || !is_candidate_file(path) {
            continue;
        }
        let bytes = std::fs::read(path)?;
        if let Some(file) = candidate_from_bytes(path, bytes) {
            files.push(file);
        }
    }
    Ok(files)
}

fn candidate_walk(root: &Path, include_hidden: bool) -> ignore::Walk {
    WalkBuilder::new(root)
        .standard_filters(!include_hidden)
        .hidden(!include_hidden)
        .git_ignore(true)
        .git_exclude(true)
        .filter_entry(|entry| !should_skip_entry(entry.path()))
        .build()
}

fn candidate_from_bytes(path: &Path, bytes: Vec<u8>) -> Option<CandidateFile> {
    if bytes.contains(&0) {
        return None;
    }
    let content = String::from_utf8(bytes).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(CandidateFile {
        absolute_path: path.to_path_buf(),
        content: trimmed.to_string(),
        content_hash: format!("{:x}", Sha256::digest(trimmed.as_bytes())),
    })
}

fn should_skip_entry(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "build"
            | ".build"
            | "dist"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".pytest_cache"
            | ".ruff_cache"
            | ".idea"
            | ".swiftpm"
            | "DerivedData"
    )
}

fn is_candidate_file(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if metadata.len() == 0 || metadata.len() > MAX_FILE_BYTES {
        return false;
    }

    has_candidate_name(path)
}

fn has_candidate_name(path: &Path) -> bool {
    let allowed = [
        "md", "txt", "rst", "py", "toml", "json", "yaml", "yml", "swift", "kt", "java", "js", "ts",
        "tsx", "jsx", "go", "rs", "sql", "html", "css", "sh",
    ];
    path.extension()
        .and_then(|value| value.to_str())
        .map(|ext| allowed.contains(&ext))
        .unwrap_or_else(|| {
            path.file_name()
                .and_then(|value| value.to_str())
                .map(|name| {
                    matches!(
                        name,
                        "README" | "README.md" | "TASKS.md" | "IMPLEMENTATION_PLAN.md"
                    )
                })
                .unwrap_or(false)
        })
}

/// The wing mining files a Git checkout's contents under, and a non-Git directory's
/// root-level files: the name of the directory mined, so a linked worktree gets its
/// own rather than its main checkout's.
pub(crate) fn checkout_wing(root: &Path) -> String {
    location_name(
        root.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("workspace"),
        "workspace",
    )
}

fn derive_location(
    root: &Path,
    file_path: &Path,
    root_has_git: bool,
) -> Result<(String, String), MemoryError> {
    let root_name = checkout_wing(root);
    let relative = file_path.strip_prefix(root).map_err(|_| {
        MemoryError::Validation("Failed to compute relative path during mining".into())
    })?;
    let parents: Vec<String> = relative
        .parent()
        .map(|parent| {
            parent
                .components()
                .filter_map(|component| component.as_os_str().to_str())
                .map(|part| location_name(part, "general"))
                .collect()
        })
        .unwrap_or_default();

    let (wing, room) = if root_has_git {
        (
            root_name,
            parents
                .first()
                .cloned()
                .unwrap_or_else(|| "general".to_string()),
        )
    } else {
        match parents.as_slice() {
            [] => (root_name, "general".to_string()),
            [wing] => (wing.clone(), "general".to_string()),
            [wing, room, ..] => (wing.clone(), room.clone()),
        }
    };

    Ok((
        crate::sanitize::sanitize_name(&wing, "wing")?,
        crate::sanitize::sanitize_name(&room, "room")?,
    ))
}

/// Returns true if the file content appears to contain credentials or secrets.
///
/// Uses simple case-insensitive substring matching — no regex, no external deps.
/// A single matching line skips the whole file; we never redact individual lines.
fn file_contains_secrets(content: &str) -> bool {
    for line in content.lines() {
        let lower = line.to_lowercase();
        // Key/token/password assignment patterns (require `=` to avoid matching
        // variable names like `secret_key_field_name` in docs or code).
        if lower.contains("_key=")
            || lower.contains("_secret=")
            || lower.contains("_token=")
            || lower.contains("_password=")
            || lower.contains("_passwd=")
            || lower.contains("api_key=")
            // Spaced variants: `OPENAI_API_KEY = "..."` style (TOML, .env, INI)
            || lower.contains("_key =")
            || lower.contains("_secret =")
            || lower.contains("_token =")
            || lower.contains("_password =")
            || lower.contains("_passwd =")
            || lower.contains("api_key =")
            // Bare config-style assignments
            || lower.contains("password =")
            || lower.contains("passwd =")
            || lower.contains("secret =")
            // PEM headers (private keys, certs, etc.)
            || lower.contains("-----begin")
            // Service-account JSON field
            || lower.contains("\"private_key\"")
        {
            return true;
        }
    }
    false
}

fn chunk_text(content: &str) -> Vec<String> {
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= MAX_CHUNK_CHARS {
        return vec![content.to_string()];
    }

    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let end = (start + MAX_CHUNK_CHARS).min(chars.len());
        let chunk: String = chars[start..end].iter().collect();
        let trimmed = chunk.trim();
        if !trimmed.is_empty() {
            chunks.push(trimmed.to_string());
        }
        if end == chars.len() {
            break;
        }
        start = end.saturating_sub(CHUNK_OVERLAP_CHARS);
    }
    chunks
}

fn mined_drawer_id(
    content: &str,
    wing: &str,
    room: &str,
    source_file: &str,
    chunk_index: usize,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hasher.update(wing.as_bytes());
    hasher.update(room.as_bytes());
    hasher.update(source_file.as_bytes());
    hasher.update(chunk_index.to_le_bytes());
    format!("{:x}", hasher.finalize())[..32].to_string()
}

fn root_key(root: &Path) -> String {
    format!("{:x}", Sha256::digest(root.to_string_lossy().as_bytes()))[..16].to_owned()
}

fn manifest_path_for_root(config: &crate::config::Config, root: &Path) -> PathBuf {
    status::store_dir(&config.state_dir, &config.db_path, "mine_manifests")
        .join(format!("{}.json", root_key(root)))
}

/// The manifest for `root` in this store, and the path to save it at. Before
/// manifests were kept per store, every database shared one file per root.
/// Start a store without its own manifest from that file: matching rows are
/// not embedded again, and files deleted since are still removed.
fn load_store_manifest(
    config: &crate::config::Config,
    root: &Path,
) -> Result<(PathBuf, MineManifest), MemoryError> {
    let path = manifest_path_for_root(config, root);
    let shared = config
        .state_dir
        .join("mine_manifests")
        .join(format!("{}.json", root_key(root)));
    if path.is_file() || path == shared || !shared.is_file() {
        let manifest = load_manifest(&path, root)?;
        return Ok((path, manifest));
    }
    let manifest = match load_manifest(&shared, root) {
        Ok(mut manifest) => {
            // It can describe the default store instead of this one.
            manifest.distrust();
            manifest
        }
        // Another store's file. Without it this is an ordinary first mine.
        Err(error) => {
            tracing::warn!(%error, path = %shared.display(), "Ignoring unreadable shared mining manifest");
            load_manifest(&path, root)?
        }
    };
    Ok((path, manifest))
}

fn load_manifest(path: &Path, root: &Path) -> Result<MineManifest, MemoryError> {
    if !path.is_file() {
        return Ok(MineManifest {
            version: MANIFEST_VERSION,
            root: root.display().to_string(),
            files: HashMap::new(),
        });
    }
    let raw = std::fs::read_to_string(path)?;
    let mut manifest: MineManifest = serde_json::from_str(&raw)?;
    if manifest.version == 0 {
        manifest.version = MANIFEST_VERSION;
    }
    if manifest.root.is_empty() {
        manifest.root = root.display().to_string();
    }
    Ok(manifest)
}

fn save_manifest(path: &Path, manifest: &MineManifest) -> Result<(), MemoryError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let raw = serde_json::to_string_pretty(manifest)?;
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("manifest"),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::write(&tmp, &raw)?;
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// A folder name as a valid wing or room. Names such as `x` or `日本語` are
/// legal folders but not legal wings: one must not stop the whole workspace.
pub(crate) fn location_name(raw: &str, fallback: &str) -> String {
    let name = sanitize_segment(raw, fallback);
    crate::sanitize::sanitize_name(&name, "name").unwrap_or_else(|_| fallback.to_owned())
}

fn sanitize_segment(raw: &str, fallback: &str) -> String {
    let mut sanitized = raw
        .trim_matches(|c: char| !c.is_alphanumeric())
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ' | '\'') {
                c
            } else {
                ' '
            }
        })
        .collect::<String>();
    sanitized = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    if sanitized.is_empty() {
        fallback.to_string()
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_text_splits_large_content() {
        let content = "a".repeat(MAX_CHUNK_CHARS + 500);
        let chunks = chunk_text(&content);
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].len() >= MAX_CHUNK_CHARS - 10);
    }

    #[test]
    fn derive_location_for_single_repo_uses_root_name_as_wing() {
        let root = Path::new("/tmp/glp1-companion-backend");
        let file = root.join("app/models.py");
        let (wing, room) = derive_location(root, &file, true).unwrap();
        assert_eq!(wing, "glp1-companion-backend");
        assert_eq!(room, "app");
    }

    #[test]
    fn derive_location_for_workspace_uses_first_component_as_wing() {
        let root = Path::new("/tmp/jcagentszero");
        let file = root.join("glp1-companion-frontend/Views/Home/HomeView.swift");
        let (wing, room) = derive_location(root, &file, false).unwrap();
        assert_eq!(wing, "glp1-companion-frontend");
        assert_eq!(room, "Views");
    }

    #[test]
    fn folder_names_which_are_not_valid_locations_use_the_fallback() {
        let root = Path::new("/tmp/x");
        for (file, git, expected) in [
            ("a/util.go", true, ("workspace", "general")),
            ("日本語/util.go", true, ("workspace", "general")),
            ("src/util.go", true, ("workspace", "src")),
            ("a/b/util.go", false, ("general", "general")),
        ] {
            let (wing, room) = derive_location(root, &root.join(file), git).unwrap();
            assert_eq!((wing.as_str(), room.as_str()), expected, "{file}");
        }
    }

    #[test]
    fn candidate_file_filter_rejects_large_or_binary_paths() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("blob.bin");
        std::fs::write(&path, [0u8, 1, 2]).unwrap();
        assert!(!is_candidate_file(&path));
    }

    #[test]
    fn collect_candidate_files_skips_hidden_paths_by_default() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("visible.md"), "visible").unwrap();
        std::fs::create_dir_all(temp.path().join(".codex")).unwrap();
        std::fs::write(temp.path().join(".secret.md"), "secret").unwrap();
        std::fs::write(temp.path().join(".codex").join("notes.md"), "hidden notes").unwrap();

        let files = collect_candidate_files(temp.path(), false).unwrap();
        let paths: Vec<String> = files
            .iter()
            .map(|file| file.absolute_path.display().to_string())
            .collect();

        assert_eq!(paths.len(), 1);
        assert!(paths[0].ends_with("visible.md"));
    }

    #[test]
    fn collect_candidate_files_can_include_hidden_paths_when_opted_in() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("visible.md"), "visible").unwrap();
        std::fs::create_dir_all(temp.path().join(".codex")).unwrap();
        std::fs::write(temp.path().join(".secret.md"), "secret").unwrap();
        std::fs::write(temp.path().join(".codex").join("notes.md"), "hidden notes").unwrap();

        let files = collect_candidate_files(temp.path(), true).unwrap();
        let paths: Vec<String> = files
            .iter()
            .map(|file| file.absolute_path.display().to_string())
            .collect();

        assert_eq!(paths.len(), 3);
        assert!(paths.iter().any(|path| path.ends_with("visible.md")));
        assert!(paths.iter().any(|path| path.ends_with(".secret.md")));
        assert!(paths.iter().any(|path| path.ends_with(".codex/notes.md")));
    }

    #[test]
    fn secret_filter_catches_aws_key_assignment() {
        assert!(file_contains_secrets(
            "export AWS_SECRET_ACCESS_KEY=AKIAIOSFODNN7EXAMPLE\n"
        ));
    }

    #[test]
    fn secret_filter_catches_pem_header() {
        assert!(file_contains_secrets("-----BEGIN RSA PRIVATE KEY-----\n"));
    }

    #[test]
    fn secret_filter_catches_service_account_json() {
        assert!(file_contains_secrets(
            r#"{ "private_key": "-----BEGIN RSA PRIVATE KEY-----" }"#
        ));
    }

    #[test]
    fn secret_filter_catches_bare_password_assignment() {
        assert!(file_contains_secrets("password = hunter2\n"));
        assert!(file_contains_secrets("SECRET = abc123\n"));
    }

    #[test]
    fn secret_filter_catches_spaced_assignment_variants() {
        // TOML / .env / INI style: OPENAI_API_KEY = "sk-..."
        assert!(file_contains_secrets("OPENAI_API_KEY = sk-abc123\n"));
        assert!(file_contains_secrets("GITHUB_TOKEN = ghp_abc123\n"));
        assert!(file_contains_secrets("MY_SECRET = supersecret\n"));
        assert!(file_contains_secrets("DB_PASSWORD = hunter2\n"));
    }

    #[test]
    fn secret_filter_ignores_variable_names_without_assignment() {
        // "secret_key_field_name" in docs or code — no `=` follows the pattern
        assert!(!file_contains_secrets(
            "// See secret_key_field_name for details\n"
        ));
        // Function call: `_key` appears but is followed by `)`, not ` =` or `=`
        assert!(!file_contains_secrets("let value = get_key();\n"));
    }

    #[test]
    fn secret_filter_is_case_insensitive() {
        assert!(file_contains_secrets("GITHUB_TOKEN=ghp_abc123\n"));
        assert!(file_contains_secrets("github_token=ghp_abc123\n"));
    }
}

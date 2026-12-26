//! Bounded workspace inventory. Only hashes and file details survive each read.
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::db::schema::Database;
use crate::ingest::{
    candidate_from_bytes, has_candidate_name, include_hidden_paths, permission::MiningRoot,
    should_skip_entry, CandidateFile, MineManifest, MAX_FILE_BYTES,
};

pub(crate) struct Limits {
    pub mine_hidden: bool,
    pub max_entries: usize,
    pub max_files: usize,
    pub max_chunks: usize,
    pub max_removals: usize,
    pub max_time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            mine_hidden: include_hidden_paths(),
            max_entries: 50_000,
            max_files: 64,
            max_chunks: 128,
            max_removals: 256,
            max_time: Duration::from_secs(20),
        }
    }
}

pub(super) struct Change {
    pub path: PathBuf,
    pub content_hash: String,
    pub size: u64,
    pub mtime_ns: Option<u64>,
    modified: SystemTime,
}

#[derive(Default)]
pub(crate) struct Oversized {
    pub count: usize,
    pub samples: Vec<(String, u64)>,
}

#[derive(Default)]
pub(super) struct Scan {
    pub changed: Vec<Change>,
    pub listed: HashSet<String>,
    pub complete: bool,
    pub oversized: Oversized,
    /// Hash matched after a read. Safe to backfill without embedding again.
    pub refreshed: Vec<Change>,
}

pub(super) fn scan(
    root: &MiningRoot,
    manifest: &MineManifest,
    limits: &Limits,
    db: &Database,
) -> Scan {
    scan_with_hidden(root, manifest, limits, limits.mine_hidden, Some(db))
}

fn scan_with_hidden(
    root: &MiningRoot,
    manifest: &MineManifest,
    limits: &Limits,
    hidden: bool,
    db: Option<&Database>,
) -> Scan {
    let start = Instant::now();
    let now = SystemTime::now();
    let mut result = Scan::default();
    if !root.as_path().is_dir() || !root.contains_target(root.as_path()) {
        return result;
    }
    // Walk::next can consume arbitrarily many ignored entries. Advance one
    // raw entry at a time and apply ignore rules only after charging it.
    let mut visited = 1; // root
    if visited >= limits.max_entries || start.elapsed() >= limits.max_time {
        return result;
    }
    let global = if hidden {
        Gitignore::empty()
    } else {
        let Some(global) = global_rules(root, ignore::gitignore::gitconfig_excludes_path()) else {
            return result;
        };
        global
    };
    let mut clean = true;
    let mut rules = Vec::new();
    if !hidden {
        for parent in root
            .as_path()
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            if start.elapsed() >= limits.max_time {
                return result;
            }
            let Some(layer) = Rules::load(root, parent, hidden) else {
                return result;
            };
            rules.push(layer);
        }
    }
    let Ok(entries) = root.as_path().read_dir() else {
        return result;
    };
    let mut stack = vec![entries];
    let Some(layer) = Rules::load(root, root.as_path(), hidden) else {
        return result;
    };
    rules.push(layer);
    while visited < limits.max_entries && start.elapsed() < limits.max_time {
        let Some(entries) = stack.last_mut() else {
            result.complete = clean;
            break;
        };
        let Some(entry) = entries.next() else {
            stack.pop();
            rules.pop();
            continue;
        };
        visited += 1;
        if start.elapsed() >= limits.max_time {
            break;
        }
        let Ok(entry) = entry else {
            clean = false;
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            clean = false;
            continue;
        };
        let path = entry.path();
        if should_skip_entry(&path) || ignored(&rules, &global, &path, kind.is_dir(), hidden) {
            continue;
        }
        if kind.is_dir() {
            let Some(layer) = Rules::load(root, &path, hidden) else {
                clean = false;
                continue;
            };
            match path.read_dir() {
                Ok(entries) => {
                    rules.push(layer);
                    stack.push(entries);
                }
                Err(_) => clean = false,
            }
        } else if result.inspect(root, &path, manifest, now, db).is_err() {
            clean = false;
        }
    }
    result.changed.sort_unstable_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    result
}

// Gitignore::global discards I/O errors and anchors patterns to the process
// cwd. The worker runs in hook_state, so anchor them to the checked workspace.
fn global_rules(root: &MiningRoot, path: Option<PathBuf>) -> Option<Gitignore> {
    let Some(path) = path else {
        return Some(Gitignore::empty());
    };
    load_rules(root.as_path(), path, None)
}

fn load_rules(dir: &Path, path: PathBuf, root: Option<&MiningRoot>) -> Option<Gitignore> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(Gitignore::empty()),
        Err(_) => return None,
        Ok(_) => {}
    }
    let source = match root {
        Some(root) => rule_file(root, &path)?,
        None if path.is_file() => path,
        None => return None,
    };
    let mut builder = GitignoreBuilder::new(dir);
    if builder.add(source).is_some() {
        return None;
    }
    builder.build().ok()
}

// Match candidate_walk's standard_filters(!hidden), git_ignore(true) and
// git_exclude(true). Within each rule type the closest directory wins.
struct Rules {
    repo: bool,
    ignore: Gitignore,
    git: Gitignore,
    exclude: Gitignore,
}

impl Rules {
    // A missing optional file means no rules. If a rule source exists but
    // cannot be trusted or parsed, no descendant is safe to select.
    fn load(root: &MiningRoot, dir: &Path, hidden: bool) -> Option<Self> {
        let git = dir.join(".git");
        let git_present = match git.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(_) => return None,
            Ok(_) => true,
        };
        let repo = git_present || dir.join(".jj").try_exists().ok()?;
        let exclude_path = if !git_present {
            None
        } else if git.metadata().ok()?.is_file() {
            match git_layout(root, &git)? {
                GitLayout::Worktree(exclude) => Some(exclude),
                GitLayout::Submodule => None,
            }
        } else {
            Some(git.join("info/exclude"))
        };
        let load = |path| load_rules(dir, path, Some(root));
        let ignore = if hidden {
            Gitignore::empty()
        } else {
            load(dir.join(".ignore"))?
        };
        let exclude = match exclude_path {
            Some(path) => load(path)?,
            None => Gitignore::empty(),
        };
        Some(Self {
            repo,
            ignore,
            git: load(dir.join(".gitignore"))?,
            exclude,
        })
    }
}

// Permit normal ancestor and Git metadata files, but never a redirected
// external target, including through an intermediate directory symlink.
fn rule_file(root: &MiningRoot, path: &Path) -> Option<PathBuf> {
    let target = path.canonicalize().ok()?;
    if !target.is_file()
        || (!target.starts_with(root.as_path())
            && (path.starts_with(root.as_path()) || target != path))
    {
        return None;
    }
    Some(target)
}

enum GitLayout {
    Worktree(PathBuf),
    Submodule,
}

// A linked worktree's .git text alone cannot authorize an arbitrary path.
// Require the conventional layout, a reciprocal gitdir pointer and a
// commondir pointing at the same repository before using info/exclude.
fn git_layout(root: &MiningRoot, git: &Path) -> Option<GitLayout> {
    let line = |path: &Path| -> Option<String> {
        let mut text = String::new();
        File::open(rule_file(root, path)?)
            .ok()?
            .take(8192)
            .read_to_string(&mut text)
            .ok()?;
        Some(text.lines().next()?.to_owned())
    };
    let git_dir = git.parent()?.join(line(git)?.strip_prefix("gitdir: ")?);
    // A normal submodule has its own Git directory without a shared
    // commondir. Like the manual walker, do not load a linked exclude.
    let resolved = git_dir.canonicalize().ok()?;
    if resolved
        .ancestors()
        .skip(1)
        .any(|parent| parent.ends_with(".git/modules"))
        && resolved
            .join("commondir")
            .symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        return Some(GitLayout::Submodule);
    }
    let worktrees = git_dir.parent()?;
    let common = worktrees.parent()?;
    if !worktrees.ends_with("worktrees") || !common.ends_with(".git") || resolved != git_dir {
        return None;
    }
    let backlink = line(&git_dir.join("gitdir"))?;
    if git_dir.join(backlink).canonicalize().ok()? != git {
        return None;
    }
    let pointer = line(&git_dir.join("commondir"))?;
    if pointer != "../.." && Path::new(&pointer) != common {
        return None;
    }
    Some(GitLayout::Worktree(common.join("info/exclude")))
}

fn ignored(rules: &[Rules], global: &Gitignore, path: &Path, dir: bool, hidden: bool) -> bool {
    for layer in rules.iter().rev() {
        let matched = layer.ignore.matched(path, dir);
        if !matched.is_none() {
            return matched.is_ignore();
        }
    }
    if let Some(repo) = rules.iter().rposition(|layer| layer.repo) {
        for matcher in rules[repo..]
            .iter()
            .rev()
            .map(|r| &r.git)
            .chain(rules[repo..].iter().rev().map(|r| &r.exclude))
            .chain(std::iter::once(global))
        {
            let matched = matcher.matched(path, dir);
            if !matched.is_none() {
                return matched.is_ignore();
            }
        }
    }
    !hidden
        && path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
}

impl Scan {
    fn inspect(
        &mut self,
        root: &MiningRoot,
        path: &Path,
        manifest: &MineManifest,
        now: SystemTime,
        db: Option<&Database>,
    ) -> io::Result<()> {
        if !has_candidate_name(path) {
            return Ok(());
        }
        let key = path.display().to_string();
        let target = path.canonicalize()?;
        if !target.starts_with(root.as_path()) {
            self.listed.insert(key);
            return Ok(());
        }
        let metadata = target.metadata()?;
        let size = metadata.len();
        if !metadata.is_file() || size == 0 {
            return Ok(());
        }
        if size > MAX_FILE_BYTES {
            self.oversized.count += 1;
            if self.oversized.samples.len() < 5 {
                self.oversized.samples.push((key, size));
            }
            return Ok(());
        }
        // Only cache a timestamp old enough to be outside the filesystem's
        // rounding window. Future timestamps also require a fresh hash.
        let modified = metadata.modified()?;
        let mtime_ns = now
            .duration_since(modified)
            .ok()
            .filter(|age| *age >= Duration::from_secs(2))
            .and_then(|_| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
            .and_then(|time| u64::try_from(time.as_nanos()).ok());
        let prior = manifest.files.get(&key);
        if mtime_ns.is_some()
            && prior.is_some_and(|entry| {
                entry.verified && entry.size == Some(size) && entry.mtime_ns == mtime_ns
            })
        {
            self.listed.insert(key);
            return Ok(());
        }
        let Some(file) = read_candidate(root, path)? else {
            return Ok(());
        };
        self.listed.insert(key);
        let matches = match prior {
            Some(entry) if entry.verified => entry.content_hash == file.content_hash,
            Some(entry) => entry
                .matches(
                    db.ok_or_else(|| io::Error::other("legacy entry needs its store"))?,
                    root.as_path(),
                    &file,
                )
                .map_err(io::Error::other)?,
            None => false,
        };
        let change = Change {
            path: file.absolute_path,
            content_hash: file.content_hash,
            size,
            mtime_ns,
            modified,
        };
        if matches {
            self.refreshed.push(change);
        } else {
            self.changed.push(change);
        }
        Ok(())
    }
}

/// Resolve again for each read, including after the inventory is finished.
pub(super) fn read_candidate(root: &MiningRoot, path: &Path) -> io::Result<Option<CandidateFile>> {
    let target = path.canonicalize()?;
    if !target.starts_with(root.as_path()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "outside mining root",
        ));
    }
    if !target.metadata()?.is_file() {
        return Err(io::Error::other("candidate is no longer a file"));
    }
    let mut bytes = Vec::new();
    File::open(target)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::other("candidate grew during scan"));
    }
    Ok(candidate_from_bytes(path, bytes))
}
#[cfg(test)]
mod tests {
    use crate::ingest::{load_manifest, save_manifest};
    use std::fs;

    #[test]
    fn manual_manifest_roundtrip_preserves_optional_fingerprints() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("manifest.json");
        fs::write(
            &path,
            r#"{"version":1,"root":"","files":{
            "old":{"content_hash":"a","chunk_count":1,"updated_at":""},
            "new":{"content_hash":"b","chunk_count":1,"updated_at":"","size":8,"mtime_ns":123}
        }}"#,
        )
        .unwrap();
        let manifest = load_manifest(&path, tmp.path()).unwrap();
        save_manifest(&path, &manifest).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved["files"]["new"]["size"], 8);
        assert_eq!(saved["files"]["new"]["mtime_ns"], 123);
        assert!(saved["files"]["old"].get("size").is_none());
    }
    use super::*;

    fn scan(root: &MiningRoot, manifest: &MineManifest, limits: &Limits) -> Scan {
        scan_with_hidden(root, manifest, limits, limits.mine_hidden)
    }

    fn scan_with_hidden(
        root: &MiningRoot,
        manifest: &MineManifest,
        limits: &Limits,
        hidden: bool,
    ) -> Scan {
        super::scan_with_hidden(root, manifest, limits, hidden, None)
    }
    use crate::ingest::{collect_candidate_files, MineManifestEntry};

    fn fixture() -> (tempfile::TempDir, MiningRoot) {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir(&ws).unwrap();
        let state = tmp.path().join("state");
        fs::create_dir(&state).unwrap();
        let root = MiningRoot::check(&ws, tmp.path(), &state).unwrap();
        (tmp, root)
    }

    #[test]
    fn limits_and_missing_root_prohibit_removal() {
        let (_tmp, root) = fixture();
        fs::write(root.as_path().join("text.md"), "text").unwrap();
        let run = |limits| scan(&root, &MineManifest::default(), &limits);
        assert!(run(Limits::default()).complete);
        for limits in [
            Limits {
                max_entries: 1,
                ..Default::default()
            },
            Limits {
                max_time: Duration::ZERO,
                ..Default::default()
            },
        ] {
            let result = run(limits);
            assert!(!result.complete);
            assert!(result.listed.is_empty());
        }
        fs::remove_dir_all(root.as_path()).unwrap();
        assert!(!run(Limits::default()).complete);
    }

    #[test]
    fn ignored_entries_consume_the_walk_budget() {
        let (_tmp, root) = fixture();
        fs::write(root.as_path().join(".ignore"), "*.rs\n").unwrap();
        for i in 0..8 {
            fs::write(root.as_path().join(format!("{i}.rs")), "ignored").unwrap();
        }
        let run = |max_entries| {
            scan_with_hidden(
                &root,
                &MineManifest::default(),
                &Limits {
                    max_entries,
                    ..Limits::default()
                },
                false,
            )
        };
        let whole = run(20);
        assert!(whole.complete);
        assert!(whole.listed.is_empty());
        assert!(!run(4).complete);
    }

    #[test]
    fn anchored_global_rules_use_workspace_even_when_worker_runs_elsewhere() {
        let (tmp, root) = fixture();
        let dir = root.as_path();
        assert!(!std::env::current_dir().unwrap().starts_with(dir));
        fs::create_dir(dir.join(".git")).unwrap();
        let path = tmp.path().join("global-ignore");
        fs::write(&path, "/private.md\n").unwrap();
        let global = global_rules(&root, Some(path)).unwrap();
        let rules = [Rules::load(&root, dir, false).unwrap()];
        let excluded = |name: &str| ignored(&rules, &global, &dir.join(name), false, false);
        assert!(excluded("private.md"));
        assert!(!excluded("nested/private.md"));
    }

    #[cfg(unix)]
    #[test]
    fn missing_global_rules_are_optional_but_broken_links_are_not() {
        let (tmp, root) = fixture();
        let rules = tmp.path().join("ignore");
        assert!(global_rules(&root, Some(rules.clone())).is_some());
        std::os::unix::fs::symlink(tmp.path().join("missing"), &rules).unwrap();
        assert!(global_rules(&root, Some(rules)).is_none());
    }

    #[test]
    fn unreadable_nested_rules_skip_only_the_affected_tree() {
        let (_tmp, root) = fixture();
        let dir = root.as_path();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::create_dir_all(dir.join("private/nested")).unwrap();
        fs::write(dir.join("private/nested/data.md"), "private").unwrap();
        fs::write(dir.join("private/.gitignore"), [0xff]).unwrap();
        let sibling = dir.join("public.md");
        fs::write(&sibling, "public").unwrap();
        let result = scan_with_hidden(&root, &MineManifest::default(), &Limits::default(), false);
        assert!(!result.complete);
        assert_eq!(
            result.listed,
            HashSet::from([sibling.display().to_string()])
        );
        assert_eq!(result.changed.len(), 1);
        assert_eq!(result.changed[0].path, sibling);
    }

    #[cfg(unix)]
    #[test]
    fn outside_ignore_link_blocks_workspace_scan() {
        let (tmp, root) = fixture();
        let outside = tmp.path().join("rules");
        fs::write(&outside, "*.rs\n").unwrap();
        std::os::unix::fs::symlink(outside, root.as_path().join(".ignore")).unwrap();
        fs::write(root.as_path().join("lib.rs"), "test").unwrap();
        let result = scan_with_hidden(&root, &MineManifest::default(), &Limits::default(), false);
        assert!(result.changed.is_empty());
        assert!(!result.complete);
    }

    #[cfg(unix)]
    #[test]
    fn linked_worktree_requires_real_git_metadata_and_no_external_redirects() {
        use std::os::unix::fs::symlink;
        let (tmp, root) = fixture();
        let dir = root.as_path();
        let common = tmp.path().canonicalize().unwrap().join("main/.git");
        let link = common.join("worktrees/ws");
        fs::create_dir_all(&link).unwrap();
        fs::create_dir_all(common.join("info")).unwrap();
        let git = dir.join(".git");
        let commondir = link.join("commondir");
        let exclude = common.join("info/exclude");
        fs::write(&git, format!("gitdir: {}\n", link.display())).unwrap();
        fs::write(link.join("gitdir"), format!("{}\n", git.display())).unwrap();
        fs::write(&commondir, "../..\n").unwrap();
        fs::write(&exclude, "*.rs\n").unwrap();
        fs::write(dir.join("lib.rs"), "source").unwrap();
        let run = || scan_with_hidden(&root, &MineManifest::default(), &Limits::default(), false);
        let valid = run();
        assert!(valid.complete);
        assert!(valid.listed.is_empty());
        let blocked = || {
            let result = run();
            assert!(!result.complete);
            assert!(result.changed.is_empty());
        };
        for path in [&commondir, &exclude] {
            let redirected = tmp.path().join("outside");
            fs::rename(path, &redirected).unwrap();
            symlink(&redirected, path).unwrap();
            blocked();
            fs::remove_file(path).unwrap();
            fs::rename(&redirected, path).unwrap();
        }
        fs::write(link.join("gitdir"), "/other\n").unwrap();
        blocked();
        fs::write(&git, format!("gitdir: {}\n", tmp.path().display())).unwrap();
        fs::write(tmp.path().join("commondir"), common.display().to_string()).unwrap();
        blocked();
    }

    #[test]
    fn submodule_without_commondir_keeps_parent_scan_complete() {
        let (_tmp, root) = fixture();
        let dir = root.as_path();
        fs::create_dir_all(dir.join(".git/modules/libs/child")).unwrap();
        let child = dir.join("libs/child");
        fs::create_dir_all(&child).unwrap();
        fs::write(
            child.join(".git"),
            "gitdir: ../../.git/modules/libs/child\n",
        )
        .unwrap();
        fs::write(child.join("lib.rs"), "source").unwrap();
        fs::write(child.join(".gitignore"), "skip.rs\n").unwrap();
        fs::write(child.join("skip.rs"), "ignored").unwrap();
        fs::write(dir.join("README"), "read me").unwrap();
        let result = scan_with_hidden(&root, &MineManifest::default(), &Limits::default(), false);
        assert!(result.complete);
        assert_eq!(
            result.listed,
            HashSet::from([
                child.join("lib.rs").display().to_string(),
                dir.join("README").display().to_string()
            ])
        );
    }

    #[test]
    fn nested_ignore_rules_match_manual_walk() {
        let (tmp, root) = fixture();
        let dir = root.as_path();
        fs::create_dir_all(dir.join(".git/info")).unwrap();
        fs::create_dir(dir.join("src")).unwrap();
        fs::write(tmp.path().join(".ignore"), "parent.md\n").unwrap();
        fs::write(dir.join(".git/info/exclude"), "/src/excluded.md\n").unwrap();
        fs::write(dir.join(".gitignore"), "*.rs\n!.shown.md\n").unwrap();
        fs::write(dir.join("src/.gitignore"), "!keep.rs\n").unwrap();
        fs::write(dir.join(".ignore"), "!allow.rs\n").unwrap();
        for path in [
            "src/excluded.md",
            "src/keep.rs",
            "src/skip.rs",
            "allow.rs",
            "parent.md",
            ".shown.md",
        ] {
            fs::write(dir.join(path), "contents").unwrap();
        }
        for hidden in [false, true] {
            let expected: HashSet<_> = collect_candidate_files(dir, hidden)
                .unwrap()
                .into_iter()
                .map(|f| f.absolute_path.display().to_string())
                .collect();
            let result =
                scan_with_hidden(&root, &MineManifest::default(), &Limits::default(), hidden);
            assert!(result.complete);
            assert_eq!(result.listed, expected);
        }
    }

    #[test]
    fn candidate_parity_and_oversized_samples() {
        let (_tmp, root) = fixture();
        let dir = root.as_path();
        for name in [".git", "node_modules", "src"] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        for name in [
            "node_modules/test.rs",
            "src/lib.rs",
            "README",
            ".hidden.md",
            "exclude.md",
            "wrong.csv",
        ] {
            fs::write(dir.join(name), "hello").unwrap();
        }
        fs::write(dir.join(".gitignore"), "exclude.md\n").unwrap();
        fs::write(dir.join("binary.rs"), [0, 1]).unwrap();
        fs::write(dir.join("invalid.rs"), [255]).unwrap();
        fs::write(dir.join("empty.rs"), " ").unwrap();
        for i in 0..7 {
            fs::File::create(dir.join(format!("{i}.rs")))
                .unwrap()
                .set_len(MAX_FILE_BYTES + 1)
                .unwrap();
        }
        for hidden in [false, true] {
            let expected: HashSet<_> = collect_candidate_files(dir, hidden)
                .unwrap()
                .into_iter()
                .map(|f| f.absolute_path.display().to_string())
                .collect();
            let result =
                scan_with_hidden(&root, &MineManifest::default(), &Limits::default(), hidden);
            assert!(result.complete);
            assert_eq!(result.listed, expected);
            assert_eq!(result.changed.len(), expected.len());
            assert_eq!(result.oversized.count, 7);
            assert_eq!(result.oversized.samples.len(), 5);
            assert!(result
                .oversized
                .samples
                .iter()
                .all(|(path, size)| path.ends_with(".rs") && *size == MAX_FILE_BYTES + 1));
        }
    }

    #[cfg(unix)]
    #[test]
    fn outside_link_preserves_rows_and_broken_link_blocks_deletion() {
        use std::os::unix::fs::symlink;
        let (tmp, root) = fixture();
        let outside = tmp.path().join("outside");
        fs::write(&outside, "private").unwrap();
        let link = root.as_path().join("link.md");
        symlink(&outside, &link).unwrap();
        let run = || scan(&root, &MineManifest::default(), &Limits::default());
        let result = run();
        assert!(result.complete);
        assert!(result.changed.is_empty());
        assert!(result.listed.contains(&link.display().to_string()));
        assert!(read_candidate(&root, &link).is_err());
        fs::remove_file(outside).unwrap();
        assert!(!run().complete);
    }

    #[test]
    fn stable_metadata_skips_read_and_recent_same_size_edits_are_rechecked() {
        let (_tmp, root) = fixture();
        let path = root.as_path().join("file.md");
        let key = path.display().to_string();
        let old = SystemTime::now() - Duration::from_secs(60);
        let write = |data, mtime| {
            fs::write(&path, data).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        };
        let mut manifest = MineManifest::default();
        let run = |manifest: &MineManifest| scan(&root, manifest, &Limits::default());
        write("aaa", old);
        let change = run(&manifest).changed.pop().unwrap();
        assert!(change.mtime_ns.is_some());
        manifest.files.insert(
            key.clone(),
            MineManifestEntry {
                verified: true,
                content_hash: change.content_hash,
                chunk_count: 1,
                updated_at: String::new(),
                size: None,
                mtime_ns: None,
            },
        );
        let refresh = run(&manifest).refreshed.pop().unwrap();
        let entry = manifest.files.get_mut(&key).unwrap();
        entry.size = Some(refresh.size);
        entry.mtime_ns = refresh.mtime_ns;
        write("bbb", old);
        assert!(run(&manifest).changed.is_empty());
        let recent = SystemTime::now();
        write("bbb", recent);
        let change = run(&manifest).changed.pop().unwrap();
        assert!(change.mtime_ns.is_none());
        let entry = manifest.files.get_mut(&key).unwrap();
        entry.content_hash = change.content_hash;
        entry.mtime_ns = change.mtime_ns;
        write("ccc", recent);
        assert_eq!(run(&manifest).changed.len(), 1);
    }
}

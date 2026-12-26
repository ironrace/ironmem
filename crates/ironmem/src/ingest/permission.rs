//! Permission and workspace boundaries for background hook mining.

use std::path::{Path, PathBuf};

use crate::config::McpAccessMode;
use crate::error::MemoryError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookMining {
    Off,
    Background,
    InHook,
}

/// An explicit mode always wins, even when background mining is enabled.
pub fn hook_mining(mode: Option<&str>, mining: Option<&str>) -> Result<HookMining, MemoryError> {
    match mode.map(McpAccessMode::parse).transpose()? {
        Some(McpAccessMode::Trusted) => Ok(HookMining::InHook),
        Some(McpAccessMode::ReadOnly | McpAccessMode::Restricted) => Ok(HookMining::Off),
        None => match mining
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "1" | "true" | "yes" => Ok(HookMining::Background),
            _ => Ok(HookMining::Off),
        },
    }
}

pub fn hook_mining_from_env() -> Result<HookMining, MemoryError> {
    let mode = match std::env::var("IRONMEM_MCP_MODE") {
        Ok(mode) => Some(mode),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => return Ok(HookMining::Off),
    };
    let mining = std::env::var("IRONMEM_HOOK_MINING").ok();
    hook_mining(mode.as_deref(), mining.as_deref())
}

/// A canonical workspace approved for background mining.
#[derive(Debug)]
pub struct MiningRoot(PathBuf);

impl MiningRoot {
    /// Check after Config::ensure_dirs has created the state directory.
    pub fn check(root: &Path, home: &Path, state_dir: &Path) -> Result<Self, MemoryError> {
        if !root.is_absolute() {
            return Err(MemoryError::Validation(
                "Mining requires an absolute path".into(),
            ));
        }
        let root = root.canonicalize()?;
        // hook_state is always inside ~/.ironrace-memory, wherever the database
        // is. Resolve the parent independently in case hook_state is a symlink.
        let in_data_dir = state_dir.ends_with("hook_state")
            && root.starts_with(state_dir.with_file_name("").canonicalize()?);
        if !root.is_dir() {
            return Err(MemoryError::Validation(
                "Mining root is not a directory".into(),
            ));
        }
        let home = home.canonicalize()?;
        if home.starts_with(&root) {
            return Err(MemoryError::Validation(
                "Cannot mine the home directory or its ancestors".into(),
            ));
        }
        if blocked_system_path(&root) {
            return Err(MemoryError::Validation(
                "Cannot mine a protected system directory".into(),
            ));
        }
        if in_data_dir || root.starts_with(state_dir.canonicalize()?) {
            return Err(MemoryError::Validation(
                "Cannot mine inside the ironmem data directory".into(),
            ));
        }
        if hidden_home_folder(&root, &home) {
            return Err(MemoryError::Validation(
                "Cannot mine a hidden folder in the home directory, except a git repository inside it"
                    .into(),
            ));
        }
        Ok(Self(root))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn contains_target(&self, path: &Path) -> bool {
        path.canonicalize()
            .is_ok_and(|target| target.starts_with(&self.0))
    }
}

/// Folders such as ~/.ssh, ~/.config and ~/.claude hold credentials and
/// transcripts. Tools also keep checkouts there (~/.codex/worktrees), so a
/// repository strictly below the hidden folder is still a workspace.
fn hidden_home_folder(root: &Path, home: &Path) -> bool {
    let Some(first) = root
        .strip_prefix(home)
        .ok()
        .and_then(|path| path.components().next())
    else {
        return false;
    };
    let top = home.join(first);
    first.as_os_str().as_encoded_bytes().starts_with(b".")
        && !root
            .ancestors()
            .take_while(|dir| *dir != top)
            .any(|dir| dir.join(".git").exists())
}

fn blocked_system_path(path: &Path) -> bool {
    super::BLOCKED_SYSTEM_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
        || path.starts_with("/System")
        || path == Path::new("/private")
        || path.starts_with("/private/etc")
        || (path.starts_with("/private/var") && !path.starts_with("/private/var/folders"))
}

#[cfg(test)]
mod tests {
    use crate::ingest::permission::*;

    #[test]
    fn explicit_mode_takes_precedence_over_opt_in() {
        use crate::ingest::permission::HookMining::{Background, InHook, Off};

        for (mode, mining, expected) in [
            (Some("trusted"), None, InHook),
            (Some(" TRUSTED "), Some("0"), InHook),
            (Some("trusted"), Some("yes"), InHook),
            (Some("read-only"), Some("1"), Off),
            (Some(" ReadOnly "), Some("yes"), Off),
            (Some("restricted"), Some("true"), Off),
            (None, Some("1"), Background),
            (None, Some(" TRUE "), Background),
            (None, Some("Yes"), Background),
            (None, None, Off),
            (None, Some("on"), Off),
            (None, Some(""), Off),
        ] {
            assert_eq!(
                hook_mining(mode, mining).unwrap(),
                expected,
                "{mode:?} {mining:?}"
            );
        }
        for invalid in ["", "bogus"] {
            assert!(matches!(
                hook_mining(Some(invalid), Some("1")),
                Err(MemoryError::Config(_))
            ));
        }
    }

    #[test]
    fn root_must_be_an_absolute_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = home.join(".ironrace-memory");
        let state = data.join("hook_state");
        let project = home.join("work");
        let file = project.join("README.md");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir(&project).unwrap();
        std::fs::write(&file, "hello").unwrap();

        for path in [
            Path::new("."),
            &home.join("missing"),
            &file,
            &home,
            temp.path(),
            &data,
            &state,
        ] {
            assert!(MiningRoot::check(path, &home, &state).is_err(), "{path:?}");
        }
        let root = MiningRoot::check(&project, &home, &state).unwrap();
        assert_eq!(root.as_path(), project.canonicalize().unwrap());
    }

    #[test]
    fn hidden_home_folders_are_refused_except_repositories_inside_them() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let state = home.join(".ironrace-memory/hook_state");
        std::fs::create_dir_all(&state).unwrap();
        for (path, git, allowed) in [
            (".ssh", None, false),
            (".config/app", None, false),
            // A repository of dotfiles is still the hidden folder itself.
            (".claude", Some(".claude/.git"), false),
            (".claude/projects", None, false),
            (".codex/worktrees/a", Some(".codex/worktrees/a/.git"), true),
            (".codex/worktrees/a/src", None, true),
            (".codex/worktrees", None, false),
            ("work/.hidden", None, true),
        ] {
            let dir = home.join(path);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(git) = git {
                std::fs::create_dir_all(home.join(git)).unwrap();
            }
            let root = MiningRoot::check(&dir, home, &state);
            assert_eq!(root.is_ok(), allowed, "{path}: {root:?}");
        }
        let error = MiningRoot::check(&state, home, &state).unwrap_err();
        assert!(error.to_string().contains("data directory"), "{error}");
    }

    #[test]
    fn system_paths_are_component_aware() {
        for prefix in super::super::BLOCKED_SYSTEM_PREFIXES
            .iter()
            .copied()
            .chain(["/private/etc", "/private/var", "/System"])
        {
            assert!(blocked_system_path(Path::new(prefix)));
            assert!(blocked_system_path(&Path::new(prefix).join("subdir")));
        }
        assert!(blocked_system_path(Path::new("/private")));
        assert!(!blocked_system_path(Path::new("/private/tmp/work")));
        assert!(blocked_system_path(Path::new("/private/var/folders-other")));
        assert!(!blocked_system_path(Path::new(
            "/private/var/folders/xy/tmp"
        )));
        assert!(!blocked_system_path(Path::new("/variable")));
    }

    #[cfg(unix)]
    #[test]
    fn roots_and_targets_are_checked_after_resolving_links() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let state = home.join(".ironrace-memory/hook_state");
        let project = home.join("work");
        let sibling = home.join("work-other");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        symlink(home, project.join("home")).unwrap();
        assert!(MiningRoot::check(&project.join("home"), home, &state).is_err());
        let root = MiningRoot::check(&project, home, &state).unwrap();
        std::fs::write(project.join("inside"), "yes").unwrap();
        std::fs::write(sibling.join("outside"), "no").unwrap();
        symlink("inside", project.join("internal")).unwrap();
        symlink(sibling.join("outside"), project.join("external")).unwrap();
        symlink("external", project.join("chain")).unwrap();
        assert!(root.contains_target(&project.join("internal")));
        assert!(!root.contains_target(&project.join("external")));
        assert!(!root.contains_target(&project.join("chain")));
        assert!(!root.contains_target(&project.join("missing")));
    }
}

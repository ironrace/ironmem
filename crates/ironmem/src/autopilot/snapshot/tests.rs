use super::*;
use crate::autopilot::gh::GhOutput;
use crate::autopilot::review::RiskClass;
use crate::error::MemoryError;
use tempfile::TempDir;

struct Views {
    base: String,
    head: String,
    branch: String,
    body: String,
    calls: usize,
}
impl GhRunner for Views {
    fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError> {
        self.calls += 1;
        let json = match args[0].as_str() {
            "pr" => {
                serde_json::json!({"baseRefOid":self.base,"baseRefName":self.branch,"headRefOid":self.head})
            }
            "issue" => serde_json::json!({"title":"Fix typo","body":self.body}),
            _ => panic!("unexpected call"),
        };
        Ok(GhOutput {
            stdout: json.to_string(),
            stderr: String::new(),
            success: true,
            code: Some(0),
        })
    }
}
fn run(dir: &Path, args: &[&str]) -> String {
    git(dir, args).unwrap().trim().into()
}
fn commit(dir: &Path) -> String {
    run(dir, &["add", "-A"]);
    run(
        dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "test",
        ],
    );
    run(dir, &["rev-parse", "HEAD"])
}
fn fixture() -> (TempDir, Views) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    run(dir, &["init", "--template=", "-b", "main"]);
    fs::write(dir.join("README.md"), "Before\n").unwrap();
    let base = commit(dir);
    fs::write(dir.join("README.md"), "After\n").unwrap();
    let head = commit(dir);
    (
        tmp,
        Views {
            base,
            head,
            branch: "main".into(),
            body: String::new(),
            calls: 0,
        },
    )
}
fn resolve(dir: &Path, views: &mut Views) -> Result<Snapshot, Incomplete> {
    Snapshot::resolve(views, dir, &IssueRef::new("org/repo", 1), 2, Tier::Standard)
}
#[test]
fn pin_identity_and_raise_only() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    let first = resolve(dir, &mut views).unwrap();
    assert_eq!(views.calls, 2);
    assert_eq!(first.key().merge_base, views.base);
    assert_eq!(first.selection().tier, Tier::Standard);
    views.branch = "release".into();
    let retargeted = resolve(dir, &mut views).unwrap();
    assert_ne!(first.key(), retargeted.key());
    views.body = "Audit permissions".into();
    let raised = resolve(dir, &mut views).unwrap();
    assert_ne!(retargeted.key(), raised.key());
    assert_eq!(raised.selection().tier, Tier::Deep);
    let mut selection = first.selection().clone();
    selection.reviewer_risk(RiskClass::Logic);
    assert_eq!(selection.tier, Tier::Thorough);
    selection.reviewer_risk(RiskClass::Security);
    selection.reviewer_risk(RiskClass::Documentation);
    assert_eq!(selection.tier, Tier::Deep);
    assert_eq!(selection.triggers.len(), 4);
}

#[test]
fn full_diff_includes_prior_sensitive_commit_and_old_rename_path() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(dir.join("billing.rs"), "x\n").unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier,
        Tier::Deep
    );
    fs::write(dir.join("README.md"), "new\n").unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier,
        Tier::Deep
    );
    views.base = views.head;
    fs::rename(dir.join("billing.rs"), dir.join("innocent\nname.rs")).unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    assert_eq!(s.selection().tier, Tier::Deep);
    assert!(s
        .selection()
        .triggers
        .iter()
        .any(|t| t.paths == ["billing.rs", "innocent\nname.rs"]));
}

#[test]
fn private_checkout_ignores_stale_branch_and_drops_on_error() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    run(dir, &["switch", "-c", "stale", &views.base]);
    fs::write(dir.join("README.md"), "dirty").unwrap();
    let refs = run(dir, &["show-ref"]);
    let s = resolve(dir, &mut views).unwrap();
    let mut path = PathBuf::new();
    let result = (|| -> Result<(), Incomplete> {
        let copy = s.checkout()?;
        path = copy.path().to_owned();
        assert_eq!(run(&path, &["rev-parse", "HEAD"]), views.head);
        assert_eq!(run(&path, &["branch", "--show-current"]), "");
        assert_eq!(run(&path, &["remote"]), "");
        assert_eq!(
            run(&path, &["config", "--local", "core.hooksPath"]),
            "/dev/null"
        );
        fs::write(path.join("README.md"), "changed")?;
        commit(&path);
        let second = s.checkout()?;
        assert_eq!(
            fs::read_to_string(second.path().join("README.md"))?,
            "After\n"
        );
        Err(Incomplete::Input("test"))
    })();
    assert!(matches!(result, Err(Incomplete::Input("test"))));
    assert!(!path.exists());
    assert_eq!(run(dir, &["show-ref"]), refs);
    assert_eq!(run(dir, &["branch", "--show-current"]), "stale");
    assert_eq!(fs::read_to_string(dir.join("README.md")).unwrap(), "dirty");
}

#[test]
fn fail_closed_before_review() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    views.head = views.base.clone();
    assert!(matches!(
        resolve(dir, &mut views),
        Err(Incomplete::EmptyDiff)
    ));
    views.head = "a".repeat(40);
    assert!(matches!(resolve(dir, &mut views), Err(Incomplete::Git(_))));
    views.head = "HEAD".into();
    assert!(matches!(
        resolve(dir, &mut views),
        Err(Incomplete::Input(_))
    ));
    assert!(matches!(parse("broken"), Err(Incomplete::Diff)));
}

#[test]
fn thresholds_and_paths() {
    use Tier::*;
    let change = |name: &str, lines: usize| Change {
        paths: vec![name.into()],
        added: vec!["text".into(); lines],
        new_file: true,
        ..Default::default()
    };
    let classify = |c: Change| tier::select(&[c], "", Standard).tier;
    for (lines, expected) in [(50, Standard), (51, Thorough), (500, Thorough), (501, Deep)] {
        assert_eq!(classify(change("README.md", lines)), expected);
    }
    for (count, expected) in [(1, Standard), (2, Thorough), (20, Thorough), (21, Deep)] {
        let changes: Vec<_> = (0..count).map(|i| change(&format!("{i}.md"), 1)).collect();
        assert_eq!(tier::select(&changes, "", Standard).tier, expected);
    }
    for path in [
        "AGENTS.md",
        "src/main.rs",
        "Cargo.toml",
        "Cargo.lock",
        "CLAUDE.md",
    ] {
        assert_eq!(classify(change(path, 1)), Thorough);
    }
    for path in ["tests/login.rs", "tests/access-control.js", "src/PII.rs"] {
        assert_eq!(classify(change(path, 1)), Deep);
    }
    assert_eq!(classify(change("tests/pnpm-lock.yaml", 1)), Thorough);
    let mut renamed = change("tests/test_x.py", 0);
    renamed.paths.push("tests/helpers.py".into());
    renamed.exact_rename = true;
    renamed.new_file = false;
    assert_eq!(classify(renamed), Thorough);
    let mut disabled = change("tests/foo.rs", 1);
    disabled.added = vec!["#[cfg(any())]".into()];
    disabled.new_file = false;
    assert_eq!(classify(disabled), Thorough);
    let mut c = change("tests/foo.rs", 1);
    assert_eq!(classify(change("tests/foo.rs", 1)), Standard);
    c.removed.push("assert!(ok);".into());
    assert_eq!(classify(c), Thorough);
    assert_eq!(tier::select(&[change("README.md", 1)], "", Deep).tier, Deep);
}

#[test]
fn git_decodes_binary_mode_and_removed_lines() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    for (content, tier) in [
        ("a\0b", Tier::Deep),
        ("password\n", Tier::Deep),
        ("ordinary\n", Tier::Deep),
    ] {
        views.base = views.head;
        fs::write(dir.join("README.md"), content).unwrap();
        views.head = commit(dir);
        assert_eq!(resolve(dir, &mut views).unwrap().selection().tier, tier);
    }
    views.base = views.head;
    run(dir, &["update-index", "--chmod=+x", "README.md"]);
    run(
        dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "mode",
        ],
    );
    views.head = run(dir, &["rev-parse", "HEAD"]);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier,
        Tier::Thorough
    );
}

#[test]
fn stale_attributes_cannot_hide_sensitive_lines_or_change_tier() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(dir.join(".gitattributes"), "*.md -diff\n").unwrap();
    let s = resolve(dir, &mut views).unwrap();
    assert_eq!(s.selection().tier, Tier::Standard);
    fs::write(dir.join("README.md"), "billing\n").unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    assert!(s
        .selection()
        .triggers
        .iter()
        .any(|t| t.rule == "sensitive changed lines"));
}

#[test]
fn submodule_and_symlink_modes_preclude_standard() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    views.base = views.head;
    run(
        dir,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &views.base,
            "vendor.md",
        ],
    );
    run(
        dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "submodule",
        ],
    );
    views.head = run(dir, &["rev-parse", "HEAD"]);
    let s = resolve(dir, &mut views).unwrap();
    assert_eq!(s.selection().tier, Tier::Thorough);
    assert!(s
        .selection()
        .triggers
        .iter()
        .any(|t| t.rule == "nonregular mode"));
    let raw=":000000 120000 0000000 abcdef0 A\0link.md\0\0diff --git a/link.md b/link.md\nnew file mode 120000\n";
    assert_eq!(
        tier::select(&parse(raw).unwrap(), "", Tier::Standard).tier,
        Tier::Thorough
    );
}

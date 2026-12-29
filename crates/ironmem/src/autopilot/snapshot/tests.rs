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
    state: &'static str,
    calls: usize,
}
impl GhRunner for Views {
    fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError> {
        self.calls += 1;
        assert_eq!(&args[..2], ["api", "graphql"]);
        assert!(args[3].contains("baseRef { target { oid } }"));
        assert!(args[3].contains("state"));
        let json = serde_json::json!({"data":{"repository":{"pullRequest":{"state":self.state,"baseRefOid":"stale","baseRef":if self.base == "deleted" { serde_json::Value::Null } else { serde_json::json!({"target":{"oid":self.base}}) },"baseRefName":self.branch,"headRefOid":self.head},"issue":{"title":"Fix typo","body":self.body}}}});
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
            state: "OPEN",
            calls: 0,
        },
    )
}
fn resolve(dir: &Path, views: &mut Views) -> Result<Snapshot, Incomplete> {
    Snapshot::resolve(views, dir, &IssueRef::new("org/repo", 1), 2, Tier::Standard)
}
#[test]
fn only_a_tip_change_on_the_same_branch_and_head_is_a_base_retry() {
    let (tmp, mut views) = fixture();
    let snapshot = resolve(tmp.path(), &mut views).unwrap();
    let issue = IssueRef::new("org/repo", 1);
    assert!(snapshot.live(&mut views, &issue).unwrap() != Live::BaseMoved);
    views.base = "f".repeat(40);
    assert!(snapshot.live(&mut views, &issue).unwrap() == Live::BaseMoved);
    views.body = "new requirements".into();
    assert!(snapshot.live(&mut views, &issue).unwrap() != Live::BaseMoved);
    views.body.clear();
    views.branch = "release".into();
    assert!(snapshot.live(&mut views, &issue).unwrap() != Live::BaseMoved);
    views.branch = "main".into();
    views.head = "a".repeat(40);
    assert!(snapshot.live(&mut views, &issue).unwrap() != Live::BaseMoved);
    views.base.clear();
    assert!(snapshot.live(&mut views, &issue).is_err());
    views.base = "deleted".into();
    assert!(snapshot.live(&mut views, &issue).is_err());
    for terminal in ["MERGED", "CLOSED"] {
        views.state = terminal;
        assert!(snapshot.live(&mut views, &issue).unwrap() != Live::BaseMoved);
    }
    views.state = "UNKNOWN";
    assert!(snapshot.live(&mut views, &issue).is_err());
}

#[test]
fn pin_identity_and_raise_only() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    let first = resolve(dir, &mut views).unwrap();
    assert_eq!(views.calls, 1);
    assert_eq!(first.key().merge_base, views.base);
    assert_eq!(first.selection().tier(), Tier::Standard);
    views.branch = "release".into();
    let retargeted = resolve(dir, &mut views).unwrap();
    assert_ne!(first.key(), retargeted.key());
    views.body = "Audit permissions".into();
    let raised = resolve(dir, &mut views).unwrap();
    assert_ne!(retargeted.key(), raised.key());
    assert_eq!(raised.selection().tier(), Tier::Deep);
    let mut selection = first.selection().clone();
    selection.reviewer_risk(RiskClass::Logic);
    assert_eq!(selection.tier(), Tier::Thorough);
    selection.reviewer_risk(RiskClass::Security);
    selection.reviewer_risk(RiskClass::Documentation);
    assert_eq!(selection.tier(), Tier::Deep);
    assert_eq!(selection.triggers().len(), 4);
}

#[test]
fn full_diff_includes_prior_sensitive_commit_and_old_rename_path() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(dir.join("billing.rs"), "x\n").unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Deep
    );
    fs::write(dir.join("README.md"), "new\n").unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Deep
    );
    views.base = views.head;
    fs::rename(dir.join("billing.rs"), dir.join("innocent\nname.rs")).unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    assert_eq!(s.selection().tier(), Tier::Deep);
    assert!(s
        .selection()
        .triggers()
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
    let classify = |c: Change| tier::select(&[c], "", Standard).tier();
    for (lines, expected) in [(50, Standard), (51, Thorough), (500, Thorough), (501, Deep)] {
        assert_eq!(classify(change("README.md", lines)), expected);
    }
    for (count, expected) in [(1, Standard), (2, Thorough), (20, Thorough), (21, Deep)] {
        let changes: Vec<_> = (0..count).map(|i| change(&format!("{i}.md"), 1)).collect();
        assert_eq!(tier::select(&changes, "", Standard).tier(), expected);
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
    assert_eq!(
        tier::select(&[change("README.md", 1)], "", Deep).tier(),
        Deep
    );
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
        assert_eq!(resolve(dir, &mut views).unwrap().selection().tier(), tier);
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
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Thorough
    );
}

#[test]
fn stale_attributes_cannot_hide_sensitive_lines_or_change_tier() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(dir.join(".gitattributes"), "*.md -diff\n").unwrap();
    let s = resolve(dir, &mut views).unwrap();
    assert_eq!(s.selection().tier(), Tier::Standard);
    fs::write(dir.join("README.md"), "billing\n").unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    assert!(s
        .selection()
        .triggers()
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
    assert_eq!(s.selection().tier(), Tier::Thorough);
    assert!(s
        .selection()
        .triggers()
        .iter()
        .any(|t| t.rule == "nonregular mode"));
    let raw=":000000 120000 0000000 abcdef0 A\0link.md\0\0diff --git a/link.md b/link.md\nnew file mode 120000\n";
    assert_eq!(
        tier::select(&parse(raw).unwrap(), "", Tier::Standard).tier(),
        Tier::Thorough
    );
}

#[test]
fn identical_content_does_not_prove_a_runtime_rename_is_mechanical() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(dir.join("example.txt"), "fn main() {}\n").unwrap();
    views.base = commit(dir);
    fs::rename(dir.join("example.txt"), dir.join("build.rs")).unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Thorough
    );
}

#[test]
fn branch_advance_invalidates_evidence_even_without_retarget_or_push() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    let initial = resolve(dir, &mut views).unwrap();
    run(dir, &["switch", "-c", "advanced", &views.base]);
    fs::write(dir.join("other"), "other").unwrap();
    views.base = commit(dir);
    let advanced = resolve(dir, &mut views).unwrap();
    assert_eq!(initial.key().head, advanced.key().head);
    assert_eq!(initial.key().merge_base, advanced.key().merge_base);
    assert_ne!(initial.key().base, advanced.key().base);
}

#[cfg(unix)]
#[test]
fn type_changes_keep_both_patches_and_reject_escaping_links() {
    use std::os::unix::fs::symlink;
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(dir.join("a.md"), "billing\n").unwrap();
    views.base = commit(dir);
    fs::remove_file(dir.join("a.md")).unwrap();
    symlink(dir.join("README.md"), dir.join("a.md")).unwrap();
    fs::write(dir.join("z.md"), "login\n").unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    for name in ["a.md", "z.md"] {
        assert!(s
            .selection()
            .triggers()
            .iter()
            .any(|t| t.paths == [name] && t.tier == Tier::Deep));
    }
    assert!(matches!(
        s.checkout(),
        Err(Incomplete::UnsafeLink(name)) if name=="a.md"
    ));
    assert_eq!(
        fs::read_to_string(dir.join("README.md")).unwrap(),
        "After\n"
    );
    views.base = views.head;
    fs::remove_file(dir.join("a.md")).unwrap();
    fs::write(dir.join("a.md"), "invoice\n").unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Deep
    );
}

#[test]
fn ambiguous_documents_and_harness_code_are_not_standard() {
    for name in [
        "skills/build/prompts/reviewer.md",
        "agents/a.md",
        "commands/merge.md",
        "AGENTS.override.md",
        "CLAUDE.local.md",
        "src/review_prompt.md",
        "tests/expected.md",
        "tests/conftest.py",
        "src/test_helpers.py",
        "docs/CMakeLists.txt",
        "tests/composer.json",
        "docs/requirements-dev.txt",
    ] {
        let c = Change {
            paths: vec![name.into()],
            new_file: true,
            added: vec!["hello".into()],
            ..Default::default()
        };
        assert_eq!(
            tier::select(&[c], "", Tier::Standard).tier(),
            Tier::Thorough,
            "{name}"
        );
    }
    for term in [
        "pricing.rs",
        "authorization.rs",
        "authService.ts",
        "roles.rs",
        "tokens.rs",
        "db/schema.sql",
        "tokio::spawn",
        "CODEOWNERS",
        "role",
        "refund",
        "async",
        "ALTER TABLE users",
    ] {
        assert!(tier::sensitive(term), "{term}");
    }
    assert!(!tier::sensitive("author className"));
    assert_eq!(tier::select(&[], "", Tier::Standard).tier(), Tier::Deep);
}

#[test]
fn moved_blob_non_utf8_and_sensitive_hunk_context_are_deep() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(dir.join("a.rs"), "fn invoice_total() {\n  let x = 1;\n}\n").unwrap();
    views.base = commit(dir);
    fs::write(dir.join("a.rs"), "fn invoice_total() {\n  let x = 2;\n}\n").unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Deep
    );
    views.base = views.head;
    fs::rename(dir.join("a.rs"), dir.join("b.rs")).unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Deep
    );
    views.base = views.head;
    fs::write(dir.join("README.md"), b"caf\xe9\n").unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Deep
    );
}

#[cfg(unix)]
#[test]
fn cleanup_repairs_read_only_directories() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, mut views) = fixture();
    let copy = resolve(tmp.path(), &mut views).unwrap().checkout().unwrap();
    let path = copy.path().to_path_buf();
    let nested = path.join("out");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("result"), "ok").unwrap();
    fs::set_permissions(nested, fs::Permissions::from_mode(0o555)).unwrap();
    drop(copy);
    assert!(!path.exists());
}

#[test]
fn partial_rename_does_not_hide_unchanged_sensitive_code() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    let text = format!("{}\nbilling\n", "neutral\n".repeat(100));
    fs::write(dir.join("a.rs"), &text).unwrap();
    views.base = commit(dir);
    fs::remove_file(dir.join("a.rs")).unwrap();
    fs::write(dir.join("b.rs"), format!("// additional line\n{text}")).unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    assert!(s
        .selection()
        .triggers()
        .iter()
        .any(|t| t.tier == Tier::Deep && t.paths == ["a.rs", "b.rs"]));
}

#[cfg(unix)]
#[test]
fn dangling_link_is_identified_by_name() {
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    std::os::unix::fs::symlink("build/out", dir.join("current")).unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    assert!(matches!(s.checkout(),Err(Incomplete::UnsafeLink(name)) if name=="current"));
}

#[test]
fn byte_limits_apply_even_to_one_line() {
    for (size, tier) in [
        (8192, Tier::Standard),
        (8193, Tier::Thorough),
        (262144, Tier::Thorough),
        (262145, Tier::Deep),
    ] {
        let c = Change {
            paths: vec!["README.md".into()],
            added: vec!["a".repeat(size)],
            ..Default::default()
        };
        assert_eq!(tier::select(&[c], "", Tier::Standard).tier(), tier);
    }
}

#[cfg(unix)]
#[test]
fn executable_move_and_rwlock_are_deep() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    let script = dir.join("run.sh");
    fs::write(&script, "#!/bin/sh\npassword=$P\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    views.base = commit(dir);
    fs::rename(&script, dir.join("go.sh")).unwrap();
    views.head = commit(dir);
    let s = resolve(dir, &mut views).unwrap();
    assert!(s
        .selection()
        .triggers()
        .iter()
        .any(|t| t.tier == Tier::Deep && t.paths == ["run.sh", "go.sh"]));
    views.base = views.head;
    fs::write(
        dir.join("cache.rs"),
        "static CACHE: std::sync::RwLock<u32> = std::sync::RwLock::new(0);\n",
    )
    .unwrap();
    views.head = commit(dir);
    assert_eq!(
        resolve(dir, &mut views).unwrap().selection().tier(),
        Tier::Deep
    );
}

#[test]
#[cfg(unix)]
fn focused_rollover_replays_on_fixed_snapshot() {
    use crate::autopilot::focused::{verify, Check, Outcome, TestFile, Verification};
    use crate::autopilot::gate_config::GateConfig;
    // Seed the controller without changing env in the multithreaded test process.
    if std::env::var_os("FOCUSED_CONTROLLER_SECRET").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("FOCUSED_CONTROLLER_SECRET", "dummy")
            .env("GH_TOKEN", "dummy")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::create_dir(dir.join("src")).unwrap();
    vendor_fixture_itoa(dir);
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname='days'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nitoa={path='vendor/itoa'}\n[workspace]\nexclude=['vendor/itoa']\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn active(start:u32,end:u32)->bool {start==end}",
    )
    .unwrap();
    views.head = commit(dir);
    let gate: GateConfig = serde_json::from_value(serde_json::json!({
        "repo":"Org/Repo", "state":"approved","approved_at":"now",
        "gate_commands":["cargo test --workspace"], "proposed_at":"now"
    }))
    .unwrap();
    let check = Check {
        name: "midnight".into(),
        file: Some(TestFile {
            path: "tests/rollover.rs".into(),
            source: r#"
#[test]
fn midnight(){
    assert!(std::env::var_os("GH_TOKEN").is_none());
    assert!(std::env::var_os("FOCUSED_CONTROLLER_SECRET").is_none());
    assert!(!std::path::Path::new(&std::env::var("CARGO_HOME").unwrap()).join("credentials.toml").exists());
    assert_eq!(itoa::Buffer::new().format(7),"7");
    assert!(days::active(23,0));
}"#.into(),
        }),
    };
    let before = resolve(dir, &mut views).unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn active(_:u32,_:u32)->bool {true}",
    )
    .unwrap();
    views.head = commit(dir);
    let bin = toolchain_bin();
    let mut unsupported = gate.clone();
    unsupported.state = crate::autopilot::gate_config::GateConfigState::Pending;
    assert_eq!(
        verify(&before, &unsupported, &check, &bin).outcome,
        Outcome::Skipped
    );
    let other: GateConfig = serde_json::from_value(serde_json::json!({
        "repo":"org/repo", "state":"approved","approved_at":"now",
        "gate_commands":["cargo test --all-features","npm test"], "proposed_at":"now"
    }))
    .unwrap();
    assert_eq!(
        verify(&before, &other, &check, &bin).outcome,
        Outcome::Skipped
    );
    let result = verify(&before, &gate, &check, &bin);
    assert_eq!(result.outcome, Outcome::Reproduced, "{result:?}");
    let saved: Verification =
        serde_json::from_slice(&serde_json::to_vec(&result).unwrap()).unwrap();
    assert_eq!(saved, result);
    let after = resolve(dir, &mut views).unwrap();
    let artifact = saved.artifact.unwrap();
    assert_eq!(artifact.check, check);
    assert_eq!(
        artifact.argv,
        [
            "cargo",
            "test",
            "--workspace",
            "--test",
            "rollover",
            "--message-format=json",
            "--no-fail-fast",
            "midnight",
            "--",
            "--exact"
        ]
    );
    let fixed = verify(&after, &gate, &artifact.check, &bin);
    assert_eq!(fixed.outcome, Outcome::NotReproduced, "{fixed:?}");
    assert_eq!(fixed.artifact.as_ref(), Some(&artifact));
    assert!(!dir.join("tests").exists());
    assert_eq!(run(dir, &["status", "--porcelain"]), "");
}

#[test]
#[cfg(unix)]
fn focused_does_not_credit_a_workspace_members_test() {
    use crate::autopilot::focused::{verify, Check, Outcome, TestFile};
    use crate::autopilot::gate_config::GateConfig;
    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::create_dir_all(dir.join("member/tests")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers=['member']\nresolver='2'",
    )
    .unwrap();
    fs::write(
        dir.join("member/Cargo.toml"),
        "[package]\nname='member'\nversion='0.1.0'\nedition='2021'",
    )
    .unwrap();
    fs::write(
        dir.join("member/tests/rollover.rs"),
        "#[test] fn midnight(){}",
    )
    .unwrap();
    views.head = commit(dir);
    let snapshot = resolve(dir, &mut views).unwrap();
    let gate:GateConfig=serde_json::from_value(serde_json::json!({
        "repo":"org/repo","state":"approved","approved_at":"now","gate_commands":["cargo test --workspace"],"proposed_at":"now"
    })).unwrap();
    let check = Check {
        name: "midnight".into(),
        file: Some(TestFile {
            path: "tests/rollover.rs".into(),
            source: "#[test] fn midnight(){panic!()}".into(),
        }),
    };
    let result = verify(&snapshot, &gate, &check, &toolchain_bin());
    assert_eq!(result.exit_code, Some(0), "{result:?}");
    assert_eq!(result.outcome, Outcome::Inconclusive);
}

#[cfg(unix)]
fn toolchain_bin() -> PathBuf {
    let rustc = std::process::Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(rustc.status.success());
    Path::new(std::str::from_utf8(&rustc.stdout).unwrap().trim()).join("bin")
}

#[test]
#[cfg(unix)]
fn focused_existing_name_cannot_prove_replay_across_packages() {
    use crate::autopilot::focused::{verify, Check, Outcome};
    use crate::autopilot::gate_config::GateConfig;

    let (tmp, mut views) = fixture();
    let dir = tmp.path();
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers=['a','b']\nresolver='2'",
    )
    .unwrap();
    for member in ["a", "b"] {
        fs::create_dir_all(dir.join(member).join("src")).unwrap();
        fs::write(
            dir.join(member).join("Cargo.toml"),
            format!("[package]\nname='{member}'\nversion='0.1.0'\nedition='2021'"),
        )
        .unwrap();
    }
    let gate: GateConfig = serde_json::from_value(serde_json::json!({
        "repo":"org/repo", "state":"approved","approved_at":"now",
        "gate_commands":["cargo test --workspace"], "proposed_at":"now"
    }))
    .unwrap();
    let check = Check {
        name: "midnight".into(),
        file: None,
    };
    let bin = toolchain_bin();
    for (a, b, outcome) in [
        ("#[test] fn midnight(){panic!()}", "", Outcome::Reproduced),
        ("", "#[test] fn midnight(){}", Outcome::NotReproduced),
    ] {
        fs::write(dir.join("a/src/lib.rs"), a).unwrap();
        fs::write(dir.join("b/src/lib.rs"), b).unwrap();
        views.head = commit(dir);
        let result = verify(&resolve(dir, &mut views).unwrap(), &gate, &check, &bin);
        assert_eq!(result.outcome, outcome, "{result:?}");
        assert!(result.artifact.is_none(), "{result:?}");
    }
}

// Both cold builds use the real dependency already fetched for ironmem.
// Keep the controller's Cargo home outside the snapshot and avoid a live
// registry dependency (or two different resolutions) during replay.
#[cfg(unix)]
fn vendor_fixture_itoa(dir: &Path) {
    use std::process::Command;

    let rustc = Command::new("rustc").arg("-vV").output().unwrap();
    let version = String::from_utf8(rustc.stdout).unwrap();
    let host = version
        .lines()
        .find_map(|s| s.strip_prefix("host: "))
        .unwrap();
    let metadata = Command::new("cargo")
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            host,
        ])
        .output()
        .unwrap();
    assert!(
        metadata.status.success(),
        "{}",
        String::from_utf8_lossy(&metadata.stderr)
    );
    let graph: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
    let package = graph["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "itoa")
        .unwrap();
    let manifest = Path::new(package["manifest_path"].as_str().unwrap());
    fs::create_dir(dir.join("vendor")).unwrap();
    assert!(Command::new("cp")
        .arg("-R")
        .arg(manifest.parent().unwrap())
        .arg(dir.join("vendor/itoa"))
        .status()
        .unwrap()
        .success());
}

#[test]
fn focused_verify_stamps_named_check_even_without_replay_artifact() {
    use crate::autopilot::focused::{self, Check, Outcome};
    use crate::autopilot::gate_config::GateConfig;
    let (tmp, mut views) = fixture();
    let snapshot = resolve(tmp.path(), &mut views).unwrap();
    let gate: GateConfig = serde_json::from_value(serde_json::json!({"repo":"org/repo", "state":"pending", "gate_commands":["cargo test"], "proposed_at":"now", "approved_at":null})).unwrap();
    let a = Check {
        name: "first".into(),
        file: None,
    };
    let b = Check {
        name: "second".into(),
        file: None,
    };
    let first = focused::verify(&snapshot, &gate, &a, Path::new("/unused"));
    let second = focused::verify(&snapshot, &gate, &b, Path::new("/unused"));
    assert_eq!(first.outcome, Outcome::Skipped);
    assert!(first.artifact.is_none());
    assert_eq!(first.check_digest, Some(a.fingerprint()));
    assert_eq!(second.check_digest, Some(b.fingerprint()));
    assert_ne!(first.check_digest, second.check_digest);
    let mut old = serde_json::to_value(&first).unwrap();
    old.as_object_mut().unwrap().remove("check_digest");
    let legacy: focused::Verification = serde_json::from_value(old).unwrap();
    assert!(legacy.check_digest.is_none());
}

#[test]
fn snapshot_repo_identity_is_ascii_case_canonical() {
    let (tmp, mut views) = fixture();
    let upper = Snapshot::resolve(
        &mut views,
        tmp.path(),
        &IssueRef::new("Org/Repo", 1),
        2,
        Tier::Standard,
    )
    .unwrap();
    let lower = Snapshot::resolve(
        &mut views,
        tmp.path(),
        &IssueRef::new("org/repo", 1),
        2,
        Tier::Standard,
    )
    .unwrap();
    assert_eq!(upper.key(), lower.key());
}

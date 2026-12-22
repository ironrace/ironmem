use super::*;
use std::os::unix::fs::symlink;

fn check(name: &str, path: &str) -> Check {
    Check {
        name: name.into(),
        file: Some(TestFile {
            path: path.into(),
            source: "#[test] fn x(){}".into(),
        }),
    }
}

#[test]
fn refuses_flags_escapes_links_and_existing_assertions() {
    for bad in ["", "--ignored", "x --nocapture", "a;date", "x::", "x\n"] {
        assert!(check(bad, "tests/x.rs").target().is_err());
    }
    for bad in [
        "tests/../x.rs",
        "/tests/x.rs",
        "tests/sub/x.rs",
        "src/lib.rs",
        "tests/-x.rs",
        "tests/x.sh",
        "tests//x.rs",
    ] {
        assert!(check("x", bad).target().is_err());
    }
    let tmp = tempfile::tempdir().unwrap();
    let tests = tmp.path().join("tests");
    symlink(tmp.path(), &tests).unwrap();
    let file = check("x", "tests/x.rs").file.unwrap();
    assert!(file.write(tmp.path()).is_err());
    fs::remove_file(&tests).unwrap();
    fs::create_dir(&tests).unwrap();
    symlink(tmp.path().join("other"), tests.join("x.rs")).unwrap();
    assert!(file.write(tmp.path()).is_err());
    fs::remove_file(tests.join("x.rs")).unwrap();
    fs::write(tests.join("x.rs"), "assert!(false)").unwrap();
    assert!(file.write(tmp.path()).is_err());
    assert_eq!(
        fs::read_to_string(tests.join("x.rs")).unwrap(),
        "assert!(false)"
    );
}

#[test]
fn timeout_cleans_child() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = Command::new("/bin/sh");
    cmd.current_dir(tmp.path())
        .args(["-c", "python3 -c 'import os,time; os.setsid(); open(\"pid\",\"w\").write(str(os.getpid())); time.sleep(60)' & wait"]);
    assert_eq!(
        run(&mut cmd, Duration::from_secs(5)).unwrap_err(),
        "timeout"
    );
    let pid = fs::read_to_string(tmp.path().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(crate::autopilot::process_tree::kernel_birth(pid)
        .unwrap()
        .is_none());
}

#[test]
fn build_error_zero_ignored_unrelated_and_duplicate_are_inconclusive() {
    let failed = "test other ... FAILED\ntest result: FAILED. 0 passed; 1 failed;";
    let passed = "test x ... ok\ntest result: ok. 1 passed; 0 failed;";
    let err = "error: test failed, to rerun pass `--lib`\nerror: 1 target failed:";
    for (code, out, errors) in [
        (101, "", "error: could not compile"),
        (
            0,
            "running 0 tests\ntest result: ok. 0 passed; 0 failed;",
            "",
        ),
        (0, "test x ... ignored", ""),
        (101, failed, err),
        (101, passed, err),
        (0, &format!("{passed}\n{passed}"), ""),
        (
            101,
            &failed.replace("other", "x"),
            "error: could not compile",
        ),
    ] {
        assert_eq!(
            classify("x", Some(code), out, errors),
            Outcome::Inconclusive
        );
    }
}

#[test]
fn output_is_bounded() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = Command::new("/usr/bin/yes");
    cmd.current_dir(tmp.path());
    assert_eq!(
        run(&mut cmd, Duration::from_secs(10)).unwrap_err(),
        "output limit"
    );
}

#[test]
fn sensitive_source_is_unreplayable() {
    let mut input = check("x", "tests/x.rs");
    input
        .file
        .as_mut()
        .unwrap()
        .source
        .push_str("// password=example");
    assert!(artifact(&input, ["cargo", "test", "x", "--", "--exact"].into_iter()).is_none());
}

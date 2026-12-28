#![cfg(unix)]

use std::time::{Duration, Instant};

mod autopilot_support;
use crate::autopilot_support::{executable, ironmem, REPO};

#[test]
fn interrupting_a_label_write_stops_gh_and_its_helper_before_exit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    executable(
        &root.join("gh"),
        r#"#!/bin/sh
(/bin/sleep 2; echo helper >> leaked) &
echo ready > started
/bin/sleep 2
echo gh >> leaked
"#,
    );
    let mut cli = ironmem()
        .current_dir(root)
        .env("HOME", root)
        .env("PATH", root)
        .args(["autopilot", "labels", REPO])
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !root.join("started").exists() {
        assert!(cli.try_wait().unwrap().is_none());
        if start.elapsed() > Duration::from_secs(10) {
            let _ = cli.kill();
            let _ = cli.wait();
            panic!("gh did not start");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: only our own unreaped CLI child receives the interrupt.
    assert_eq!(unsafe { libc::kill(cli.id() as i32, libc::SIGINT) }, 0);
    assert_eq!(cli.wait().unwrap().code(), Some(128 + libc::SIGINT));
    std::thread::sleep(Duration::from_secs(2));
    assert!(!root.join("leaked").exists());
}

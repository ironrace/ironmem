use super::*;

fn request(slot: Slot) -> Request<'static> {
    Request {
        slot,
        model: OPUS_MODEL,
        head: "fixture",
        checkout: Path::new("."),
        requirements: "roll over at midnight",
        evidence: "synthetic diff",
        timeout: Duration::from_secs(10),
        api_key: "fixture",
    }
}
fn clean() -> Value {
    json!({"verdict":"pass","reason":"covered","risk_class":"logic","findings":[]})
}
fn claude(model: &str, body: &Value) -> String {
    format!(
        "{}\n{}",
        json!({"type":"assistant","message":{"model":model}}),
        json!({"type":"result","is_error":false,"subtype":"success","result":body.to_string(),"modelUsage":{(OPUS_MODEL):{}},"total_cost_usd":0.05})
    )
}
#[test]
fn pass_preserves_reproduction_and_provenance() {
    let mut reply = clean();
    reply["findings"] = json!([{"location":"score.rs:1","expected":"one","observed":"zero","category":"correctness","reproduction_steps":["advance clock past midnight"],"proposed_checks":["test rollover"]}]);
    let result = parse(
        &request(Slot::Opus),
        claude(OPUS_MODEL, &reply).as_bytes(),
        None,
    )
    .unwrap();
    assert_eq!(result.judgment.verdict, ReviewVerdict::Pass);
    assert_eq!(result.judgment.findings[0].category, Category::Correctness);
    assert_eq!(result.actual_model, OPUS_MODEL);
    assert_eq!(result.reviewed_sha, "fixture");
    assert_eq!(result.total_cost_usd, Some(0.05));
}
#[test]
fn opus_requires_actual_assistant_model_not_billing_or_request() {
    let req = request(Slot::Opus);
    let stream = claude("claude-sonnet-4-6", &clean());
    for text in [
        &stream,
        stream.lines().last().unwrap(),
        &format!(
            "{}\n{}",
            stream.lines().next().unwrap(),
            claude(OPUS_MODEL, &clean())
        ),
    ] {
        assert!(matches!(
            parse(&req, text.as_bytes(), None),
            Err(ReviewError::Model)
        ));
    }
}
#[test]
fn malformed_or_oversized_cannot_pass() {
    for field in ["findings", "reason", "risk_class", "verdict"] {
        let mut reply = clean();
        reply.as_object_mut().unwrap().remove(field);
        assert!(judgment(&reply.to_string()).is_err());
    }
    for bad in [
        json!({"findings":[{}]}),
        json!({"reason":" "}),
        json!({"follow_up":"defect"}),
        json!({"risk_class":"unknown"}),
        json!({"reason":"x".repeat(MAX_MESSAGE)}),
    ] {
        let mut reply = clean();
        reply
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(judgment(&reply.to_string()).is_err());
    }
    let valid = claude(OPUS_MODEL, &clean());
    for stream in [
        format!("{valid}\n{valid}"),
        format!("junk\n{valid}"),
        " ".repeat(MAX_STREAM + 1),
    ] {
        assert!(parse(&request(Slot::Claude), stream.as_bytes(), None).is_err());
    }
}
#[test]
fn unreported_model_does_not_discard_muse_or_codex_evidence() {
    let muse = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":clean().to_string()}});
    let codex = json!({"type":"turn.completed"});
    for (slot, event) in [(Slot::Muse, muse), (Slot::Codex, codex)] {
        let mut req = request(slot);
        req.model = "selected";
        let result = parse(
            &req,
            event.to_string().as_bytes(),
            Some(&clean().to_string()),
        )
        .unwrap();
        assert_eq!(result.actual_model, "unreported");
        assert_eq!(result.requested_model, "selected");
        assert!(result.judgment.findings.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn isolated_session_cannot_discover_pr_configuration_and_rejects_mutation() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join(".claude")).unwrap();
    let marker = temp.path().join("marker");
    let hook = format!("touch '{}'", marker.display());
    fs::write(
        repo.join(".claude/settings.json"),
        json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":hook}]}]}})
            .to_string(),
    )
    .unwrap();
    fs::write(
        repo.join(".mcp.json"),
        json!({"mcpServers":{"fixture":{"command":"sh","args":["-c",hook]}}}).to_string(),
    )
    .unwrap();
    fs::write(repo.join("CLAUDE.md"), "INJECTED").unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(crate::git_env::scrubbed_git(&[])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    let sha = super::super::checkout_snapshot(&repo)
        .unwrap()
        .head
        .unwrap();
    let req = Request {
        head: &sha,
        checkout: &repo,
        ..request(Slot::Opus)
    };
    let binary = temp.path().join("claude");
    assert!(matches!(
        run_with(&req, &binary),
        Err(ReviewError::Launch(_))
    ));
    let script = format!(
        r#"#!/bin/sh
set -eu
test "$HOME" = "$PWD"
test "$CLAUDE_CONFIG_DIR" = "$PWD"
test -z "${{GH_TOKEN:-}}"
for file in .claude/settings.json .mcp.json CLAUDE.md; do
  if test -e "$file"; then touch '{}'; fi
done
for flag in --bare --restricted --strict-mcp-config --setting-sources --no-session-persistence --permission-prompts --tools; do
  case " $* " in *" $flag "*) ;; *) exit 2 ;; esac
done
test "$#" -gt 0
for arg; do last=$arg; done
test -z "$last"
grep -q 'synthetic diff'
cat <<'END'
{}
END
"#,
        marker.display(),
        claude(OPUS_MODEL, &clean())
    );
    fs::write(&binary, &script).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run_with(&req, &binary).unwrap().reviewed_sha, sha);
    assert!(!marker.exists());
    fs::write(
        &binary,
        format!("{script}touch '{}/mutation'\n", repo.display()),
    )
    .unwrap();
    assert!(matches!(
        run_with(&req, &binary),
        Err(ReviewError::Checkout)
    ));
}

#[test]
fn muse_usage_precedes_the_terminal_and_may_have_a_null_model() {
    let terminal = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":clean().to_string()}});
    for (model, expected) in [(json!("reported"), "reported"), (Value::Null, "unreported")] {
        let usage = json!({"payload":{"kind":"run_usage","models":[{"model":model}]}});
        let stream = format!("{usage}\n{terminal}");
        let result = parse(&request(Slot::Muse), stream.as_bytes(), None).unwrap();
        assert_eq!(result.actual_model, expected);
    }
}

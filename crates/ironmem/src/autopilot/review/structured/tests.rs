use super::*;

fn parse(
    req: &Request<'_>,
    stdout: &[u8],
    last: Option<&str>,
) -> Result<ReviewerResult, ReviewError> {
    parse_evidence(req, stdout, last, meter(stdout))
}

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
test "$HOME" = "$(dirname "$PWD")/home"
test "$TMPDIR" = "$(dirname "$PWD")/tmp"
test "$CLAUDE_CONFIG_DIR" = "$HOME"
test "$PWD" = "$(dirname "$PWD")/workspace"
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

#[test]
fn muse_usage_without_model_metadata_preserves_evidence() {
    let usage = json!({"payload":{"kind":"run_usage","completed_calls":3}});
    let terminal = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":clean().to_string()}});
    let stream = format!("{usage}\n{terminal}");
    let result = parse(&request(Slot::Muse), stream.as_bytes(), None).unwrap();
    assert_eq!(result.actual_model, "unreported");
    assert_eq!(result.judgment.verdict, ReviewVerdict::Pass);
}

#[test]
fn malformed_muse_usage_is_not_missing_metadata() {
    let terminal = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":clean().to_string()}});
    for models in [json!("unexpected"), json!([7]), json!([{"model":false}])] {
        let usage = json!({"payload":{"kind":"run_usage","models":models}});
        let stream = format!("{usage}\n{terminal}");
        assert!(parse(&request(Slot::Muse), stream.as_bytes(), None).is_err());
    }
}

#[test]
fn schema_requires_objects_and_accepts_only_a_whole_fenced_reply() {
    assert!(judgment(r#"["pass","logic","fine",[]]"#).is_err());
    let positional = json!({"verdict":"pass","reason":"ok","risk_class":"logic","findings":[["x","y","z",["try"],"other",[]]]});
    assert!(judgment(&positional.to_string()).is_err());
    let fenced = format!("\x60\x60\x60json\n{}\n\x60\x60\x60", clean());
    assert!(judgment(&fenced).is_ok());
    assert!(judgment(&format!("{fenced} extra")).is_err());
    assert_eq!(OPUS_MODEL, crate::autopilot::advise::DEFAULT_ADVICE_MODEL);
    let shape = schema();
    for class in shape["properties"]["risk_class"]["enum"]
        .as_array()
        .unwrap()
    {
        assert!(serde_json::from_value::<RiskClass>(class.clone()).is_ok());
    }
}

#[test]
fn trailing_muse_telemetry_is_distinct_from_contradictory_terminals() {
    let usage = json!({"payload":{"kind":"run_usage","models":[{"model":"one"},{"model":"two"}]}});
    let terminal = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":clean().to_string()}});
    let telemetry = json!({"payload":{"kind":"workspace_branch_observed"}});
    let stream = format!("{usage}\n{terminal}\n\n{telemetry}");
    let req = request(Slot::Muse);
    assert_eq!(
        parse(&req, stream.as_bytes(), None).unwrap().actual_model,
        UNREPORTED_MODEL
    );
    assert!(parse(&req, format!("{stream}\n{terminal}").as_bytes(), None).is_err());
}

#[cfg(unix)]
#[test]
fn local_harness_boundaries_and_output_limits() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        assert!(crate::git_env::scrubbed_git(&[])
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success())
    };
    git(&["init", "-q"]);
    fs::write(repo.join("tracked"), "base").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "fixture"]);
    let sha = super::super::checkout_snapshot(&repo)
        .unwrap()
        .head
        .unwrap();
    let bin = temp.path().join("stub");
    let invoke = |slot, script: &str| {
        fs::write(&bin, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let req = Request {
            head: &sha,
            checkout: &repo,
            ..request(slot)
        };
        run_with(&req, &bin)
    };
    let terminal = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":clean().to_string()}});
    let muse = format!(
        r#"
test "$TMPDIR" = "$(dirname "$PWD")/tmp"
test "$HOME" = "$(dirname "$PWD")/home"
test "$MUSE_NO_AUTO_UPDATE" = 1
for flag in --disable-shell --no-foreign-personal-context --disable-write --disable-web-tools; do
 case "$*" in *"$flag"*) ;; *) exit 4;; esac
done
test "$(cat)" = fixture
case "$*" in *fixture*) exit 9;; esac
case "$*" in *"--preset empty"*"--api-key-stdin"*"--workspace $PWD"*"--output-schema"*"--prompt-file"*) ;; *) exit 8;; esac
printf '%s\n' '{}'
"#,
        terminal
    );
    assert_eq!(
        invoke(Slot::Muse, &muse).unwrap().actual_model,
        UNREPORTED_MODEL
    );
    let codex = r#"
test "$CODEX_HOME" = "$HOME"
test "$CODEX_API_KEY" = fixture
grep -q 'synthetic diff'
for flag in '--disable hooks' '--ignore-user-config' 'project_doc_max_bytes=0' 'web_search="disabled"' '--disable view_image' '--disable goals' '--disable unified_exec'; do
 case "$*" in *"$flag"*) ;; *) exit 3;; esac
done
while test "$1" != "--output-last-message"; do shift; done
echo '{"type":"error","message":"Reconnecting"}'
echo '{"type":"turn.completed"}'
"#;
    let ok = format!("{codex}\nprintf '%s' '{}' > \"$2\"", clean());
    assert_eq!(
        invoke(Slot::Codex, &ok).unwrap().judgment.verdict,
        ReviewVerdict::Pass
    );
    assert!(matches!(
        invoke(Slot::Codex, codex),
        Err(ReviewError::Invalid)
    ));
    assert!(matches!(
        invoke(
            Slot::Codex,
            &format!("{codex}\nhead -c 65536 /dev/zero > \"$2\"; printf 'é' >> \"$2\"")
        ),
        Err(ReviewError::Oversized)
    ));
    assert!(matches!(
        invoke(Slot::Muse, "head -c 5000000 /dev/zero"),
        Err(ReviewError::Oversized)
    ));
    let req = Request {
        checkout: &repo,
        head: &sha,
        ..request(Slot::Muse)
    };
    assert!(matches!(
        verify_checkout(&Request {
            head: "wrong",
            ..req
        }),
        Err(ReviewError::Checkout)
    ));
    git(&["config", "filter.fixture.clean", "false"]);
    assert!(matches!(verify_checkout(&req), Err(ReviewError::Checkout)));
    git(&["config", "--unset", "filter.fixture.clean"]);
    fs::write(repo.join(".git/info/exclude"), "ignored.txt\n").unwrap();
    fs::write(repo.join("ignored.txt"), "drift").unwrap();
    assert!(matches!(verify_checkout(&req), Err(ReviewError::Checkout)));
    fs::remove_file(repo.join("ignored.txt")).unwrap();
    verify_checkout(&req).unwrap();
    git(&["update-index", "--assume-unchanged", "tracked"]);
    fs::write(repo.join("tracked"), "hidden").unwrap();
    assert!(matches!(
        invoke(Slot::Muse, &muse),
        Err(ReviewError::Checkout)
    ));
}

#[test]
fn partially_identified_sessions_do_not_claim_one_model() {
    for models in [[Value::Null, json!("named")], [json!("named"), Value::Null]] {
        let usage = json!({"payload":{"kind":"run_usage","models":[{"model":models[0]},{"model":models[1]}]}});
        let terminal = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":clean().to_string()}});
        let muse = format!("{usage}\n{terminal}");
        let assistant = |m: &Value| json!({"type":"assistant","message":{"model":m}});
        let end = json!({"type":"result","is_error":false,"subtype":"success","result":clean().to_string()});
        let stream = format!(
            "{}\n{}\n{end}",
            assistant(&models[0]),
            assistant(&models[1])
        );
        for (slot, events) in [(Slot::Muse, muse), (Slot::Claude, stream)] {
            assert_eq!(
                parse(&request(slot), events.as_bytes(), None)
                    .unwrap()
                    .actual_model,
                UNREPORTED_MODEL
            );
        }
    }
}

#[test]
fn ambiguous_or_incomplete_terminal_meters_do_not_refund_a_launch() {
    for line in [
        r#"{"type":"result","total_cost_usd":0.0}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.9,"total_cost_usd":0.0}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":-1}"#,
    ] {
        assert_eq!(meter(line.as_bytes()), None, "{line}");
    }
}

#[test]
fn live_prompt_and_nested_schema_are_byte_exact() {
    assert_eq!(
        prompt(&request(Slot::Muse)),
        include_str!("live_prompt.txt")
    );
}

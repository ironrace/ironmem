use serde::Deserialize;
use serde_json::Value;

const TRUSTED_LOGIN: &str = "chatgpt-codex-connector[bot]";
const SUMMARY_HEADER: &str = "<!-- codex-pull-request-review-summary -->";
const MARKER_PREFIX: &str = "<!-- codex-review-state:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Pending,
    Clean,
    Findings,
    Disconnected,
    Invalid,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    code_review: Option<CodeReview>,
    #[serde(rename = "security_review")]
    _security_review: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CodeReview {
    commit_sha: Option<String>,
    status: Option<String>,
    has_any_findings: Option<bool>,
    has_unresolved_findings: Option<bool>,
}

pub fn trusted(comment: &Value) -> bool {
    comment
        .get("user")
        .and_then(Value::as_object)
        .and_then(|user| user.get("login").and_then(Value::as_str))
        == Some(TRUSTED_LOGIN)
        && comment
            .get("user")
            .and_then(Value::as_object)
            .and_then(|user| user.get("type").and_then(Value::as_str))
            == Some("Bot")
}

pub fn select(comments: &[Value], head: &str) -> State {
    let mut summaries = Vec::new();
    let mut disconnected = false;
    for comment in comments.iter().filter(|comment| trusted(comment)) {
        let Some(body) = comment.get("body").and_then(Value::as_str) else {
            continue;
        };
        let trimmed = summary_start(body);
        if let Some(trimmed) = trimmed {
            if trimmed.matches(MARKER_PREFIX).count() != 1 {
                return State::Invalid;
            }
            match parse_summary(trimmed) {
                Ok(summary) => summaries.push(summary),
                Err(()) => return State::Invalid,
            }
        } else if body
            .to_ascii_lowercase()
            .contains("create a codex account and connect")
        {
            disconnected = true;
        }
    }
    if summaries.len() > 1 {
        return State::Invalid;
    }
    let Some(review) = summaries.pop() else {
        return if disconnected {
            State::Disconnected
        } else {
            State::Pending
        };
    };
    let (Some(commit_sha), Some(status), Some(has_any), Some(unresolved)) = (
        review.commit_sha,
        review.status,
        review.has_any_findings,
        review.has_unresolved_findings,
    ) else {
        return if disconnected {
            State::Disconnected
        } else {
            State::Pending
        };
    };
    if status != "completed" || commit_sha.is_empty() || !commit_sha.eq_ignore_ascii_case(head) {
        return if disconnected {
            State::Disconnected
        } else {
            State::Pending
        };
    }
    if unresolved && !has_any {
        return State::Invalid;
    }
    if unresolved {
        State::Findings
    } else {
        State::Clean
    }
}

fn summary_start(body: &str) -> Option<&str> {
    let trimmed = body.trim_start();
    let rest = trimmed
        .strip_prefix(SUMMARY_HEADER)
        .map(str::trim_start)
        .unwrap_or(trimmed);
    rest.starts_with(MARKER_PREFIX).then_some(rest)
}

fn parse_summary(body: &str) -> Result<CodeReview, ()> {
    let rest = body.strip_prefix(MARKER_PREFIX).ok_or(())?;
    let (version, rest) = rest.split_once(' ').ok_or(())?;
    if version != "v1" {
        return Err(());
    }
    let (json, _) = rest.split_once(" -->").ok_or(())?;
    let envelope: Envelope = serde_json::from_str(json).map_err(|_| ())?;
    envelope.code_review.ok_or(())
}

use super::{ReviewOutcome, ReviewVerdict, REVIEW_TIMEOUT};
use std::path::Path;
use std::time::{Duration, Instant};
#[derive(Debug, Clone, Copy)]
enum CallError {
    Spawn,
    Timeout,
    Exit(Option<i32>),
    InvalidJson,
    Transport,
}
fn call_failure(
    head: Option<String>,
    stage: &str,
    err: CallError,
) -> (Option<String>, ReviewOutcome) {
    let detail = match err {
        CallError::Spawn => "could not start GitHub CLI".to_string(),
        CallError::Timeout => return timeout_failure(head),
        CallError::Exit(Some(code)) => format!("GitHub CLI exited with code {code}"),
        CallError::Exit(None) => "GitHub CLI terminated unsuccessfully".to_string(),
        CallError::InvalidJson => "invalid response".to_string(),
        CallError::Transport => "request failed".to_string(),
    };
    fail_with(head, &format!("Hosted review {stage}: {detail}"))
}

/// Escape each comment after redaction so whitespace in a credential still
/// matches the scrubber. Literal backslashes must remain distinct from escapes.
fn inline_comment_line(entry: &str) -> String {
    // A hidden character can split a secret so that the scrubber misses it.
    let visible: String = entry
        .chars()
        .filter(|c| !crate::sanitize::is_forgeable_invisible(*c))
        .collect();
    let (text, _) = match crate::autopilot::scrub::scrub_secrets(&visible) {
        (text, true) => (text, true),
        _ => crate::autopilot::scrub::scrub_secrets(entry),
    };
    let mut line = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' | '\n' | '\r' | '\t' => line.extend(ch.escape_debug()),
            '\u{2028}' | '\u{2029}' => line.extend(ch.escape_unicode()),
            c if c.is_control() || crate::sanitize::is_forgeable_invisible(c) => {
                line.extend(c.escape_unicode());
            }
            c => line.push(c),
        }
    }
    line
}

/// Read or request a hosted review, pinned to the current PR head.
pub fn review(
    bin: &Path,
    repo: &str,
    pr: u64,
    head_sha: Option<&str>,
) -> (Option<String>, ReviewOutcome) {
    review_with_timeout(bin, repo, pr, head_sha, REVIEW_TIMEOUT)
}

/// A single deadline covers the entire hosted exchange, including polls.
pub(crate) fn review_with_timeout(
    bin: &Path,
    repo: &str,
    pr: u64,
    head_sha: Option<&str>,
    timeout: Duration,
) -> (Option<String>, ReviewOutcome) {
    poll_with_host(
        repo,
        pr,
        head_sha,
        timeout,
        std::env::var("GH_HOST").ok().as_deref(),
        |args, timeout| {
            let mut command = std::process::Command::new(bin);
            command
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let run =
                super::spawn_configured_bounded(command, timeout).map_err(|_| CallError::Spawn)?;
            if run.timed_out {
                return Err(CallError::Timeout);
            }
            let status = run.status.map_err(|_| CallError::Transport)?;
            if !status.success() {
                return Err(CallError::Exit(status.code()));
            }
            serde_json::from_slice(&run.stdout).map_err(|_| CallError::InvalidJson)
        },
        std::thread::sleep,
    )
}

fn timeout_failure(head: Option<String>) -> (Option<String>, ReviewOutcome) {
    let (head, mut outcome) = fail_with(head, "Hosted review timed out");
    outcome.timed_out = true;
    (head, outcome)
}

fn failure(head: Option<String>) -> (Option<String>, ReviewOutcome) {
    let mut outcome = ReviewOutcome::did_not_run();
    outcome.reason = Some("Hosted review unavailable or could not be verified".into());
    (head, outcome)
}

fn fail_with(head: Option<String>, reason: &str) -> (Option<String>, ReviewOutcome) {
    let (head, mut outcome) = failure(head);
    outcome.reason = Some(reason.into());
    (head, outcome)
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}
#[cfg(test)]
fn poll<C, S>(
    repo: &str,
    pr: u64,
    expected: Option<&str>,
    timeout: Duration,
    call: C,
    sleep: S,
) -> (Option<String>, ReviewOutcome)
where
    C: FnMut(&[String], Duration) -> Result<Value, CallError>,
    S: FnMut(Duration),
{
    poll_with_host(repo, pr, expected, timeout, None, call, sleep)
}
fn valid_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|c| c.is_ascii_hexdigit())
}
fn pages(value: Value) -> Result<Vec<Value>, CallError> {
    value
        .as_array()
        .ok_or(CallError::InvalidJson)?
        .iter()
        .try_fold(Vec::new(), |mut out, page| {
            out.extend(
                page.as_array()
                    .ok_or(CallError::InvalidJson)?
                    .iter()
                    .cloned(),
            );
            Ok(out)
        })
}
fn poll_with_host<C, S>(
    repo: &str,
    pr: u64,
    expected: Option<&str>,
    timeout: Duration,
    default_host: Option<&str>,
    mut call: C,
    mut sleep: S,
) -> (Option<String>, ReviewOutcome)
where
    C: FnMut(&[String], Duration) -> Result<Value, CallError>,
    S: FnMut(Duration),
{
    let start = Instant::now();
    if timeout.is_zero() {
        return timeout_failure(None);
    }
    if crate::autopilot::status::RepoName::parse(repo).is_err() || pr == 0 {
        return failure(None);
    }
    let parts: Vec<_> = repo.split('/').collect();
    let (explicit_host, owner, name) = match parts.as_slice() {
        [owner, name] => (None, *owner, *name),
        [host, owner, name] if valid_host(host) => (Some(*host), *owner, *name),
        _ => return failure(None),
    };
    let link_host = explicit_host.or(default_host).unwrap_or("github.com");
    if !valid_host(link_host) {
        return failure(None);
    }
    let repo = format!("{owner}/{name}");
    let mut call = |args: &[String], timeout| {
        let mut args = args.to_vec();
        if let Some(host) = explicit_host {
            args.extend(["--hostname".into(), host.into()]);
        }
        call(&args, timeout)
    };
    let remaining = || {
        timeout
            .checked_sub(start.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or(CallError::Timeout)
    };
    let head_path = format!("repos/{repo}/pulls/{pr}");
    let issue_path = format!("repos/{repo}/issues/{pr}/comments");
    let inline_path = format!("repos/{repo}/pulls/{pr}/comments?per_page=100");
    let head_args = vec!["api".into(), head_path];
    let get_head = |v: Value| {
        v.pointer("/head/sha")
            .and_then(Value::as_str)
            .filter(|s| valid_sha(s))
            .map(str::to_owned)
            .ok_or(CallError::InvalidJson)
    };
    let head = match remaining()
        .and_then(|t| call(&head_args, t))
        .and_then(get_head)
    {
        Ok(h) => h,
        Err(e) => return call_failure(None, "head read", e),
    };
    if expected.is_some_and(|e| !e.eq_ignore_ascii_case(&head)) {
        return fail_with(Some(head), "Hosted review head changed");
    }
    let comments_args = vec![
        "api".into(),
        "--paginate".into(),
        "--slurp".into(),
        format!("{issue_path}?per_page=100"),
    ];
    let mut requested = false;
    let mut old_disconnects = std::collections::HashMap::new();
    loop {
        let comments = match remaining()
            .and_then(|t| call(&comments_args, t))
            .and_then(pages)
        {
            Ok(c) => c,
            Err(e) => return call_failure(Some(head), "comment read", e),
        };
        let disconnected = |v: &&Value| {
            trusted(v)
                && v.get("body").and_then(Value::as_str).is_some_and(|s| {
                    summary_start(s).is_none()
                        && s.to_ascii_lowercase()
                            .contains("create a codex account and connect")
                })
        };
        if !requested {
            for c in comments.iter().filter(disconnected) {
                let Some(id) = c.get("id").and_then(Value::as_u64) else {
                    return failure(Some(head));
                };
                old_disconnects.insert(
                    id,
                    (
                        c.get("updated_at")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        c.get("body").and_then(Value::as_str).map(str::to_owned),
                    ),
                );
            }
        }
        let unchanged = |c: &Value| {
            if !disconnected(&c) {
                return false;
            }
            let Some((old_updated, old_body)) = c
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|id| old_disconnects.get(&id))
            else {
                return false;
            };
            match old_updated {
                Some(updated) => {
                    c.get("updated_at").and_then(Value::as_str) == Some(updated.as_str())
                }
                None => c.get("body").and_then(Value::as_str) == old_body.as_deref(),
            }
        };
        if requested && comments.iter().filter(disconnected).any(|c| !unchanged(c)) {
            return fail_with(Some(head), "Hosted reviewer is not connected");
        }
        let filtered: Vec<Value> = comments.into_iter().filter(|c| !unchanged(c)).collect();
        match select(&filtered, &head) {
            State::Invalid => return fail_with(Some(head), "Hosted review state is invalid"),
            State::Disconnected => {
                return fail_with(Some(head), "Hosted reviewer is not connected")
            }
            State::Pending => {
                if !requested {
                    let args = vec![
                        "api".into(),
                        issue_path.clone(),
                        "-X".into(),
                        "POST".into(),
                        "-f".into(),
                        "body=@codex review".into(),
                    ];
                    if let Err(e) = remaining().and_then(|t| call(&args, t)) {
                        return call_failure(Some(head), "request", e);
                    }
                    requested = true;
                }
                match remaining() {
                    Ok(t) => sleep(t.min(Duration::from_secs(10))),
                    Err(_) => return timeout_failure(Some(head)),
                }
            }
            state => {
                let mut reason =
                    "Hosted review does not provide an independent risk class".to_string();
                if state == State::Findings {
                    let args = vec![
                        "api".into(),
                        "--paginate".into(),
                        "--slurp".into(),
                        inline_path.clone(),
                    ];
                    let inline = remaining().and_then(|t| call(&args, t)).and_then(pages);
                    let unavailable = inline.is_err();
                    let bodies = inline
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|v| {
                            trusted(v)
                                && v.get("commit_id")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| s.eq_ignore_ascii_case(&head))
                        })
                        .filter_map(|v| {
                            let body = v.get("body").and_then(Value::as_str)?;
                            let location = v
                                .get("path")
                                .and_then(Value::as_str)
                                .zip(v.get("line").and_then(Value::as_u64));
                            // One line per complete comment, including multiline
                            // bodies and unusual paths. Downstream bounds can
                            // then omit a whole objection without splitting it.
                            let entry = match location {
                                Some((path, line)) => format!("{path}:{line}: {body}"),
                                None => body.to_owned(),
                            };
                            Some(inline_comment_line(&entry))
                        })
                        .collect::<Vec<_>>();
                    if bodies.is_empty() {
                        reason.push_str(if unavailable {
                            "; inline findings unavailable"
                        } else {
                            "; no matching inline findings"
                        });
                        reason
                            .push_str(&format!("; findings: https://{link_host}/{repo}/pull/{pr}"));
                    } else {
                        reason.push_str("; findings: ");
                        reason.push_str(&bodies.join("\n"));
                    }
                }
                let final_head = remaining()
                    .and_then(|t| call(&head_args, t))
                    .and_then(get_head);
                if remaining().is_err() {
                    return timeout_failure(Some(head));
                }
                match final_head {
                    Err(e) => return call_failure(Some(head), "final head read", e),
                    Ok(ref h) if !h.eq_ignore_ascii_case(&head) => {
                        return fail_with(Some(head), "Hosted review head changed")
                    }
                    Ok(_) => {}
                }
                return (
                    Some(head),
                    ReviewOutcome {
                        verdict: Some(if state == State::Clean {
                            ReviewVerdict::Pass
                        } else {
                            ReviewVerdict::NeedsChanges
                        }),
                        risk_class: None,
                        reason: Some(reason),
                        follow_up: None,
                        total_cost_usd: None,
                        token_usage: None,
                        timed_out: false,
                        process_success: true,
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod github_poll_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn github_poll_explicit_host_applies_to_every_call_and_link() {
        let mut responses: VecDeque<_> = vec![
            Ok(head('a')),
            Ok(json!([[]])),
            Ok(json!({})),
            Ok(json!([[receipt('a', true)]])),
            Err(CallError::Transport),
            Ok(head('a')),
        ]
        .into();
        let mut calls = Vec::new();
        let (_, result) = poll(
            "git.example.com/owner/repo",
            3,
            None,
            Duration::from_secs(60),
            |args, _| {
                calls.push(args.to_vec());
                responses.pop_front().unwrap()
            },
            |_| {},
        );
        assert_eq!(result.verdict, Some(ReviewVerdict::NeedsChanges));
        assert!(result
            .reason
            .unwrap()
            .contains("https://git.example.com/owner/repo/pull/3"));
        assert!(calls
            .iter()
            .all(|a| a.windows(2).any(|w| w == ["--hostname", "git.example.com"])));
        assert!(calls
            .iter()
            .any(|a| a.iter().any(|v| v == "repos/owner/repo/issues/3/comments")));
    }
    #[test]
    fn github_poll_uses_default_host_for_fallback_link() {
        let mut responses: VecDeque<_> = vec![
            Ok(head('a')),
            Ok(json!([[receipt('a', true)]])),
            Err(CallError::Transport),
            Ok(head('a')),
        ]
        .into();
        let mut calls = Vec::new();
        let (_, result) = poll_with_host(
            "owner/repo",
            3,
            None,
            Duration::from_secs(60),
            Some("git.example.com"),
            |args, _| {
                calls.push(args.to_vec());
                responses.pop_front().unwrap()
            },
            |_| {},
        );
        assert!(result
            .reason
            .unwrap()
            .contains("https://git.example.com/owner/repo/pull/3"));
        assert!(calls
            .iter()
            .all(|args| !args.iter().any(|arg| arg == "--hostname")));
    }
    #[test]
    fn github_poll_rejects_malformed_hosts() {
        for repo in [
            "-bad/owner/repo",
            "bad..host/owner/repo",
            "bad:443/owner/repo",
            "https:/owner/repo",
            ".host/owner/repo",
        ] {
            let mut calls = 0;
            let (_, result) = poll(
                repo,
                3,
                None,
                Duration::from_secs(1),
                |_, _| {
                    calls += 1;
                    Err(CallError::Transport)
                },
                |_| {},
            );
            assert!(!result.process_success);
            assert_eq!(calls, 0);
        }
    }
    #[test]
    fn github_poll_zero_timeout_makes_no_calls() {
        let mut calls = 0;
        let (_, outcome) = poll(
            "owner/repo",
            1,
            None,
            Duration::ZERO,
            |_, _| {
                calls += 1;
                Err(CallError::Transport)
            },
            |_| {},
        );
        assert_eq!(calls, 0);
        assert!(!outcome.process_success);
        assert_eq!(serde_json::to_value(&outcome).unwrap()["timed_out"], true);
    }
    use serde_json::json;
    use std::collections::VecDeque;
    fn head(c: char) -> Value {
        json!({"head":{"sha":c.to_string().repeat(40)}})
    }
    fn receipt(c: char, findings: bool) -> Value {
        json!({"id": 1, "user":{"login":TRUSTED_LOGIN,"type":"Bot"}, "body":format!("<!-- codex-review-state:v1 {{\"code_review\":{{\"commit_sha\":\"{}\",\"status\":\"completed\",\"has_any_findings\":{},\"has_unresolved_findings\":{}}}}} -->", c.to_string().repeat(40), findings, findings)})
    }
    fn run(
        responses: Vec<Result<Value, CallError>>,
        expected: Option<&str>,
    ) -> ((Option<String>, ReviewOutcome), Vec<Vec<String>>) {
        let mut responses: VecDeque<_> = responses.into();
        let mut calls = Vec::new();
        let result = poll(
            "owner/repo",
            3,
            expected,
            Duration::from_secs(60),
            |args, _| {
                calls.push(args.to_vec());
                responses.pop_front().expect("unexpected call")
            },
            |_| {},
        );
        (result, calls)
    }
    #[test]
    fn github_poll_clean_needs_no_request() {
        let ((_, result), calls) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', false)]])),
                Ok(head('a')),
            ],
            None,
        );
        assert_eq!(result.verdict, Some(ReviewVerdict::Pass));
        assert_eq!(calls.len(), 3);
    }
    #[test]
    fn github_poll_stale_requests_once_then_accepts_clean() {
        let ((_, result), calls) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('b', false)]])),
                Ok(json!({})),
                Ok(json!([[receipt('a', false)]])),
                Ok(head('a')),
            ],
            None,
        );
        assert_eq!(result.verdict, Some(ReviewVerdict::Pass));
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.iter().any(|s| s == "POST"))
                .count(),
            1
        );
        assert!(calls[2].contains(&"body=@codex review".to_string()));
    }
    #[test]
    fn github_poll_findings_survive_inline_failure() {
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', true)]])),
                Err(CallError::Transport),
                Ok(head('a')),
            ],
            None,
        );
        assert_eq!(result.verdict, Some(ReviewVerdict::NeedsChanges));
        assert!(result
            .reason
            .unwrap()
            .contains("https://github.com/owner/repo/pull/3"));
    }
    #[test]
    fn github_poll_rejects_head_movement_and_mismatch() {
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', false)]])),
                Ok(head('b')),
            ],
            None,
        );
        assert!(!result.process_success);
        let ((_, result), calls) = run(vec![Ok(head('a'))], Some(&"b".repeat(40)));
        assert!(!result.process_success);
        assert_eq!(calls.len(), 1);
    }
    #[test]
    fn github_poll_rejects_malformed_and_transport_error() {
        for response in [Ok(json!({})), Err(CallError::Transport)] {
            let ((_, result), _) = run(vec![Ok(head('a')), response], None);
            assert!(!result.process_success);
        }
    }
    #[test]
    fn github_poll_deadline_after_sleep_is_reported() {
        let mut calls = 0;
        let (_, result) = poll(
            "owner/repo",
            3,
            None,
            Duration::from_millis(10),
            |_, _| {
                calls += 1;
                Ok(match calls {
                    1 => head('a'),
                    2 => json!([[]]),
                    3 => json!({}),
                    _ => panic!("call after deadline"),
                })
            },
            std::thread::sleep,
        );
        assert_eq!(calls, 3);
        assert_eq!(result.reason.as_deref(), Some("Hosted review timed out"));
        assert!(result.timed_out);
    }
    #[test]
    fn github_poll_ignores_old_disconnect_but_rejects_new_one() {
        let old = json!({"id": 4, "user":{"login":TRUSTED_LOGIN,"type":"Bot"}, "body":"create a codex account and connect"});
        let new = json!({"id": 5, "user":{"login":TRUSTED_LOGIN,"type":"Bot"}, "body":"create a codex account and connect"});
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[old.clone()]])),
                Ok(json!({})),
                Ok(json!([[old.clone(), receipt('a', false)]])),
                Ok(head('a')),
            ],
            None,
        );
        assert_eq!(result.verdict, Some(ReviewVerdict::Pass));
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[old.clone()]])),
                Ok(json!({})),
                Ok(json!([[old, new]])),
            ],
            None,
        );
        assert_eq!(
            result.reason.as_deref(),
            Some("Hosted reviewer is not connected")
        );
    }
    #[test]
    fn github_poll_edited_disconnect_receipt_is_accepted() {
        let old = json!({"id": 1, "updated_at":"old", "user":{"login":TRUSTED_LOGIN,"type":"Bot"}, "body":"create a codex account and connect"});
        let mut updated = receipt('a', false);
        updated["updated_at"] = json!("new");
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[old]])),
                Ok(json!({})),
                Ok(json!([[updated]])),
                Ok(head('a')),
            ],
            None,
        );
        assert_eq!(result.verdict, Some(ReviewVerdict::Pass));
    }
    #[test]
    fn github_poll_refreshed_disconnect_is_terminal() {
        let old = json!({"id": 1, "updated_at":"old", "user":{"login":TRUSTED_LOGIN,"type":"Bot"}, "body":"create a codex account and connect"});
        let mut updated = old.clone();
        updated["updated_at"] = json!("new");
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[old]])),
                Ok(json!({})),
                Ok(json!([[updated]])),
            ],
            None,
        );
        assert_eq!(
            result.reason.as_deref(),
            Some("Hosted reviewer is not connected")
        );
    }
    #[test]
    fn github_poll_diagnostics_identify_stage_and_failure() {
        for (err, text) in [
            (CallError::Spawn, "could not start"),
            (CallError::Exit(Some(17)), "code 17"),
            (CallError::InvalidJson, "invalid response"),
        ] {
            let ((_, result), _) = run(vec![Err(err)], None);
            let reason = result.reason.unwrap();
            assert!(
                reason.contains("head read") && reason.contains(text),
                "{reason}"
            );
        }
        let ((_, result), _) = run(
            vec![Ok(head('a')), Ok(json!([[]])), Err(CallError::Transport)],
            None,
        );
        assert!(result.reason.unwrap().contains("request: request failed"));
    }
    #[test]
    fn github_poll_inline_preserves_spaces_and_escapes_controls_per_comment() {
        let item = |body: &str| json!({"user":{"login":TRUSTED_LOGIN,"type":"Bot"}, "commit_id":"a".repeat(40),"path":"two  spaces.txt","line":42,"body":body});
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', true)]])),
                Ok(json!([[
                    item("title\r\n    indent\tvalue  \\n  \u{1b}\u{2028}\u{202e}"),
                    item("token: Bearer abcdefghijklmnopqrstuvwxyz")
                ]])),
                Ok(head('a')),
            ],
            None,
        );
        let reason = result.reason.unwrap();
        let lines = reason.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 2, "{reason}");
        assert!(
            lines[0].ends_with(
                r"two  spaces.txt:42: title\r\n    indent\tvalue  \\n  \u{1b}\u{2028}\u{202e}"
            ),
            "{reason}"
        );
        assert!(
            lines[1].contains("[REDACTED]") && !reason.contains("abcdefghijklmnopqrstuvwxyz"),
            "{reason}"
        );
    }

    #[test]
    fn github_poll_inline_location_and_unavailability_are_reported() {
        let inline = json!({"user":{"login":TRUSTED_LOGIN,"type":"Bot"}, "commit_id":"a".repeat(40), "path":"src/main.rs", "line":42, "body":"bug"});
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', true)]])),
                Ok(json!([[inline]])),
                Ok(head('a')),
            ],
            None,
        );
        assert!(result.reason.unwrap().contains("src/main.rs:42: bug"));
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', true)]])),
                Err(CallError::Transport),
                Ok(head('a')),
            ],
            None,
        );
        assert!(result
            .reason
            .unwrap()
            .contains("inline findings unavailable"));
    }
    #[test]
    fn github_poll_uses_trusted_current_inline_across_pages() {
        let item = |login: &str, commit: char, body: &str| json!({"user":{"login":login,"type":"Bot"},"commit_id":commit.to_string().repeat(40),"body":body});
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', true)]])),
                Ok(json!([
                    [
                        item(TRUSTED_LOGIN, 'b', "stale"),
                        item("other", 'a', "spoof")
                    ],
                    [item(TRUSTED_LOGIN, 'a', "real finding")]
                ])),
                Ok(head('a')),
            ],
            None,
        );
        let reason = result.reason.unwrap();
        assert!(reason.contains("real finding"));
        assert!(!reason.contains("stale") && !reason.contains("spoof"));
    }
    #[test]
    fn github_poll_untrusted_findings_are_not_in_reason() {
        let spoof = json!({"user":{"login":TRUSTED_LOGIN,"type":"User"}, "commit_id":"a".repeat(40), "body":"spoofed"});
        let ((_, result), _) = run(
            vec![
                Ok(head('a')),
                Ok(json!([[receipt('a', true)]])),
                Ok(json!([[spoof]])),
                Ok(head('a')),
            ],
            None,
        );
        assert_eq!(result.verdict, Some(ReviewVerdict::NeedsChanges));
        assert!(!result.reason.unwrap().contains("spoofed"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn comment(body: &str) -> Value {
        json!({"body": body, "user": {"login": TRUSTED_LOGIN, "type": "Bot"}})
    }
    fn state(extra: &str) -> String {
        format!("<!-- codex-review-state:v1 {extra} -->\nReceipt")
    }

    #[test]
    fn spoofed_summary_and_disconnect_are_ignored() {
        let body = format!(
            "<!-- codex-pull-request-review-summary -->\n{}",
            state(
                r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":false,"has_unresolved_findings":false}}"#
            )
        );
        let spoof = json!({"user":{"login": TRUSTED_LOGIN,"type":"User"},"body":body});
        let disconnect = json!({"user":{"login":"other","type":"Bot"},"body":"create a codex account and connect"});
        assert_eq!(select(&[spoof, disconnect], "abc"), State::Pending);
    }
    #[test]
    fn actual_two_line_summaries_are_recognized() {
        let header = "<!-- codex-pull-request-review-summary -->\n";
        for (findings, expected) in [(false, State::Clean), (true, State::Findings)] {
            let body = format!(
                "{}{}\n\n<details>",
                header,
                state(&format!(
                    r#"{{"code_review":{{"commit_sha":"abc","has_any_findings":{findings},"has_unresolved_findings":{findings},"status":"completed"}},"security_review":{{"commit_sha":null,"has_any_findings":null,"has_unresolved_findings":null,"status":null}}}}"#
                ))
            );
            assert_eq!(select(&[comment(&body)], "abc"), expected);
        }
    }
    #[test]
    fn completed_resolved_review_is_clean_case_insensitively() {
        let comments = vec![comment(&state(
            r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":true,"has_unresolved_findings":false}}"#,
        ))];
        assert_eq!(select(&comments, "ABC"), State::Clean);
    }
    #[test]
    fn unresolved_review_has_findings() {
        let comments = vec![comment(&state(
            r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":true,"has_unresolved_findings":true}}"#,
        ))];
        assert_eq!(select(&comments, "abc"), State::Findings);
    }
    #[test]
    fn stale_or_incomplete_state_is_pending() {
        let stale = comment(&state(
            r#"{"code_review":{"commit_sha":"old","status":"completed","has_any_findings":false,"has_unresolved_findings":false}}"#,
        ));
        let incomplete = comment(&state(
            r#"{"code_review":{"commit_sha":"abc","status":"queued","has_any_findings":false,"has_unresolved_findings":false}}"#,
        ));
        assert_eq!(select(&[stale], "abc"), State::Pending);
        assert_eq!(select(&[incomplete], "abc"), State::Pending);
        assert_eq!(select(&[], "abc"), State::Pending);
    }
    #[test]
    fn pending_connector_answer_is_disconnected() {
        assert_eq!(
            select(
                &[comment("Please CREATE A CODEX ACCOUNT AND CONNECT first")],
                "abc"
            ),
            State::Disconnected
        );
    }
    #[test]
    fn spoofed_login_or_type_is_not_trusted() {
        assert!(!trusted(
            &json!({"user":{"login":TRUSTED_LOGIN,"type":"User"}})
        ));
        assert!(!trusted(
            &json!({"user":{"login":"chatgpt-codex-connector","type":"Bot"}})
        ));
    }
    #[test]
    fn malformed_unknown_version_extra_fields_and_ambiguous_are_invalid() {
        assert_eq!(
            select(&[comment(&state("not-json"))], "abc"),
            State::Invalid
        );
        assert_eq!(
            select(&[comment("<!-- codex-review-state:v2 {} -->")], "abc"),
            State::Invalid
        );
        assert_eq!(
            select(
                &[comment(&state(
                    r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":false,"has_unresolved_findings":false,"extra":1}}"#
                ))],
                "abc"
            ),
            State::Invalid
        );
        let one = comment(&state(
            r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":false,"has_unresolved_findings":false}}"#,
        ));
        assert_eq!(select(&[one.clone(), one], "abc"), State::Invalid);
    }
    #[test]
    fn contradictory_flags_are_invalid_and_security_review_is_ignored() {
        assert_eq!(
            select(
                &[comment(&state(
                    r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":false,"has_unresolved_findings":true}}"#
                ))],
                "abc"
            ),
            State::Invalid
        );
        assert_eq!(
            select(
                &[comment(&state(
                    r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":false,"has_unresolved_findings":false},"security_review":{"status":"failed"}}"#
                ))],
                "abc"
            ),
            State::Clean
        );
    }
    #[test]
    fn marker_must_be_leading_after_whitespace() {
        let body = format!(
            "Receipt\n{}",
            state(
                r#"{"code_review":{"commit_sha":"abc","status":"completed","has_any_findings":false,"has_unresolved_findings":false}}"#
            )
        );
        assert_eq!(select(&[comment(&body)], "abc"), State::Pending);
    }
}

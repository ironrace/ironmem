use serde::Deserialize;
use serde_json::Value;

const TRUSTED_LOGIN: &str = "chatgpt-codex-connector[bot]";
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
        let trimmed = body.trim_start();
        if trimmed.starts_with(MARKER_PREFIX) {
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

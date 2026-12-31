//! Write-time secret scrubbing and length bounding for lineage content.
//!
//! Lineage records embed gate output — test failures, stack traces, command
//! stderr — which can contain tokens, credentials, and environment values.
//! Per the design spec's *Secret handling on the lineage write path* section,
//! no existing module does this at write time: `sanitize::sanitize_content`
//! only validates non-emptiness and length, `search/sanitizer.rs` handles
//! *query* degradation, and `config.rs::redacts_sensitive_content` is a
//! **read-time** MCP output mode, not a write-time guard. Content written to
//! a drawer today is persisted verbatim. This module is the write-time guard
//! the spec calls for — new work, not reuse.
//!
//! The approach is layered, in the order applied:
//!
//! 1. A handful of specific, high-confidence patterns for recognizable
//!    credential shapes (bearer tokens, GitHub/Slack/AWS-style tokens, JWTs).
//! 2. `KEY=value`/`KEY: value`-style assignments where the key name itself
//!    names a credential (`API_KEY`, `AUTH_TOKEN`, `DB_PASSWORD`, ...) — the
//!    key is kept (it's useful diagnostic context) and only the value is
//!    redacted.
//! 3. A generic high-entropy scan over any remaining long alphanumeric-ish
//!    token, to catch secret-shaped strings that don't match a known prefix.
//!
//! None of this is claimed to be exhaustive — secret scanning never is — but
//! it directly covers the shapes named in the spec ("bearer tokens, common
//! API-key patterns, high-entropy secret-looking strings") and errs toward
//! over-redaction rather than under-redaction, which is the safe direction
//! for content bound for long-lived memory.

use regex::{Captures, Regex};
use std::sync::LazyLock;

/// Placeholder substituted for anything this module redacts.
const REDACTED: &str = "[REDACTED]";

static BEARER_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{8,}").unwrap());

/// HTTP Basic credentials, including short user/password base64 encodings.
static BASIC_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bBasic\s+[A-Za-z0-9+/=]{8,}").unwrap());

/// GitHub personal-access/OAuth/server/refresh token prefixes:
/// `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, and fine-grained personal access
/// tokens (`github_pat_`, whose body holds `_`).
static GITHUB_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{22,})\b").unwrap()
});

/// AWS access key ids (`AKIA...`) and STS session key ids (`ASIA...`).
static AWS_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").unwrap());

/// Slack bot/user/app/refresh tokens.
static SLACK_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b").unwrap());

/// A JSON Web Token: three base64url segments separated by `.`.
static JWT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bey[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b").unwrap()
});

/// `KEY=value` / `KEY: value` assignments where the identifier names a
/// credential. Case-insensitive so `api_key`, `API_KEY`, and `apiKey` all
/// match. The key name is captured separately from the value so the
/// replacement can keep it — "API_KEY=[REDACTED]" is a useful diagnostic
/// line; blanking the whole thing is not.
/// [`BARE_VALUE_RE`] matches the value.
static ASSIGNMENT_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:export\s+)?[A-Za-z][A-Za-z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|PWD|CREDENTIAL)[A-Za-z0-9_]*\s*(?:=>|[:=])\s*"#,
    )
    .unwrap()
});

/// The same with a quoted key, as in JSON, which can itself be in a string.
/// Only for a quoted value: a number or an object is no credential, and what
/// follows it in minified JSON would be lost. Not part of [`looks_secret`].
static QUOTED_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?P<prefix>\\?["'][A-Za-z0-9_.-]*(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|PWD|CREDENTIAL)[A-Za-z0-9_-]*\\?["']\s*(?:=>|[:=])\s*)(?:\\"(?:[^"\\\r\n]|\\\\\\\\|\\\\\\"|\\{1,2}[^"\\\r\n])*\\"|\\"(?:[^"\\\r\n]|\\[^"\r\n])*\\"|"(?:[^"\\\r\n]|\\[^\r\n])*"|'(?:[^'\\\r\n]|\\[^\r\n])*'|"[^"\r\n]*"|'[^'\r\n]*')"#,
    )
    .unwrap()
});

/// Scan bare keys separately, after prefixed assignments. Match just the
/// prefix so an outer label cannot consume the key in `secret: KEY = value`.
static BARE_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|PWD|CREDENTIAL)(?:_[A-Za-z0-9_]+)?\s*(?:=>|[:=])\s*"#,
    )
    .unwrap()
});
/// The value of an assignment. It alternates a double-quoted or single-quoted run before falling
/// back to a bare `\S+`: without the quoted alternatives, `PASSWORD="hello
/// world"` would only match up to the first space (`"hello`), leaving
/// ` world"` — the rest of the secret — in the output untouched. Quoting is
/// the only reliable signal this module has for "the value contains
/// whitespace"; an unquoted multi-word value has no such marker and is out
/// of scope here.
///
/// A quoted value can hold escaped quotes. If its last quote is an escaped one,
/// it is read as if a backslash were an ordinary character. In JSON that is
/// itself in a string, three backslashes escape a quote and four are one.
static BARE_VALUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:\\"(?:[^"\\\r\n]|\\\\\\\\|\\\\\\"|\\{1,2}[^"\\\r\n])*\\"\S*|\\"(?:[^"\\\r\n]|\\[^"\r\n])*\\"\S*|"(?:[^"\\\r\n]|\\[^\r\n])*"|'(?:[^'\\\r\n]|\\[^\r\n])*'|"[^"\r\n]*"|'[^'\r\n]*'|\S+)"#).unwrap()
});

/// Whether a key before two colons is part of a Rust path: a type, or a module
/// or function after other parts of the path. `name=db_password::value`, as in
/// a workflow command, is not.
fn is_rust_path(text: &str, start: usize, key: &str) -> bool {
    text[..start].ends_with("::")
        || key.starts_with(|c: char| c.is_ascii_uppercase())
            && key.contains(|c: char| c.is_ascii_lowercase())
}

fn redact_assignments(text: &str) -> Option<String> {
    let mut out = String::new();
    let (mut copied, mut from) = (0, 0);
    while let Some(key) = ASSIGNMENT_KEY_RE.find_at(text, from) {
        from = key.end();
        let rest = &text[key.end()..];
        if key.as_str().ends_with(':') && rest.starts_with(':') {
            // What follows a Rust path can still be a credential.
            if is_rust_path(text, key.start(), key.as_str()) {
                continue;
            }
        }
        let Some(value) = BARE_VALUE_RE.find(rest) else {
            continue;
        };
        out.push_str(&text[copied..key.end()]);
        out.push_str(REDACTED);
        copied = nested_value_end(text, key.end(), key.end() + value.end());
        from = copied;
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// Where the value at `start..end` ends if it holds the key of another
/// credential, as in `API_KEY: DB_PASSWORD = value`. The value of that key can
/// go on after the end. Redacting only the key would leave it in the text.
fn nested_value_end(text: &str, start: usize, mut end: usize) -> usize {
    static KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|PWD|CREDENTIAL)[A-Za-z0-9_]*\s*(?:=>|[:=])\s*",
        )
        .unwrap()
    });
    let mut from = start;
    while let Some(key) = KEY_RE.find_at(text, from) {
        if key.start() >= end {
            break;
        }
        from = key.end();
        let rest = &text[key.end()..];
        // Without a quote it ends where the outer value does, at a space.
        if key.end() < end && !rest.starts_with(['"', '\'', '\\']) {
            continue;
        }
        if let Some(value) = BARE_VALUE_RE.find(rest) {
            end = end.max(key.end() + value.end());
        }
    }
    end
}

fn redact_bare_assignments(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut copied = 0;
    for key in BARE_KEY_RE.find_iter(text) {
        let rest = &text[key.end()..];
        if key.as_str().ends_with(':') && rest.starts_with(':') {
            // Also ambiguous without a prefix, unless it is itself a value.
            let assigned = text[..key.start()].ends_with('=');
            if !assigned || is_rust_path(text, key.start(), key.as_str()) {
                continue;
            }
        }
        let Some(value) = BARE_VALUE_RE.find(rest) else {
            continue;
        };
        // Redact the union of overlapping values, including quoted text.
        if key.end() >= copied {
            out.push_str(&text[copied..key.end()]);
            out.push_str(REDACTED);
        }
        copied = copied.max(key.end() + value.end());
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// Candidate tokens for the generic high-entropy scan: 20+ characters drawn
/// from the alphabet real secrets are usually encoded in (base64/base64url).
///
/// `=` is deliberately excluded from this class entirely (earlier revisions
/// of this pattern included it, for base64 padding). Including it let a
/// `KEY=value` assignment whose key name doesn't match [`ASSIGNMENT_KEY_RE`]'s
/// known-credential vocabulary merge into one candidate spanning both the key
/// name and the value — including a trailing `=*` after the body class has
/// the same failure mode, since it greedily swallows the assignment's own
/// `=` delimiter as if it were padding, re-merging the two. Shannon entropy
/// is an average over the whole candidate, so a long, low-diversity key name
/// dilutes a genuinely high-entropy value below
/// [`ENTROPY_THRESHOLD_BITS_PER_CHAR`] and the secret escapes redaction
/// entirely. Excluding `=` unconditionally splits the two into separate
/// candidates, each scored on its own; [`is_low_signal_token`] then exempts
/// the key-name candidate via its identifier-shape check so a bare config key
/// isn't itself flagged as a secret. The cost is cosmetic: trailing `==`
/// base64 padding on an otherwise-redacted secret is left in the output
/// rather than folded into `[REDACTED]`.
///
/// Home paths are private even when short or repetitive. Match them before
/// the generic candidate so the entire location is removed in one pass.
static ENTROPY_CANDIDATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?P<boundary>^|[^A-Za-z0-9+/_.-])(?:/+(?:Users|home)/[^\s"'<>]+)|[A-Za-z0-9+/_.-]{20,}"#,
    )
    .unwrap()
});

/// Shannon-entropy floor (bits/char) for the generic scan to redact a
/// candidate token. Tuned so ordinary prose and identifiers stay under it
/// while base64-ish secret material clears it; see `tests` for calibration
/// examples on both sides.
const ENTROPY_THRESHOLD_BITS_PER_CHAR: f64 = 3.6;

/// A URL's userinfo when it carries a password (`scheme://user:password@`):
/// the scheme and host are kept, the whole userinfo redacted, since the user
/// can be a token too (`x-access-token:…`, or a token with any password). A
/// user with no password (`ssh://git@host`) is no credential and is left
/// alone.
///
/// Neither part may hold what RFC 3986 keeps out of userinfo (whitespace,
/// `/ ? # " < > \ ^ ` { | } [ ]`), so a URL with an unrelated `@` later on
/// (`"http://localhost:8080","admin":"ops@example.com"`, or `?email=bob@…`)
/// is not taken for one. The password may hold a raw `@`, and the match runs
/// to the authority's last one, so `user:p@ss@host` leaks no `ss`. `,` and
/// `)` stay allowed (a password may hold them), which over-redacts a URL
/// ending at one before an unrelated `user@host`: the safe direction.
static URL_PASSWORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?P<prefix>[a-z][a-z0-9+.-]*://)[^\s/?#@:"<>\\^`{|}\[\]]*:[^\s/?#"<>\\^`{|}\[\]]+@"#,
    )
    .unwrap()
});

/// Where to look for the next match after one, as an offset into it. A match
/// can start inside another and end after it. Offsets skip only the starts
/// whose match would end where this one does, which keeps hostile text from
/// costing quadratic time.
type NextStart = fn(&str) -> usize;

/// Each of these ends in one run of characters. Only a prefix (`github_pat_`
/// is the longest) that starts at the very end of the run can reach past it.
const IN_LAST_RUN: NextStart = |found| found.len().saturating_sub(16).max(1);

/// The credential shapes above without what a dropped hidden character can
/// take away: the word boundary around a secret and the space inside one.
/// Every match starts with an ASCII character.
static UNBOUNDED_RES: LazyLock<Vec<(Regex, NextStart)>> = LazyLock::new(|| {
    let shapes: [(&str, NextStart); 8] = [
        (r"(?i-u:Bearer)\s*[A-Za-z0-9._~+/=-]{8,}", IN_LAST_RUN),
        (r"(?i-u:Basic)\s*[A-Za-z0-9+/=]{8,}", IN_LAST_RUN),
        (
            r"gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{22,}",
            IN_LAST_RUN,
        ),
        (r"(?:AKIA|ASIA)[0-9A-Z]{16,}", IN_LAST_RUN),
        (r"xox[baprs]-[A-Za-z0-9-]{10,}", IN_LAST_RUN),
        (r#"/+(?:Users|home)/[^\s"'<>]+"#, IN_LAST_RUN),
        (
            r"ey[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            |found| found.find('.').unwrap_or(1),
        ),
        // A scheme holds no `@`, so none starts inside a match.
        (
            r#"(?i-u:[a-z][a-z0-9+.-]*)://[^\s/?#@:"<>\\^`{|}\[\]]*:[^\s/?#"<>\\^`{|}\[\]]+@"#,
            str::len,
        ),
    ];
    shapes
        .into_iter()
        .map(|(pattern, next)| (Regex::new(pattern).unwrap(), next))
        .collect()
});

/// [`BARE_KEY_RE`] without its word boundary, and with any suffix.
static UNBOUNDED_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i-u:KEY|TOKEN|SECRET|PASSWORD|PASSWD|PWD|CREDENTIAL)[A-Za-z0-9_]*\\?["']?\s*(?:=>|[:=])\s*"#,
    )
    .unwrap()
});

/// Drop hidden characters, so that no output needs to. Call it before
/// scrubbing, because one can split a secret.
///
/// One can also be all that keeps a secret apart from other text, as in
/// `x<hidden>Bearer ...`, and [`scrub_secrets`] would no longer see that
/// secret. So anything secret-shaped that held or touched a hidden character
/// is redacted here, whether or not it stands alone. So is anything
/// secret-shaped that overlaps it, or part of that secret would be left
/// without the prefix that identifies it. That can redact too much, which is
/// the safe direction.
///
/// Returns the text and whether anything was redacted.
pub(crate) fn strip_hidden(text: &str) -> (String, bool) {
    // A report drops control characters too, which would join what one split.
    let hidden = |c: char| {
        crate::sanitize::is_forgeable_invisible(c) || (c.is_control() && !c.is_whitespace())
    };
    let mut joined = String::with_capacity(text.len());
    let mut gaps = Vec::new();
    for c in text.chars() {
        if hidden(c) {
            gaps.push(joined.len());
        } else {
            joined.push(c);
        }
    }
    if gaps.is_empty() {
        return (joined, false);
    }
    let touches_gap = |start: usize, end: usize| {
        let next = gaps.partition_point(|gap| *gap < start);
        gaps.get(next).is_some_and(|gap| *gap <= end)
    };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    // Everything secret-shaped, and whether a hidden character touched it.
    let mut shapes = Vec::new();
    // The gap can be further back in the word that a match starts in.
    // Matches come in order, so only the text since the last one is read.
    let word_start = |seen: &mut (usize, usize), at: usize| {
        let ended = joined[seen.0..at].trim_end_matches(word).len();
        if ended > 0 {
            seen.1 = seen.0 + ended;
        }
        seen.0 = at;
        seen.1
    };
    for (pattern, next) in UNBOUNDED_RES.iter() {
        let mut from = 0;
        let mut seen = (0, 0);
        while let Some(found) = pattern.find_at(&joined, from) {
            let touched = touches_gap(word_start(&mut seen, found.start()), found.end());
            shapes.push((found.range(), touched));
            from = joined.floor_char_boundary(found.start() + next(found.as_str()));
            from = from.max(found.start() + 1);
        }
    }
    let mut shared_end = 0;
    let mut seen = (0, 0);
    for key in UNBOUNDED_KEY_RE.find_iter(&joined) {
        let rest = &joined[key.end()..];
        let quoted = rest.starts_with(['"', '\'']);
        // Several keys can share one value that has no spaces.
        let value_end = if quoted || shared_end < key.end() {
            let Some(value) = BARE_VALUE_RE.find(rest) else {
                continue;
            };
            key.end() + value.end()
        } else {
            shared_end
        };
        if !quoted {
            shared_end = value_end;
        }
        let touched = touches_gap(word_start(&mut seen, key.start()), value_end);
        shapes.push((key.start()..value_end, touched));
    }
    for found in ENTROPY_CANDIDATE_RE.find_iter(&joined) {
        // Its entropy says little, since part of it may be ordinary text.
        if touches_gap(found.start(), found.end()) && !is_low_signal_token(found.as_str()) {
            shapes.push((found.range(), true));
        }
    }
    shapes.sort_by_key(|(range, _)| range.start);
    let mut secrets: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
    for (range, touched) in shapes {
        match secrets.last_mut() {
            Some((last, any)) if range.start < last.end => {
                last.end = last.end.max(range.end);
                *any |= touched;
            }
            _ => secrets.push((range, touched)),
        }
    }
    secrets.retain(|(_, touched)| *touched);
    if secrets.is_empty() {
        return (joined, false);
    }
    let mut out = String::with_capacity(joined.len());
    let mut copied = 0;
    for (range, _) in secrets {
        out.push_str(&joined[copied..range.start]);
        out.push_str(REDACTED);
        copied = range.end;
    }
    out.push_str(&joined[copied..]);
    (out, true)
}

/// Redact every recognizable credential-shaped substring in `input`.
/// Returns the scrubbed text and whether anything was redacted.
pub fn scrub_secrets(input: &str) -> (String, bool) {
    let (text, quoted) = redact_quoted_keys(input);
    let (text, redacted) = redact_credentials(&text);
    let (text, entropy_redacted) = redact_high_entropy_tokens(&text);
    (text, quoted || redacted || entropy_redacted)
}

/// Whether a check, a command or a name holds something secret-shaped, so it
/// is refused rather than redacted. Stored evidence is judged by this on every
/// read, so matching more would make old rounds unreadable. It does not match
/// a quoted key, which is ordinary in the source of a test.
pub(super) fn looks_secret(input: &str) -> bool {
    redact_credentials(input).1 || redact_high_entropy_tokens(input).1
}

fn redact_quoted_keys(input: &str) -> (String, bool) {
    if !QUOTED_KEY_RE.is_match(input) {
        return (input.to_owned(), false);
    }
    let keep_key = |caps: &Captures<'_>| format!("{}{REDACTED}", &caps["prefix"]);
    let text = QUOTED_KEY_RE.replace_all(input, keep_key);
    (text.into_owned(), true)
}

/// [`scrub_and_bound`] with only the credential shapes (layers 1 and 2, and a
/// URL's password), not the generic high-entropy pass: for git's own stderr,
/// whose paths and ref names (`autopilot/<owner-repo-n>`, a temp directory)
/// that pass would take for secrets, leaving an error that names nothing.
pub fn scrub_credentials_and_bound(input: &str, max_chars: usize) -> ScrubOutcome {
    let (scrubbed, redacted) = scrub_joined(input, |text| {
        let (text, quoted) = redact_quoted_keys(text);
        let (text, redacted) = redact_credentials(&text);
        (text, quoted || redacted)
    });
    bound(scrubbed, redacted, max_chars)
}

/// Layers 1 and 2 of the module doc, plus a URL's password.
fn redact_credentials(input: &str) -> (String, bool) {
    let mut redacted = false;
    let mut text = input.to_string();

    for pattern in [
        &*BEARER_TOKEN_RE,
        &*BASIC_TOKEN_RE,
        &*GITHUB_TOKEN_RE,
        &*AWS_KEY_RE,
        &*SLACK_TOKEN_RE,
        &*JWT_RE,
    ] {
        if pattern.is_match(&text) {
            redacted = true;
            text = pattern.replace_all(&text, REDACTED).into_owned();
        }
    }

    if URL_PASSWORD_RE.is_match(&text) {
        redacted = true;
        text = URL_PASSWORD_RE
            .replace_all(&text, |caps: &Captures<'_>| {
                format!("{}{REDACTED}@", &caps["prefix"])
            })
            .into_owned();
    }

    if let Some(scrubbed) = redact_assignments(&text) {
        redacted = true;
        text = scrubbed;
    }

    if let Some(scrubbed) = redact_bare_assignments(&text) {
        return (scrubbed, true);
    }
    (text, redacted)
}

/// The result of scrubbing and length-bounding one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrubOutcome {
    pub text: String,
    /// Whether [`scrub_secrets`] redacted anything.
    pub redacted: bool,
    /// Whether the scrubbed text exceeded `max_chars` and was cut.
    pub truncated: bool,
}

/// Scrub `input` for secrets, then bound it to `max_chars` characters.
///
/// Scrubbing runs before truncation (not the other way around) so a
/// near-boundary secret is still recognized as a whole token rather than
/// being sliced first and silently surviving as a fragment.
pub fn scrub_and_bound(input: &str, max_chars: usize) -> ScrubOutcome {
    let (scrubbed, redacted) = scrub_joined(input, scrub_secrets);
    bound(scrubbed, redacted, max_chars)
}

/// Scrub `input` as it reads once an output has dropped its hidden characters,
/// which would join what one split. Text without a secret keeps them, for the
/// caller to escape or drop.
pub(crate) fn scrub_joined(input: &str, scrub: fn(&str) -> (String, bool)) -> (String, bool) {
    let (joined, was_hidden) = strip_hidden(input);
    match scrub(&joined) {
        (text, found) if found || was_hidden => (text, true),
        _ => (input.to_owned(), false),
    }
}

/// `scrubbed` cut to `max_chars` characters.
fn bound(scrubbed: String, redacted: bool, max_chars: usize) -> ScrubOutcome {
    let mut chars = scrubbed.chars();
    let bounded: String = chars.by_ref().take(max_chars).collect();
    let truncated = chars.next().is_some();
    ScrubOutcome {
        text: bounded,
        redacted,
        truncated,
    }
}

fn redact_high_entropy_tokens(input: &str) -> (String, bool) {
    let mut redacted = false;
    let out = ENTROPY_CANDIDATE_RE.replace_all(input, |caps: &Captures<'_>| {
        let token = &caps[0];
        if let Some(boundary) = caps.name("boundary") {
            redacted = true;
            format!("{}{REDACTED}", boundary.as_str())
        } else if !is_low_signal_token(token)
            && shannon_entropy_bits_per_char(token) >= ENTROPY_THRESHOLD_BITS_PER_CHAR
        {
            redacted = true;
            REDACTED.to_string()
        } else {
            token.to_string()
        }
    });
    (out.into_owned(), redacted)
}

/// A canonical UUID shape (`8-4-4-4-12` hex groups). A `session_uuid` or
/// `record_id` mentioned in a `why_failed`/`approach` narrative (e.g. "the IC
/// session `<uuid>` crashed mid-turn") would otherwise clear the entropy
/// threshold — a plain UUID computes to roughly 4.06 bits/char, above
/// [`ENTROPY_THRESHOLD_BITS_PER_CHAR`] — and be redacted as if it were a
/// secret. That destroys exactly the session-correlation data
/// `dispatch_state`/`lineage`'s crash-recovery design depends on, so this
/// shape is exempted the same way hex and decimal runs are.
static UUID_SHAPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
        .unwrap()
});

/// A relative Rust source location can clear the entropy threshold solely
/// because the candidate spans multiple directories. Require a conventional
/// root and lowercase names, never an absolute path or arbitrary slash-delimited
/// token. The candidate can include sentence punctuation but stops before a
/// line number's colon. Credential patterns have already run at this point.
static RUST_SOURCE_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:crates|src|tests|examples|benches)/(?:[a-z_][a-z_-]*/)*[a-z_]+(?:_e2e)?\.rs\.?$",
    )
    .unwrap()
});

/// Tokens common in benign gate output that would otherwise look
/// "high-entropy" to a naive character-distribution check: plain hex (git
/// SHAs, hashes), plain decimal runs, UUIDs, and plain identifier/config-key
/// names. Excluding them is what lets `commit_sha`-shaped text and
/// `session_uuid`-shaped text survive inside a `why_failed` narrative instead
/// of being redacted as if it were a secret.
fn is_low_signal_token(token: &str) -> bool {
    token.chars().all(|c| c.is_ascii_hexdigit())
        || token.chars().all(|c| c.is_ascii_digit())
        || UUID_SHAPE_RE.is_match(token)
        || is_single_case_identifier(token)
        || RUST_SOURCE_PATH_RE.is_match(token)
}

/// A plain identifier/constant-name shape: only letters, digits, and
/// underscores, with no *mixing* of upper- and lower-case letters.
/// `SCREAMING_SNAKE_CASE` and `plain_snake_case` config-key names fit this
/// shape; real base64/base64url secret material overwhelmingly does not (it
/// mixes case, or uses `+`/`/`/`.` punctuation this check already excludes).
///
/// This exists because [`ENTROPY_CANDIDATE_RE`] no longer merges a
/// `KEY=value` assignment into one candidate (see its doc): a long,
/// ordinary-looking key name can now surface as its own candidate, and such
/// names naturally run 3.9-4+ bits/char — above
/// [`ENTROPY_THRESHOLD_BITS_PER_CHAR`] — purely from using a large,
/// low-repetition alphabet (26 letters + `_`), not because they're secret.
fn is_single_case_identifier(token: &str) -> bool {
    if !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    let has_upper = token.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = token.chars().any(|c| c.is_ascii_lowercase());
    !(has_upper && has_lower)
}

fn shannon_entropy_bits_per_char(s: &str) -> f64 {
    let mut counts = [0usize; 256];
    let mut len = 0usize;
    for b in s.bytes() {
        counts[b as usize] += 1;
        len += 1;
    }
    if len == 0 {
        return 0.0;
    }
    let len_f = len as f64;
    counts.iter().filter(|&&c| c > 0).fold(0.0, |acc, &c| {
        let p = c as f64 / len_f;
        acc - p * p.log2()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ruby_style_pair_is_redacted_even_with_a_hidden_character_in_its_key() {
        for (case, key) in [
            "'pass\u{200B}word'",
            "'password'",
            "password",
            "db_password",
        ]
        .into_iter()
        .enumerate()
        {
            let text = strip_hidden(&format!("{key} => 'abc defgh' end")).0;
            let (clean, _) = scrub_secrets(&text);
            assert!(
                !clean.contains("defgh") && clean.ends_with(" end"),
                "case {case}"
            );
        }
    }

    #[test]
    fn a_rust_path_is_no_credential_but_can_lead_to_one() {
        let path = "auth::refresh_token::rejects_expired";
        assert_eq!(scrub_secrets(path), (path.to_owned(), false));
        let (clean, _) = scrub_secrets("auth::refresh_token::db_password=abcdefgh end");
        assert!(!clean.contains("defgh") && clean.ends_with(" end"));
    }

    #[test]
    fn text_right_after_an_escaped_quote_is_redacted_too() {
        for (case, key) in ["password", "db_password"].into_iter().enumerate() {
            let (clean, _) = scrub_secrets(&format!(r#"{key}=\"abc\"defgh end"#));
            assert!(
                !clean.contains("defgh") && clean.ends_with(" end"),
                "case {case}"
            );
        }
    }

    #[test]
    fn a_quoted_key_names_a_credential_too() {
        for (case, text) in [
            r#"{"password":"abcdefgh"} end"#,
            r#"{'db_password' : 'abc defgh'} end"#,
            r#"{\"api_key\":\"abcdefgh\"} end"#,
            r#"{\"api_key\":\"abc defgh\"} end"#,
            r#"{"password":"abc\"defgh"} end"#,
            r#"{"password":"abc\" defgh \\"} end"#,
            r#"password='abc\' defgh' end"#,
            r#"{\"api_key\":\"abc\\\" defgh\"} end"#,
            r#"password=\"abc\\\\\\\" defgh\" end"#,
            r#"password="abc defgh\" end"#,
        ]
        .into_iter()
        .enumerate()
        {
            let (clean, redacted) = scrub_secrets(text);
            assert!(redacted && !clean.contains("defgh"), "case {case}");
            assert!(clean.ends_with(" end"), "case {case}");
        }
        // A number or an object is none, nor is what follows it.
        for text in [
            r#"{"max_tokens":4096,"b":1}"#,
            r#"json!({"key": {"a": 1}})"#,
        ] {
            assert_eq!(scrub_secrets(text), (text.to_owned(), false));
        }
        // It does not make a check unsafe to run or to read back.
        assert!(!looks_secret(r#"json!({"key": "value"})"#));
    }

    #[test]
    fn hidden_characters_neither_split_nor_hide_the_start_of_a_secret() {
        // Built here so that no scanner takes it for a real key.
        let body: String = ('a'..='r')
            .zip('2'..='9')
            .flat_map(|(a, b)| [a, b])
            .collect();
        let (head, tail) = (format!("ghp{}{body}", '_'), body.to_uppercase());
        // Name the case, not its text: a failure must not print a secret.
        for (case, text) in [
            "x\u{200b}Bearer abcdefgh1234 end".to_string(),
            "Bea\u{200b}rer abcdefgh1234 end".to_string(),
            format!("{head}\u{200b}{tail} end"),
            format!("{head}\u{200b}{tail} x\u{200b}Bearer abcdefgh1234 end"),
            "\u{200b}x\u{200b}\u{200b}Bearer abcdefgh1234\u{200b} end".to_string(),
            "Bearer mnopqrst\u{200b}Bearer abcdefgh end".to_string(),
            "x\u{200b}Bearer\u{200b}abcdefgh end".to_string(),
            "x\u{200b}Bea\u{200b}rer\u{200b}abcdefgh end".to_string(),
            "9\u{200b}my_password\u{200b}=\u{200b}abcdefgh end".to_string(),
            "x\u{200b}/Us\u{200b}ers/abcdefgh end".to_string(),
            "Bea\u{0}rer abcdefgh1234 end".to_string(),
            "x\u{1b}Bea\u{180b}rer\u{7f}abcdefgh end".to_string(),
            "x\u{200b}KEY=\"1 2\u{200b}KEY=3\"abcdefgh end".to_string(),
            "TO\u{200b}KEN: Bearer abcdefgh1234 end".to_string(),
            "TO\u{200b}KEN: Basic abcdefgh1234 end".to_string(),
            "{\"pass\u{200b}word\":\"abcdefgh\"} end".to_string(),
            format!("{}\u{200b}X end", ["AKIA", "MNOPQRST", "UVWXYZ23"].concat()),
        ]
        .into_iter()
        .enumerate()
        {
            let (text, unbounded) = strip_hidden(&text);
            let (clean, found) = scrub_secrets(&text);
            assert!(
                (found || unbounded) && clean.ends_with(" end"),
                "case {case}"
            );
            for part in [
                "abcdefgh",
                "mnopqrst",
                "MNOPQRST",
                &body[..8],
                &tail[..8],
                "\u{200b}",
            ] {
                assert!(!clean.contains(part), "case {case}");
            }
        }
        assert_eq!(strip_hidden("so\u{ad}ft words").0, "soft words");
        // Every way to place hidden characters in one short credential.
        let sample = "xBearerabcdefgh";
        for places in 0..1u32 << (sample.len() - 1) {
            let mut text = String::new();
            for (at, c) in sample.chars().enumerate() {
                text.push(c);
                if places >> at & 1 == 1 {
                    text.push('\u{200b}');
                }
            }
            // With none, it is one ordinary word.
            let (clean, _) = strip_hidden(&text);
            assert_eq!(clean.contains("abcdefgh"), places == 0, "case {places}");
        }
    }

    #[test]
    fn hostile_text_with_hidden_characters_stays_cheap() {
        let started = std::time::Instant::now();
        for unit in [
            "a\u{200b}",
            "KEY=\u{200b}",
            "key\u{200b}=a",
            "'key='\u{200b}",
            "KEY=\u{200b}'",
            "KEY\u{200b}",
            "a://\u{200b}:",
            "Bearer\u{200b}",
            "Bearer \u{200b}",
            "ey\u{200b}",
            "ey\u{200b}aaaaaaaaaaa.",
            "/home/\u{200b}",
            "xoxb-\u{200b}",
        ] {
            strip_hidden(&unit.repeat((64 << 10) / unit.len()));
        }
        // One long word of secret shapes, with a hidden character before it.
        let unit = format!("{}{}_", ["AK", "IA"].concat(), "A".repeat(16));
        strip_hidden(&format!("\u{200b}{}", unit.repeat((8 << 20) / unit.len())));
        // It takes well under a second here. Quadratic work took over 40 s.
        assert!(started.elapsed().as_secs() < 20);
    }

    #[test]
    fn review_locations_survive_the_entropy_scan() {
        let reason = "In crates/ironmem/src/autopilot/advance.rs:1064, \
                      review::unposted_follow_ups calls module::function. \
                      See src/autopilot/process_tree.rs.";
        assert_eq!(scrub_secrets(reason), (reason.into(), false));
    }

    #[test]
    fn review_locations_do_not_exempt_credentials_or_home_paths() {
        let file = "crates/ironmem/src/autopilot/advance.rs";
        for secret in [
            format!("/Users/alice/{file}"),
            format!("/home/alice/{file}"),
            "src/autopilot/aZ9vF8edpKg2wM7cR4qx.rs".into(),
            "src/autopilot/ghp_abcdefghijklmnopqrst.rs".into(),
            "Bearer abcdefghijklmnop".into(),
            "API_KEY=hidden".into(),
            "https://alice:hunter2@example.org".into(),
        ] {
            let (out, redacted) = scrub_secrets(&format!("{file}:1064 {secret}"));
            assert!(redacted && out.starts_with(file));
            for sensitive in ["alice", "aZ9vF8", "abcdefghijklmnop", "hidden", "hunter2"] {
                assert!(!out.contains(sensitive));
            }
        }
    }

    #[test]
    fn review_locations_include_end_to_end_tests() {
        for path in [
            "crates/ironmem/tests/autopilot_advance_e2e.rs",
            "crates/ironmem/tests/autopilot_remediate_e2e.rs",
        ] {
            assert_eq!(scrub_secrets(path), (path.into(), false));
        }
    }

    #[test]
    fn bare_credential_assignments_take_priority_over_source_locations() {
        for prefix in [
            "PASSWORD=",
            "PASSWORD_VALUE=",
            "TOKEN_VALUE=",
            "TOKEN: ",
            "KEY=",
            "SECRET=",
            "PWD=",
            "PASSWD=",
            "CREDENTIAL=",
        ] {
            for path in [
                "src/autopilot/process_tree.rs",
                "crates/ironmem/src/autopilot/advance.rs",
            ] {
                assert_eq!(
                    scrub_secrets(&format!("{prefix}{path}")),
                    (format!("{prefix}{REDACTED}"), true)
                );
            }
        }
    }

    #[test]
    fn short_home_paths_are_private_even_below_the_entropy_threshold() {
        for path in ["/home/bob/src/a.rs", "/Users/alice/src/a.rs"] {
            assert_eq!(scrub_secrets(path), (REDACTED.into(), true));
        }
    }

    #[test]
    fn rust_paths_do_not_start_assignments_or_absolute_paths() {
        for path in [
            "module::token::parse",
            "tokenizers::Tokenizer",
            "TokenUsageQuery::default",
            "src/home/mod.rs:55",
        ] {
            assert_eq!(scrub_secrets(path), (path.into(), false));
        }
    }

    #[test]
    fn a_credential_key_as_the_value_of_another_does_not_hide_its_value() {
        for (case, text) in [
            "API_KEY: DB_PASSWORD = hunter2",
            "API_KEY: DB_PASSWORD= hunter2",
            "API_KEY=DB_PASSWORD: \"hunter2 x\"",
            "API_KEY: (DB_PASSWORD = hunter2",
            "API_KEY: PASSWORD => hunter2",
            "API_KEY: DB_PASSWORD = AUTH_TOKEN = hunter2",
            "a API_KEY: DB_PASSWORD = AUTH_TOKEN: hunter2 b",
            "API_KEY: DB_PASSWORD=\"first hunter2\"",
            "API_KEY: DB_PASSWORD='first hunter2'",
            "API_KEY: x,DB_PASSWORD=\\\"first hunter2\\\"",
            "API_KEY: PASSWORD=\"first hunter2\"",
            "API_KEY: DB_PASSWORD=AUTH_TOKEN=\"first hunter2\"",
        ]
        .into_iter()
        .enumerate()
        {
            let (out, redacted) = scrub_secrets(text);
            assert!(redacted && !out.contains("hunter2"), "case {case}");
        }
        // Workflow commands separate with two colons.
        for key in [
            "DB_PASSWORD",
            "db_password",
            "accessToken",
            "password",
            "TOKEN",
        ] {
            let (out, _) = scrub_secrets(&format!("::set-output name={key}::hunter2"));
            assert!(!out.contains("hunter2"), "workflow command with {key}");
        }
        for path in ["auth::refresh_token::expires", "AccessToken::new"] {
            assert_eq!(scrub_secrets(path), (path.into(), false));
        }
        // Ordinary text after a value stays.
        let (out, _) = scrub_secrets("API_KEY: abc = 5, then DB_TOKEN=abc is read");
        assert!(out.contains("= 5, then") && out.ends_with(" is read"));
    }

    #[test]
    fn a_home_file_url_stays_private() {
        let (out, redacted) = scrub_secrets("file:///home/bob/a/a/a/a/a");
        assert!(redacted && !out.contains("bob"));
    }

    #[test]
    fn an_outer_label_cannot_mask_a_nested_secret() {
        for input in [
            "secret: DB_PASSWORD='hello world hidden'",
            "token: API_KEY = hidden",
            concat!("secret: PASSWORD=", "'hello world hidden'"),
            "token: KEY = hidden",
            "TOKEN=SECRET:KEY = hidden",
        ] {
            let (out, redacted) = scrub_secrets(input);
            assert!(redacted && !out.contains("hidden"));
        }
    }

    #[test]
    fn short_basic_credentials_are_scrubbed() {
        for scheme in ["Basic", "basic", "BASIC"] {
            let input = format!("Authorization: {scheme} dTpwYXNz");
            assert_eq!(
                scrub_secrets(&input),
                ("Authorization: [REDACTED]".into(), true)
            );
            assert!(!scrub_credentials_and_bound(&input, 500)
                .text
                .contains("dTpwYXNz"));
        }
    }

    #[test]
    fn redacts_bearer_token() {
        // Deliberately generic — no known vendor prefix (Stripe's
        // `sk_live_`/`sk_test_`, etc.) so this fixture can't be mistaken for
        // a real credential by a source-level scanner such as GitHub's push
        // protection. `BEARER_TOKEN_RE` doesn't care about vendor shape, only
        // "Bearer " followed by a long-enough token, so this still exercises
        // it fully.
        let fake_token = "test-fixture-bearer-token-not-a-real-secret-0011223344";
        let input = format!("curl failed: Authorization: Bearer {fake_token}");
        let (out, redacted) = scrub_secrets(&input);
        assert!(redacted);
        assert!(!out.contains(fake_token));
        assert!(out.contains(REDACTED));
    }

    #[test]
    fn redacts_github_token() {
        let input =
            "git push failed: remote rejected token ghp_1234567890abcdefghijklmnopqrstuvwxyz";
        let (out, redacted) = scrub_secrets(input);
        assert!(redacted);
        assert!(!out.contains("ghp_1234567890abcdefghijklmnopqrstuvwxyz"));
    }

    #[test]
    fn redacts_aws_access_key() {
        let (out, redacted) = scrub_secrets("AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE in env dump");
        assert!(redacted);
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn redacts_slack_token() {
        // Same reasoning as the bearer-token fixture above: the "xoxb-"
        // vendor prefix is itself split across the concatenation boundary.
        let fake_token = format!("{}{}", "xox", "b-FAKE1234567890abcdefghijklmnop");
        let (out, redacted) = scrub_secrets(&format!("posted with {fake_token}"));
        assert!(redacted);
        assert!(!out.contains(&fake_token));
    }

    #[test]
    fn redacts_jwt() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dGhpc19pc19hX2Zha2Vfc2ln";
        let (out, redacted) = scrub_secrets(&format!("Authorization header was: {jwt}"));
        assert!(redacted);
        assert!(!out.contains(jwt));
    }

    #[test]
    fn redacts_credential_assignment_value_but_keeps_the_key_name() {
        let (out, redacted) = scrub_secrets("export API_KEY=abcd1234efgh5678ijkl\nother=fine");
        assert!(redacted);
        assert!(out.contains("API_KEY="));
        assert!(!out.contains("abcd1234efgh5678ijkl"));
    }

    #[test]
    fn redacts_password_assignment_case_insensitively() {
        let (out, redacted) = scrub_secrets("db_password: Sup3rSecretValue!!");
        assert!(redacted);
        assert!(out.contains("db_password:"));
        assert!(!out.contains("Sup3rSecretValue!!"));
    }

    #[test]
    fn redacts_generic_high_entropy_token_with_no_known_prefix() {
        let secret = "Qz7mK2pL9xVw4tRn8sYb1cJd6fHg3eUi0oAq5zXk";
        let (out, redacted) = scrub_secrets(&format!("leaked value: {secret}"));
        assert!(
            redacted,
            "a long mixed-case+digit token should trip the entropy scan"
        );
        assert!(!out.contains(secret));
    }

    #[test]
    fn does_not_redact_a_git_commit_sha() {
        let sha = "a1b2c3d4e5f6789012345678901234567890abcd";
        let (out, redacted) = scrub_secrets(&format!("failed after commit {sha}"));
        assert!(
            !redacted,
            "a plain hex commit sha must not be treated as a secret"
        );
        assert!(out.contains(sha));
    }

    #[test]
    fn does_not_redact_ordinary_prose() {
        let input = "cargo test failed: assertion `left == right` failed\n  left: 3\n right: 4";
        let (out, redacted) = scrub_secrets(input);
        assert!(!redacted);
        assert_eq!(out, input);
    }

    #[test]
    fn scrub_and_bound_truncates_after_scrubbing() {
        let long = "x".repeat(50);
        let outcome = scrub_and_bound(&long, 10);
        assert_eq!(outcome.text.chars().count(), 10);
        assert!(outcome.truncated);
        assert!(!outcome.redacted);
    }

    #[test]
    fn scrub_and_bound_reports_no_truncation_when_within_bound() {
        let outcome = scrub_and_bound("short", 10);
        assert_eq!(outcome.text, "short");
        assert!(!outcome.truncated);
    }

    // ── Regression: quoted/multi-word assignment values must be fully
    // redacted, not just their first whitespace-delimited word. ────────────
    #[test]
    fn redacts_a_quoted_multi_word_password_value_in_full() {
        let (out, redacted) = scrub_secrets(r#"DB_PASSWORD="hello world secret""#);
        assert!(redacted);
        assert!(out.contains("DB_PASSWORD="));
        assert!(out.contains(REDACTED));
        assert!(!out.contains("hello"));
        assert!(!out.contains("world"));
        assert!(!out.contains("secret"));
    }

    #[test]
    fn redacts_a_single_quoted_multi_word_token_value_in_full() {
        let (out, redacted) = scrub_secrets("export AUTH_TOKEN='multi word token value'");
        assert!(redacted);
        assert!(out.contains("AUTH_TOKEN="));
        assert!(!out.contains("multi"));
        assert!(!out.contains("word"));
        assert!(!out.contains("token value"));
    }

    // ── Regression: a real secret behind an unrecognized key name must not
    // evade redaction just because a long, low-diversity prefix is merged
    // into the same entropy candidate. ──────────────────────────────────────
    #[test]
    fn redacts_a_secret_behind_a_long_prefix_with_an_unrecognized_key_name() {
        // "VALUE" isn't in ASSIGNMENT_RE's credential vocabulary, so this
        // relies entirely on the fallback entropy scan.
        let prefix = "SOME_VERY_LONG_APPLICATION_CONFIGURATION_ENDPOINT_URL_VALUE";
        let secret = "H9jInyXgBylbrgihjsiyw"; // mixed-case, ~3.88 bits/char alone
        let input = format!("{prefix}={secret}");
        let (out, redacted) = scrub_secrets(&input);
        assert!(
            redacted,
            "a real secret must still be caught even when a long prefix is merged ahead of it"
        );
        assert!(
            !out.contains(secret),
            "the secret value must not survive in the output"
        );
        assert!(
            out.contains(prefix),
            "the low-signal identifier prefix should be left intact for diagnostic context"
        );
    }

    // ── Regression: a session UUID mentioned in narrative text must survive
    // un-redacted — it's exactly the correlation data crash recovery needs. ─
    #[test]
    fn does_not_redact_a_session_uuid_in_prose() {
        let uuid = "11111111-1111-1111-1111-111111111111";
        let input = format!("the IC session {uuid} crashed mid-turn");
        let (out, redacted) = scrub_secrets(&input);
        assert!(
            !redacted,
            "a plain session UUID must not be treated as a secret"
        );
        assert!(out.contains(uuid));
    }

    // ── Regression: splitting the KEY=value entropy candidate (to fix the
    // dilution-evasion bug above) must not turn ordinary identifiers into
    // false-positive redactions. ─────────────────────────────────────────────
    #[test]
    fn does_not_redact_a_long_screaming_snake_case_identifier_on_its_own() {
        let input = "the failing check referenced SOME_VERY_LONG_APPLICATION_CONFIGURATION_ENDPOINT_URL_VALUE in its output";
        let (out, redacted) = scrub_secrets(input);
        assert!(
            !redacted,
            "a plain constant/env-var name must not be treated as a secret"
        );
        assert_eq!(out, input);
    }

    /// git's stderr names paths and refs, which the entropy pass would take
    /// for secrets; the credential scrub keeps them and still redacts the
    /// credential shapes and a URL's `user:password@`.
    #[test]
    fn the_credential_scrub_keeps_paths_and_ref_names_but_not_credentials() {
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let input = format!(
            "fatal: a branch named 'autopilot/ironrace-ironmem-283' already exists in \
             /private/var/folders/lv/sw669d7j7y9cl9x_ynl_qt2c0000gn/T/.tmpEZ6OPq; \
             token {token}; remote https://deploy:hunter2pass@git.example.com/o/r.git"
        );
        let out = scrub_credentials_and_bound(&input, 10_000);
        assert!(out.redacted, "{out:?}");
        for kept in [
            "autopilot/ironrace-ironmem-283",
            "/private/var/folders/lv/sw669d7j7y9cl9x_ynl_qt2c0000gn/T/.tmpEZ6OPq",
            "https://",
            "@git.example.com/o/r.git",
        ] {
            assert!(out.text.contains(kept), "{kept} lost: {}", out.text);
        }
        for gone in [token.as_str(), "hunter2pass", "deploy:"] {
            assert!(!out.text.contains(gone), "{gone} kept: {}", out.text);
        }
        let bounded = scrub_credentials_and_bound(&input, 10);
        assert!(bounded.truncated && bounded.text.chars().count() == 10);
    }

    /// A URL's `user:password@` is a credential wherever it appears.
    #[test]
    fn redacts_a_url_password_in_the_full_scrub_too() {
        let (out, redacted) = scrub_secrets("cloning https://deploy:hunter2@host/r failed");
        assert!(redacted);
        assert!(!out.contains("hunter2"), "{out}");
        assert!(out.contains("https://") && out.contains("@host/r"), "{out}");
    }

    /// `ssh://git@host` names a user, not a password.
    #[test]
    fn keeps_a_url_user_with_no_password() {
        let input = "ssh://git@github.com/o/r and git@github.com:o/r";
        let (out, redacted) = scrub_secrets(input);
        assert!(!redacted, "{out}");
        assert_eq!(out, input);
    }

    /// What a URL's userinfo cannot hold (RFC 3986: no `/ ? # " < > \ ^ `
    /// { | } [ ]`, nor whitespace) ends the match, so a URL followed by an
    /// unrelated `@` elsewhere is not taken for `user:password@`.
    #[test]
    fn a_url_followed_by_an_unrelated_at_sign_is_untouched() {
        for input in [
            r#"{"url":"http://localhost:8080","admin":"ops@example.com"}"#,
            "GET http://localhost:3000?email=bob@example.com 200",
            "see http://localhost:3000 or mail me@x.com",
            "https://github.com/foo:bar@baz",
            "ssh://git@github.com/o/r",
        ] {
            let (out, redacted) = scrub_secrets(input);
            assert!(!redacted, "{input} became {out}");
            assert_eq!(out, input);
        }
    }

    /// Every `user:password@` form is still redacted, through the last `@`
    /// of the authority, so a password holding a raw `@` leaks nothing.
    #[test]
    fn every_url_password_form_is_redacted_in_full() {
        for (input, expected) in [
            ("https://user:p@ss@host/r", "https://[REDACTED]@host/r"),
            ("https://deploy:hunter2@host/r", "https://[REDACTED]@host/r"),
            (
                "postgres://u:p@db:5432/x",
                "postgres://[REDACTED]@db:5432/x",
            ),
            (
                "redis://:s3cret@cache:6379",
                "redis://[REDACTED]@cache:6379",
            ),
            (
                "fatal: unable to access 'https://x:tok@github.com/o/r'",
                "fatal: unable to access 'https://[REDACTED]@github.com/o/r'",
            ),
        ] {
            let (out, redacted) = scrub_secrets(input);
            assert!(redacted, "{input}");
            assert_eq!(out, expected, "{input}");
        }
    }

    /// Two over-redactions are accepted: `,` and `)` may appear in a
    /// password (RFC 3986 sub-delims), so excluding them would leak a
    /// password that holds one. A URL ending at one, followed later by an
    /// unrelated `user@host`, is redacted up to that `@`: losing some text
    /// is the safe direction for a scrub.
    #[test]
    fn a_url_ended_by_a_comma_or_parenthesis_is_over_redacted_by_design() {
        for (input, expected) in [
            (
                "server=http://127.0.0.1:4000,owner=alice@corp.com",
                "server=http://[REDACTED]@corp.com",
            ),
            (
                "[link](http://localhost:8000)@bob",
                "[link](http://[REDACTED]@bob",
            ),
        ] {
            let (out, _) = scrub_secrets(input);
            assert_eq!(out, expected, "{input}");
        }
    }

    /// GitHub's fine-grained personal access tokens (`github_pat_…`), in the
    /// credential-only scrub too, which has no entropy pass to fall back on.
    #[test]
    fn redacts_a_fine_grained_github_token() {
        // Built so no literal token sits in source.
        let token = format!("{}_pat_{}{}", "github", "11ABCDEFG0", "Xy".repeat(20));
        let input = format!("remote: Invalid credentials {token} for o/r");
        let out = scrub_credentials_and_bound(&input, 10_000);
        assert!(out.redacted, "{out:?}");
        assert!(!out.text.contains(&token), "{}", out.text);
        assert!(!out.text.contains("_pat_"), "{}", out.text);
        assert!(out.text.contains("for o/r"), "{}", out.text);
        let (full, _) = scrub_secrets(&input);
        assert!(!full.contains("_pat_"), "{full}");
    }
}

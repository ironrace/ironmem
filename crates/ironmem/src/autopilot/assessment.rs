//! Durable review rounds and checked evidence shared by review, advance and merge.
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::schema::Database;
use crate::error::MemoryError;

use super::focused::{Check, Outcome, Verification};
use super::review::structured::{ReviewerResult, Slot, OPUS_MODEL};
use super::snapshot::SnapshotKey;
use super::tier::{Tier, Trigger};

pub const VERSION: u32 = 1;

/// The decision stored on a round that was retired before anyone judged it.
pub(super) const SUPERSEDED: &str = "superseded snapshot";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Incomplete,
    DeferredBudget,
    Complete,
    Held,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRequest {
    /// A distinct session identity, even when two sessions have the same slot.
    pub role: String,
    pub slot: Slot,
    prompt_fingerprint: String,
    pub model: String,
    config_fingerprint: String,
}

impl ReviewRequest {
    /// Prompt and configuration are fingerprinted before they can reach storage.
    pub fn new(role: &str, slot: Slot, prompt: &str, model: &str, config: &str) -> Self {
        Self {
            role: role.into(),
            slot,
            model: model.into(),
            prompt_fingerprint: format!("{:x}", Sha256::digest(prompt.as_bytes())),
            config_fingerprint: format!("{:x}", Sha256::digest(config.as_bytes())),
        }
    }

    fn valid(&self) -> bool {
        let fingerprint = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        !self.role.is_empty()
            && !self.model.is_empty()
            && fingerprint(&self.prompt_fingerprint)
            && fingerprint(&self.config_fingerprint)
            && (self.slot != Slot::Opus || self.model == OPUS_MODEL)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceIdentity {
    pub provider: String,
    pub repo: String,
    pub pr: u64,
    pub review_id: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewEvidence {
    pub key: SnapshotKey,
    pub request: ReviewRequest,
    pub source: SourceIdentity,
    pub result: ReviewerResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckEvidence {
    pub check: Check,
    pub verification: Verification,
}

/// Persisted before admission so recovery can release the exact batch
/// even after UTC rollover. Started debits must remain charged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBatch {
    pub date: String,
    pub id: String,
}

/// Only launched failures retain a debit. No raw provider output is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFailure {
    pub slot: Slot,
    pub launched: bool,
    pub timed_out: bool,
}

/// Hosted feedback can object to a change but has no independent risk
/// classification and can never fill a local structured reviewer slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedReview {
    pub verdict: super::review::ReviewVerdict,
    pub head: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assessment {
    pub version: u32,
    /// Monotonic concurrency token; settlement requires the last observed revision.
    pub revision: u64,
    pub round: u64,
    pub key: SnapshotKey,
    pub tier: Tier,
    pub reasons: Vec<Trigger>,
    pub required_roles: Vec<ReviewRequest>,
    pub required_checks: Vec<Check>,
    pub state: State,
    pub decision: Option<String>,
    pub missing_or_skipped: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_batch: Option<ReviewBatch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<ReviewFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted: Option<HostedReview>,
    /// Keys point to separately committed records, not copied judgments.
    pub reviews: Vec<String>,
    pub checks: Vec<String>,
}

impl Assessment {
    pub fn new(
        round: u64,
        key: SnapshotKey,
        tier: Tier,
        reasons: Vec<Trigger>,
        required_roles: Vec<ReviewRequest>,
        required_checks: Vec<Check>,
    ) -> Self {
        Self {
            version: VERSION,
            revision: 0,
            round,
            key,
            tier,
            reasons,
            required_roles,
            required_checks,
            state: State::Incomplete,
            decision: None,
            missing_or_skipped: vec![],
            active_batch: None,
            failures: vec![],
            hosted: None,
            reviews: vec![],
            checks: vec![],
        }
    }

    /// A pending round retired because the snapshot moved. Its state is
    /// `Held`, but it was never judged. A crash before the next round is
    /// created can leave it as the latest one.
    pub(super) fn is_superseded(&self) -> bool {
        self.decision.as_deref() == Some(SUPERSEDED)
    }

    /// Whether this round reached a decision of its own.
    pub(super) fn is_settled(&self) -> bool {
        !mutable(self) && !self.is_superseded()
    }

    /// Whether that decision still answers for this snapshot. A round held
    /// only because the PR changed under it does not, if the PR changes back.
    pub(super) fn is_final(&self) -> bool {
        self.is_settled() && !super::coordinator::outdated(self)
    }

    /// Whether it is final with a vote from every required role. A held round
    /// can have votes from only some of them.
    pub(super) fn is_judged(&self) -> bool {
        self.is_final()
            && (self.hosted.is_some() || self.reviews.len() >= self.required_roles.len())
    }

    /// Whether a review of `key` continues this round, or reports its result.
    /// Otherwise it is history. That includes a round of the same snapshot
    /// retired by a crash.
    pub(super) fn resumes(&self, key: &SnapshotKey) -> bool {
        self.key == *key && !self.is_superseded() && (!self.is_settled() || self.is_final())
    }

    pub(super) fn has_votes(&self) -> bool {
        self.hosted.is_some() || !self.reviews.is_empty()
    }
}

pub(super) fn clean(text: &str) -> String {
    super::scrub::scrub_and_bound(
        &super::scrub::strip_hidden(text).0,
        super::lineage::MAX_LINEAGE_FIELD_CHARS,
    )
    .text
}

pub(super) fn hosted_notice(pr: u64) -> String {
    format!("[Hosted evidence truncated. See PR #{pr} review comments for the complete findings.]")
}

// Hosted comments are flattened individually at collection. Preserve whole
// comments that fit, even when an earlier one exceeds the entire allowance.
pub(super) fn hosted_reason(reason: &str, pr: u64, limit: usize) -> String {
    let (text, _) = super::scrub::scrub_secrets(&super::scrub::strip_hidden(reason).0);
    if text.chars().count() <= limit {
        return text;
    }
    let notice = hosted_notice(pr);
    let mut remaining = limit.saturating_sub(notice.chars().count());
    let mut out = String::new();
    for line in text.lines().filter(|s| *s != notice) {
        let size = line.chars().count() + 1;
        if size <= remaining {
            out.push_str(line);
            out.push('\n');
            remaining -= size;
        }
    }
    out.push_str(&notice);
    out
}

fn scrub_review(e: &ReviewEvidence) -> ReviewEvidence {
    ReviewEvidence {
        result: scrub_result(&e.result),
        ..e.clone()
    }
}

/// A reviewer's raw result, made safe to store or report.
pub(super) fn scrub_result(raw: &ReviewerResult) -> ReviewerResult {
    let mut result = raw.clone();
    result.actual_model = clean(&result.actual_model);
    let mut reason = super::scrub::scrub_and_bound(
        &super::scrub::strip_hidden(&result.judgment.reason).0,
        super::lineage::MAX_LINEAGE_FIELD_CHARS,
    );
    if reason.truncated {
        let marker = " [review reason truncated]";
        reason.text = reason
            .text
            .chars()
            .take(super::lineage::MAX_LINEAGE_FIELD_CHARS - marker.len())
            .collect();
        reason.text.push_str(marker);
    }
    result.judgment.reason = reason.text;
    result.judgment.findings.iter_mut().for_each(scrub_finding);
    result
}

pub(super) fn scrub_finding(finding: &mut super::review::structured::Finding) {
    finding.location = clean(&finding.location);
    finding.expected = clean(&finding.expected);
    finding.observed = clean(&finding.observed);
    for text in finding
        .reproduction_steps
        .iter_mut()
        .chain(&mut finding.proposed_checks)
    {
        *text = clean(text);
    }
}

fn invalid(message: &str) -> MemoryError {
    MemoryError::Validation(message.into())
}
fn digest(value: &impl Serialize) -> Result<String, MemoryError> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}
fn round_key(key: &SnapshotKey, round: u64) -> Result<String, MemoryError> {
    Ok(format!(
        "assessment:v1:round:{}",
        digest(&(key.repo.to_ascii_lowercase(), key.issue, key.pr, round))?
    ))
}
fn latest_key(repo: &str, issue: u64, pr: u64) -> Result<String, MemoryError> {
    Ok(format!(
        "assessment:v1:latest:{}",
        digest(&(repo.to_ascii_lowercase(), issue, pr))?
    ))
}
// #460 briefly allowed mixed-case hashed streams. Do not silently start a
// canonical stream when an older spelling has already stored a round.
fn reject_legacy_stream(db: &Database, repo: &str, issue: u64, pr: u64) -> Result<(), MemoryError> {
    db.with_connection(|conn| {
        let mut stmt = conn.prepare("SELECT source_file, content FROM drawers WHERE wing = ?1 AND room = ?2 AND source_file LIKE 'logical:assessment:v1:round:%' AND superseded_by IS NULL AND CASE WHEN json_valid(content) THEN lower(json_extract(content, '$.key.repo')) = lower(?3) AND CAST(json_extract(content, '$.key.issue') AS TEXT) = ?4 AND CAST(json_extract(content, '$.key.pr') AS TEXT) = ?5 ELSE 0 END")?;
        let mut rows = stmt.query(rusqlite::params![super::WING, super::ROOM, repo, issue.to_string(), pr.to_string()])?;
        while let Some(row) = rows.next()? {
            let source: String = row.get(0)?;
            let content: String = row.get(1)?;
            let a: Assessment = serde_json::from_str(&content)?;
            if a.key.repo.eq_ignore_ascii_case(repo) && a.key.issue == issue && a.key.pr == pr {
                let expected = format!("logical:{}", round_key(&a.key, a.round)?);
                if source != expected { return Err(invalid("legacy noncanonical assessment stream requires migration")); }
            }
        }
        Ok(())
    })
}

fn source_claim(source: &SourceIdentity) -> Result<String, MemoryError> {
    let mut canonical = source.clone();
    canonical.repo.make_ascii_lowercase();
    Ok(format!("assessment:v1:source:{}", digest(&canonical)?))
}

fn get<T: DeserializeOwned>(db: &Database, key: &str) -> Result<Option<T>, MemoryError> {
    super::read_current(db, key)?
        .map(|d| {
            serde_json::from_str(&d.content).map_err(|e| {
                // The key is a digest, so it names the record and nothing in it.
                tracing::warn!(record = key, "unreadable Autopilot record");
                e.into()
            })
        })
        .transpose()
}
fn put(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    value: &impl Serialize,
) -> Result<(), MemoryError> {
    super::write_current_tx(tx, key, &serde_json::to_string(value)?)?;
    Ok(())
}
pub(super) fn safe_check(check: &Check) -> bool {
    !super::scrub::looks_secret(&check.name)
        && check.file.as_ref().is_none_or(|file| {
            !super::scrub::looks_secret(&file.path) && !super::scrub::looks_secret(&file.source)
        })
}

fn save(tx: &rusqlite::Transaction<'_>, key: &str, a: &mut Assessment) -> Result<(), MemoryError> {
    a.revision = a
        .revision
        .checked_add(1)
        .ok_or_else(|| invalid("assessment revision overflow"))?;
    put(tx, key, a)
}

fn mutable(a: &Assessment) -> bool {
    matches!(a.state, State::Incomplete | State::DeferredBudget)
}

/// Create exactly one assessment for a monotonically increasing PR round.
pub fn create(db: &Database, a: &Assessment) -> Result<(), MemoryError> {
    if a.required_roles.is_empty()
        || a.version != VERSION
        || a.revision != 0
        || a.round == 0
        || a.state != State::Incomplete
        || a.decision.is_some()
        || a.hosted.is_some()
        || a.active_batch.is_some()
        || !a.failures.is_empty()
        || !a.reviews.is_empty()
        || !a.checks.is_empty()
        // Only what an earlier round stored about lost evidence.
        || a.missing_or_skipped
            .iter()
            .any(|m| !super::coordinator::lost_evidence(m) || clean(m) != *m)
        || a.key.repo.is_empty()
        || a.key.head.is_empty()
        || a.key.pr == 0
        || a.key.issue == 0
        || a.tier < a.key.minimum
    {
        return Err(invalid("invalid initial assessment"));
    }
    for (i, req) in a.required_roles.iter().enumerate() {
        if !req.valid() || a.required_roles[..i].iter().any(|r| r.role == req.role) {
            return Err(invalid("invalid or duplicate review role"));
        }
    }
    if a.required_checks
        .iter()
        .enumerate()
        .any(|(i, c)| !safe_check(c) || a.required_checks[..i].contains(c))
    {
        return Err(invalid("duplicate check"));
    }
    let rk = round_key(&a.key, a.round)?;
    let lk = latest_key(&a.key.repo, a.key.issue, a.key.pr)?;
    db.with_immediate_transaction(|tx| {
        reject_legacy_stream(db, &a.key.repo, a.key.issue, a.key.pr)?;
        if get::<Assessment>(db, &rk)?.is_some()
            || get::<u64>(db, &lk)?.is_some_and(|n| n >= a.round)
        {
            return Err(invalid("assessment round already exists or is stale"));
        }
        put(tx, &rk, a)?;
        put(tx, &lk, &a.round)
    })
}

/// Read the latest round, including an incomplete or deferred one. Legacy
/// reviews are intentionally never converted into assessments.
pub fn latest(
    db: &Database,
    repo: &str,
    issue: u64,
    pr: u64,
) -> Result<Option<Assessment>, MemoryError> {
    db.with_transaction(|_| {
        reject_legacy_stream(db, repo, issue, pr)?;
        let Some(round) = get::<u64>(db, &latest_key(repo, issue, pr)?)? else {
            return Ok(None);
        };
        let rk = format!(
            "assessment:v1:round:{}",
            digest(&(repo.to_ascii_lowercase(), issue, pr, round))?
        );
        let a: Assessment = get(db, &rk)?.ok_or_else(|| invalid("missing latest assessment"))?;
        if a.version != VERSION
            || a.round != round
            || !a.key.repo.eq_ignore_ascii_case(repo)
            || a.key.issue != issue
            || a.key.pr != pr
        {
            return Err(invalid("invalid latest assessment"));
        }
        validate_evidence(db, &a)?;
        Ok(Some(a))
    })
}

/// Read an exact historical round without knowing its snapshot in advance.
pub fn by_round(
    db: &Database,
    repo: &str,
    issue: u64,
    pr: u64,
    round: u64,
) -> Result<Option<Assessment>, MemoryError> {
    db.with_transaction(|_| {
        reject_legacy_stream(db, repo, issue, pr)?;
        let rk = format!(
            "assessment:v1:round:{}",
            digest(&(repo.to_ascii_lowercase(), issue, pr, round))?
        );
        let Some(a) = get::<Assessment>(db, &rk)? else {
            return Ok(None);
        };
        if a.version != VERSION
            || a.round != round
            || !a.key.repo.eq_ignore_ascii_case(repo)
            || a.key.issue != issue
            || a.key.pr != pr
        {
            return Err(invalid("invalid assessment identity"));
        }
        validate_evidence(db, &a)?;
        Ok(Some(a))
    })
}

fn validate_evidence(db: &Database, a: &Assessment) -> Result<(), MemoryError> {
    if a.required_roles.is_empty()
        || a.tier < a.key.minimum
        || a.required_roles.iter().enumerate().any(|(i, role)| {
            !role.valid() || a.required_roles[..i].iter().any(|r| r.role == role.role)
        })
        || a.required_checks
            .iter()
            .enumerate()
            .any(|(i, check)| !safe_check(check) || a.required_checks[..i].contains(check))
        || (mutable(a) && a.decision.is_some())
        || (!mutable(a) && a.decision.as_ref().is_none_or(|d| d.trim().is_empty()))
        || (a.state == State::Complete
            && (a.reviews.len() != a.required_roles.len()
                || a.checks.len() != a.required_checks.len()
                || !a.missing_or_skipped.is_empty()))
    {
        return Err(invalid("invalid assessment state or requirements"));
    }
    let mut seen = std::collections::HashSet::new();
    for id in &a.reviews {
        let e: ReviewEvidence = get(db, id)?.ok_or_else(|| invalid("missing review evidence"))?;
        let expected = format!(
            "assessment:v1:review:{}",
            digest(&(&a.key.repo, a.key.issue, a.key.pr, a.round, &e.request.role))?
        );
        let claim = source_claim(&e.source)?;
        if !seen.insert(id)
            || *id != expected
            || !a.required_roles.contains(&e.request)
            || !e.request.valid()
            || e.key != a.key
            || !e.source.repo.eq_ignore_ascii_case(&a.key.repo)
            || e.source.pr != a.key.pr
            || e.source.commit != a.key.head
            || e.source.provider.is_empty()
            || e.source.review_id.is_empty()
            || e.result.reviewed_sha != a.key.head
            || e.result.slot != e.request.slot
            || e.result.requested_model != e.request.model
            || (e.request.slot == Slot::Opus && e.result.actual_model != OPUS_MODEL)
            || get::<String>(db, &claim)?.as_deref() != Some(id.as_str())
        {
            return Err(invalid("invalid review evidence or source claim"));
        }
    }
    seen.clear();
    for id in &a.checks {
        let e: CheckEvidence = get(db, id)?.ok_or_else(|| invalid("missing check evidence"))?;
        let expected = format!(
            "assessment:v1:check:{}",
            digest(&(&a.key.repo, a.key.issue, a.key.pr, a.round, &e.check))?
        );
        if !seen.insert(id)
            || *id != expected
            || !a.required_checks.contains(&e.check)
            || !safe_check(&e.check)
            || e.verification.key != a.key
            || e.verification.check_digest.as_deref() != Some(e.check.fingerprint().as_str())
            || (a.state == State::Complete
                && matches!(
                    e.verification.outcome,
                    Outcome::Skipped | Outcome::Inconclusive
                ))
            || e.verification.artifact.as_ref().is_some_and(|artifact| {
                artifact.check != e.check
                    || !safe_check(&artifact.check)
                    || artifact
                        .argv
                        .iter()
                        .any(|arg| super::scrub::looks_secret(arg))
            })
        {
            return Err(invalid("invalid check evidence"));
        }
    }
    Ok(())
}

fn load(db: &Database, key: &SnapshotKey, round: u64) -> Result<Assessment, MemoryError> {
    let a: Assessment =
        get(db, &round_key(key, round)?)?.ok_or_else(|| invalid("assessment not found"))?;
    if a.version != VERSION || a.key != *key || a.round != round {
        return Err(invalid("assessment snapshot mismatch"));
    }
    validate_evidence(db, &a)?;
    Ok(a)
}

/// Store a finished result and claim its source identity atomically, globally
/// across rounds. A role can be filled only once.
pub fn record_review(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    e: &ReviewEvidence,
) -> Result<(), MemoryError> {
    if e.key != *key
        || !e.source.repo.eq_ignore_ascii_case(&key.repo)
        || e.source.pr != key.pr
        || e.source.commit != key.head
        || e.result.reviewed_sha != key.head
        || e.result.slot != e.request.slot
        || e.result.requested_model != e.request.model
        || (e.request.slot == Slot::Opus
            && (e.request.model != OPUS_MODEL || e.result.actual_model != OPUS_MODEL))
        || e.source.provider.is_empty()
        || e.source.review_id.is_empty()
    {
        return Err(invalid("review evidence mismatch"));
    }
    let rk = round_key(key, round)?;
    let source = source_claim(&e.source)?;
    let evidence = format!(
        "assessment:v1:review:{}",
        digest(&(&key.repo, key.issue, key.pr, round, &e.request.role))?
    );
    db.with_immediate_transaction(|tx| {
        let mut a = load(db, key, round)?;
        if !mutable(&a)
            || !a.required_roles.contains(&e.request)
            || get::<String>(db, &source)?.is_some()
            || get::<ReviewEvidence>(db, &evidence)?.is_some()
        {
            return Err(invalid(
                "review is duplicate, unrequested, or assessment settled",
            ));
        }
        put(tx, &source, &evidence)?;
        put(tx, &evidence, &scrub_review(e))?;
        a.reviews.push(evidence);
        a.state = State::Incomplete;
        save(tx, &rk, &mut a)
    })
}

pub fn record_check(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    e: &CheckEvidence,
) -> Result<(), MemoryError> {
    record_check_and_clear(db, key, round, e, None)
}

/// As [`record_check`], and drop `marker` from what the round is missing in
/// the same write, so a saved result never looks lost.
pub(super) fn record_check_and_clear(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    e: &CheckEvidence,
    marker: Option<&str>,
) -> Result<(), MemoryError> {
    if !safe_check(&e.check)
        || e.verification.check_digest.as_deref() != Some(e.check.fingerprint().as_str())
        || e.verification.artifact.as_ref().is_some_and(|artifact| {
            !safe_check(&artifact.check)
                || artifact
                    .argv
                    .iter()
                    .any(|arg| super::scrub::looks_secret(arg))
        })
        || e.verification.key != *key
        || e.verification
            .artifact
            .as_ref()
            .is_some_and(|a| a.check != e.check)
    {
        return Err(invalid("verification snapshot or check mismatch"));
    }
    let rk = round_key(key, round)?;
    let evidence = format!(
        "assessment:v1:check:{}",
        digest(&(&key.repo, key.issue, key.pr, round, &e.check))?
    );
    db.with_immediate_transaction(|tx| {
        let mut a = load(db, key, round)?;
        let previous = get::<CheckEvidence>(db, &evidence)?;
        if !mutable(&a)
            || !a.required_checks.contains(&e.check)
            || previous.as_ref().is_some_and(|old| {
                !matches!(
                    old.verification.outcome,
                    Outcome::Skipped | Outcome::Inconclusive
                )
            })
        {
            return Err(invalid(
                "check is duplicate, unrequested, or assessment settled",
            ));
        }
        if previous.is_some() != a.checks.contains(&evidence) {
            return Err(invalid("inconsistent check record"));
        }
        let mut stored = e.clone();
        stored.verification.reason = clean(&stored.verification.reason);
        stored.verification.command = stored.verification.command.as_deref().map(clean);
        if let Some(marker) = marker.map(clean) {
            a.missing_or_skipped.retain(|m| *m != marker);
        }
        put(tx, &evidence, &stored)?;
        if previous.is_none() {
            a.checks.push(evidence);
        }
        a.state = State::Incomplete;
        save(tx, &rk, &mut a)
    })
}

/// Results are reusable only from this unfinished assessment and the exact request.
pub fn reusable_review(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    request: &ReviewRequest,
) -> Result<Option<ReviewEvidence>, MemoryError> {
    db.with_transaction(|_| {
        let a = load(db, key, round)?;
        if !mutable(&a) || !a.required_roles.contains(request) {
            return Ok(None);
        }
        let id = format!(
            "assessment:v1:review:{}",
            digest(&(&key.repo, key.issue, key.pr, round, &request.role))?
        );
        if !a.reviews.contains(&id) {
            return Ok(None);
        }
        let e: ReviewEvidence = get(db, &id)?.ok_or_else(|| invalid("missing review evidence"))?;
        if e.key != *key || e.request != *request {
            return Err(invalid("invalid review evidence"));
        }
        Ok(Some(e))
    })
}

pub fn settle(
    db: &Database,
    supplied: &Assessment,
    state: State,
    decision: String,
) -> Result<(), MemoryError> {
    db.with_immediate_transaction(|tx| settle_tx(db, tx, supplied, state, decision))
}

pub(crate) fn settle_tx(
    db: &Database,
    tx: &rusqlite::Transaction<'_>,
    supplied: &Assessment,
    state: State,
    decision: String,
) -> Result<(), MemoryError> {
    if !matches!(state, State::Complete | State::Held) || decision.trim().is_empty() {
        return Err(invalid("invalid final decision"));
    }
    let rk = round_key(&supplied.key, supplied.round)?;
    let mut a = load(db, &supplied.key, supplied.round)?;
    if !mutable(&a) {
        return Err(invalid("assessment already settled"));
    }
    if supplied.revision != a.revision {
        return Err(invalid("assessment changed since it was observed"));
    }
    if state == State::Complete
        && (a.reviews.len() != a.required_roles.len()
            || a.checks.len() != a.required_checks.len()
            || !a.missing_or_skipped.is_empty())
    {
        return Err(invalid("required evidence missing"));
    }
    if state == State::Complete {
        for id in &a.checks {
            let evidence: CheckEvidence =
                get(db, id)?.ok_or_else(|| invalid("missing check evidence"))?;
            if evidence.verification.key != a.key
                || matches!(
                    evidence.verification.outcome,
                    Outcome::Skipped | Outcome::Inconclusive
                )
            {
                return Err(invalid("check was skipped or inconclusive"));
            }
        }
    }
    a.state = state;
    a.decision = Some(clean(&decision));
    save(tx, &rk, &mut a)
}

pub(crate) fn settle_project_tx(
    db: &Database,
    tx: &rusqlite::Transaction<'_>,
    supplied: &Assessment,
    state: State,
    decision: String,
    record: Option<(
        &super::review::ReviewRecord,
        Vec<super::review::ReviewVerdict>,
    )>,
) -> Result<Option<String>, MemoryError> {
    reject_legacy_stream(db, &supplied.key.repo, supplied.key.issue, supplied.key.pr)?;
    if get::<u64>(
        db,
        &latest_key(&supplied.key.repo, supplied.key.issue, supplied.key.pr)?,
    )? != Some(supplied.round)
    {
        return Err(invalid("assessment is no longer latest"));
    }
    settle_tx(db, tx, supplied, state, decision)?;
    record
        .map(|(r, votes)| super::review::record_review_tx(tx, r, votes).map(|r| r.drawer_id))
        .transpose()
}

pub(super) fn record_hosted(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    result: &super::review::ReviewOutcome,
) -> Result<(), MemoryError> {
    let verdict = result
        .verdict
        .filter(|_| result.judged())
        .ok_or_else(|| invalid("unjudged hosted review"))?;
    let rk = round_key(key, round)?;
    db.with_immediate_transaction(|tx| {
        let mut a = load(db, key, round)?;
        if !mutable(&a)
            || a.active_batch.is_none()
            || a.hosted.is_some()
            || a.tier != Tier::Standard
            || !matches!(
                &a.required_roles[..],
                [role] if role.slot == Slot::Codex && role.model == "codex-github"
            )
        {
            return Err(invalid("unexpected hosted assessment"));
        }
        a.active_batch = None;
        a.hosted = Some(HostedReview {
            head: key.head.clone(),
            verdict,
            reason: hosted_reason(
                result.reason.as_deref().unwrap_or("Hosted Codex review"),
                key.pr,
                super::lineage::MAX_LINEAGE_FIELD_CHARS,
            ),
        });
        a.missing_or_skipped = vec!["hosted Codex lacks independent risk classification".into()];
        save(tx, &rk, &mut a)
    })
}

pub(super) fn claim_batch(
    db: &Database,
    observed: &Assessment,
    batch: &ReviewBatch,
) -> Result<(), MemoryError> {
    let rk = round_key(&observed.key, observed.round)?;
    db.with_immediate_transaction(|tx| {
        let mut a = load(db, &observed.key, observed.round)?;
        if !mutable(&a)
            || a.active_batch.is_some()
            || a.revision != observed.revision
            || get::<u64>(db, &latest_key(&a.key.repo, a.key.issue, a.key.pr)?)? != Some(a.round)
        {
            return Err(invalid("review assessment changed before dispatch"));
        }
        a.active_batch = Some(batch.clone());
        a.state = State::Incomplete;
        a.missing_or_skipped = vec![super::coordinator::REVIEW_INTERRUPTED.into()];
        save(tx, &rk, &mut a)
    })
}

pub(super) fn failed_review(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    missing: Vec<String>,
    failure: ReviewFailure,
) -> Result<(), MemoryError> {
    set_pending(db, key, round, State::Incomplete, missing, Some(failure))
}

/// Record why work remains or is deferred without treating the round as judged.
pub fn mark_incomplete(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    missing: Vec<String>,
) -> Result<(), MemoryError> {
    set_pending(db, key, round, State::Incomplete, missing, None)
}

pub fn defer(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    missing: Vec<String>,
) -> Result<(), MemoryError> {
    if missing.is_empty() {
        return Err(invalid("budget deferral requires a reason"));
    }
    set_pending(db, key, round, State::DeferredBudget, missing, None)
}

fn set_pending(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    state: State,
    missing: Vec<String>,
    failure: Option<ReviewFailure>,
) -> Result<(), MemoryError> {
    let rk = round_key(key, round)?;
    db.with_immediate_transaction(|tx| {
        let mut a = load(db, key, round)?;
        if !mutable(&a) {
            return Err(invalid("assessment already settled"));
        }
        a.state = state;
        a.active_batch = None;
        a.failures.extend(failure);
        a.missing_or_skipped = missing.iter().map(|s| clean(s)).collect();
        save(tx, &rk, &mut a)
    })
}

pub fn check_results(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
) -> Result<Vec<CheckEvidence>, MemoryError> {
    db.with_transaction(|_| {
        let a = load(db, key, round)?;
        a.checks
            .iter()
            .map(|id| get(db, id)?.ok_or_else(|| invalid("missing check evidence")))
            .collect()
    })
}

pub fn review_results(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
) -> Result<Vec<ReviewEvidence>, MemoryError> {
    db.with_transaction(|_| {
        let a = load(db, key, round)?;
        a.reviews
            .iter()
            .map(|id| {
                let review = get(db, id)?.ok_or_else(|| invalid("missing review evidence"))?;
                // An earlier version may have stored it with less scrubbing.
                Ok(scrub_review(&review))
            })
            .collect()
    })
}

/// Escalate an unfinished round without discarding its completed evidence.
/// Existing roles and checks cannot be removed or changed.
pub fn extend_requirements(
    db: &Database,
    key: &SnapshotKey,
    round: u64,
    tier: Tier,
    reasons: Vec<Trigger>,
    roles: Vec<ReviewRequest>,
    checks: Vec<Check>,
) -> Result<(), MemoryError> {
    let rk = round_key(key, round)?;
    db.with_immediate_transaction(|tx| {
        let mut a = load(db, key, round)?;
        if !mutable(&a) || tier < a.tier {
            return Err(invalid(
                "assessment cannot be downgraded or changed after settlement",
            ));
        }
        for req in &roles {
            if !req.valid() || a.required_roles.iter().any(|r| r.role == req.role) {
                return Err(invalid("invalid or duplicate review role"));
            }
            a.required_roles.push(req.clone());
        }
        for check in &checks {
            if !safe_check(check) || a.required_checks.contains(check) {
                return Err(invalid("duplicate check"));
            }
            a.required_checks.push(check.clone());
        }
        a.tier = tier;
        a.reasons.extend(reasons);
        a.state = State::Incomplete;
        save(tx, &rk, &mut a)
    })
}

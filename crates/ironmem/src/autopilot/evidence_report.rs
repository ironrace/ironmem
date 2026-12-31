//! Public projection of an assessment. Keep prompts, paths to private checkouts,
//! raw output and temporary test source out of reports and GitHub comments.
use crate::autopilot::assessment::{self, Assessment};
use crate::autopilot::evidence::{self, Decision, DecisionDetail, HoldReason};
use crate::autopilot::focused::Outcome;
use crate::autopilot::merge::MergeHold;
use crate::autopilot::review::structured::{Finding, ReviewerResult, Slot};
use crate::autopilot::review::{ReviewVerdict, RiskClass};
use crate::autopilot::tier::{Tier, Trigger};
use crate::db::schema::Database;
use crate::error::MemoryError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted: Option<assessment::HostedReview>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<assessment::ReviewFailure>,
    pub round: u64,
    pub tier: Tier,
    pub reasons: Vec<Trigger>,
    /// The selected reviewer, when Thorough asks only Opus instead. Never set
    /// for Claude, which Opus is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Slot>,
    pub reviewers: Vec<Reviewer>,
    pub checks: Vec<CheckResult>,
    pub skipped: Vec<String>,
    pub decision: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reviewer {
    pub slot: Slot,
    pub requested_model: String,
    pub actual_model: String,
    pub reviewed_sha: String,
    pub verdict: ReviewVerdict,
    #[serde(default)]
    pub reason: String,
    pub risk_class: RiskClass,
    pub total_cost_usd: Option<f64>,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    pub name: String,
    pub command: Option<String>,
    pub outcome: Outcome,
    pub exit_code: Option<i32>,
    pub reason: String,
    pub evidence_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replayed_findings: Vec<Finding>,
}

/// The result must already be scrubbed, as assessment::review_results does.
impl From<ReviewerResult> for Reviewer {
    fn from(result: ReviewerResult) -> Self {
        Self {
            slot: result.slot,
            requested_model: clean(&result.requested_model),
            actual_model: clean(&result.actual_model),
            reviewed_sha: result.reviewed_sha,
            verdict: result.judgment.verdict,
            reason: result.judgment.reason,
            risk_class: result.judgment.risk_class,
            total_cost_usd: result.total_cost_usd,
            findings: result.judgment.findings,
        }
    }
}

fn clean(s: &str) -> String {
    let scrubbed = super::scrub::scrub_and_bound(s, super::lineage::MAX_LINEAGE_FIELD_CHARS);
    crate::sanitize::collapse_whitespace_and_control(&scrubbed.text, true)
}

pub(super) fn storage_key(a: &Assessment) -> String {
    format!(
        "review-report:{}:{}:{}:{}",
        a.key.repo, a.key.issue, a.key.pr, a.round
    )
}

/// The hosted vote. Its reason can be from before a rule that would have
/// removed something.
fn hosted(a: &Assessment) -> Option<assessment::HostedReview> {
    let mut hosted = a.hosted.clone()?;
    hosted.reason = clean(&hosted.reason);
    Some(hosted)
}

impl Report {
    /// One read back from a merge record. An earlier version may have stored
    /// it with less scrubbing.
    pub(super) fn scrubbed(mut self) -> Self {
        if let Some(hosted) = &mut self.hosted {
            hosted.reason = clean(&hosted.reason);
        }
        for reviewer in &mut self.reviewers {
            // Line breaks stay, as in a report that was not stored.
            reviewer.reason = assessment::clean(&reviewer.reason);
            reviewer
                .findings
                .iter_mut()
                .for_each(assessment::scrub_finding);
        }
        for check in &mut self.checks {
            check.reason = clean(&check.reason);
            check
                .replayed_findings
                .iter_mut()
                .for_each(assessment::scrub_finding);
        }
        self
    }

    /// What is known without reading the round's evidence, for a review that
    /// was paid for and whose evidence cannot be read back.
    pub(super) fn without_evidence(a: &Assessment) -> Self {
        Self {
            drawer_id: None,
            hosted: hosted(a),
            failures: a.failures.clone(),
            round: a.round,
            tier: a.tier,
            reasons: vec![],
            replaced: None,
            reviewers: vec![],
            checks: vec![],
            skipped: vec!["the stored evidence could not be read".into()],
            decision: String::new(),
        }
    }

    pub(super) fn load(
        db: &Database,
        a: &Assessment,
        selected: Slot,
        decision: Decision,
    ) -> Result<(Self, Option<MergeHold>), MemoryError> {
        let mut history = Vec::new();
        for n in 1..a.round {
            let Some(prior) = assessment::by_round(db, &a.key.repo, a.key.issue, a.key.pr, n)?
            else {
                break;
            };
            history.push(evidence::replay_checks(db, &prior)?);
        }
        let (mut report, hold) = Self::load_with(db, a, selected, decision, &history)?;
        let earlier = evidence::unverified_findings(db, &a.key, a.round)?;
        for open in earlier.iter().filter(|open| open.round < a.round) {
            report.skipped.push(format!(
                "round {} reported a defect at {} that no check has verified",
                open.round,
                clean(&open.finding.location)
            ));
        }
        // An earlier reviewer described this defect, and only now did its check
        // reproduce it. The fix needs that description.
        let described = evidence::unsettled_findings(db, &a.key, a.round.saturating_sub(1))?;
        for check in &mut report.checks {
            if check.outcome == Outcome::Reproduced && check.replayed_findings.is_empty() {
                check.replayed_findings.extend(
                    described
                        .iter()
                        .map(|open| &open.finding)
                        .filter(|f| f.proposed_checks.iter().any(|n| clean(n) == check.name))
                        .cloned(),
                );
            }
        }
        // Or it already did at an earlier head, where the round that reproduced
        // it had no description of its own either. Follow the same artifact.
        let current = assessment::check_results(db, &a.key, a.round)?;
        for check in &mut report.checks {
            if check.outcome != Outcome::Reproduced || !check.replayed_findings.is_empty() {
                continue;
            }
            let Some(artifact) = current
                .iter()
                .find(|c| clean(&c.check.name) == check.name)
                .and_then(|c| c.verification.artifact.as_ref())
            else {
                continue;
            };
            for (index, round) in history.iter().enumerate().rev() {
                let Some(old) = round.iter().find(|c| {
                    c.verification.outcome == Outcome::Reproduced
                        && c.verification.artifact.as_ref() == Some(artifact)
                }) else {
                    continue;
                };
                check.replayed_findings.extend(
                    evidence::unsettled_findings(db, &old.verification.key, index as u64)?
                        .into_iter()
                        .map(|open| open.finding)
                        .filter(|f| f.proposed_checks.contains(&old.check.name)),
                );
                if !check.replayed_findings.is_empty() {
                    break;
                }
            }
        }
        Ok((report, hold))
    }

    /// `history` holds the checks of every round before this one, in order.
    pub(super) fn load_with(
        db: &Database,
        a: &Assessment,
        selected: Slot,
        decision: Decision,
        history: &[Vec<assessment::CheckEvidence>],
    ) -> Result<(Self, Option<MergeHold>), MemoryError> {
        let reviews = assessment::review_results(db, &a.key, a.round)?;
        let checks = assessment::check_results(db, &a.key, a.round)?;
        let mut skipped: Vec<_> = a.missing_or_skipped.iter().map(|s| clean(s)).collect();
        let gap = history.len() as u64 != a.round.saturating_sub(1);
        if gap {
            skipped.push(format!(
                "missing replay history for round {}",
                history.len() + 1
            ));
        }
        let replay = evidence::replay_requirements(history);
        let missing_history = gap || replay.is_err();
        if replay.is_err() {
            for c in history
                .iter()
                .flatten()
                .filter(|c| c.verification.outcome == Outcome::Reproduced)
            {
                skipped.push(format!(
                    "{} has no verified replay artifact",
                    clean(&c.check.name)
                ));
            }
        }
        let carried = replay.unwrap_or_default();
        for old in &carried {
            if a.key.head == old.reproduced_head
                || (old.unresolved
                    && !checks.iter().any(|c| {
                        c.verification.artifact.as_ref() == Some(&old.artifact)
                            && c.verification.outcome == Outcome::NotReproduced
                    }))
            {
                skipped.push(format!(
                    "{} has no passing replay on a fixed head",
                    clean(&old.check.name)
                ));
            }
        }
        let hold = if decision == Decision::Hold && missing_history {
            Some(MergeHold::MissingEvidence)
        } else if decision == Decision::Hold {
            Some(
                match evidence::decide_detailed(a, selected, &reviews, &checks, &carried) {
                    DecisionDetail::Hold(HoldReason::HumanApproval) => MergeHold::DeepHumanRequired,
                    DecisionDetail::Hold(HoldReason::Disagreement) => MergeHold::ReviewersDisagree,
                    DecisionDetail::Hold(HoldReason::Inconclusive) => {
                        MergeHold::VerificationInconclusive
                    }
                    _ => MergeHold::MissingEvidence,
                },
            )
        } else {
            None
        };
        let mut reasons = a.reasons.clone();
        for reason in &mut reasons {
            reason.rule = clean(&reason.rule);
            reason.paths = reason.paths.iter().map(|s| clean(s)).collect();
        }
        let reviewers = reviews.into_iter().map(|r| r.result.into()).collect();
        for check in &a.required_checks {
            if !checks.iter().any(|e| e.check == *check) {
                skipped.push(format!("{} was not run", clean(&check.name)));
            }
        }
        // A fresh reviewer may omit the original objection. Link it only
        // to the identical replay artifact, never to a matching name alone.
        let mut replayed = vec![Vec::new(); checks.len()];
        for (idx, current) in checks.iter().enumerate() {
            let Some(artifact) = &current.verification.artifact else {
                continue;
            };
            for (index, round) in history.iter().enumerate().rev() {
                let Some(e) = round.iter().find(|c| {
                    c.verification.outcome == Outcome::Reproduced
                        && c.verification.artifact.as_ref() == Some(artifact)
                }) else {
                    continue;
                };
                let n = index as u64 + 1;
                let findings = assessment::review_results(db, &e.verification.key, n)?
                    .into_iter()
                    .flat_map(|r| r.result.judgment.findings)
                    .filter(|f| f.proposed_checks.contains(&current.check.name));
                replayed[idx].extend(findings);
                if !replayed[idx].is_empty() {
                    break;
                }
            }
        }
        let checks = checks
            .into_iter()
            .zip(&a.checks)
            .zip(replayed)
            .map(|((c, id), replayed_findings)| {
                let v = c.verification;
                let name = clean(&c.check.name);
                if v.outcome == Outcome::Skipped {
                    skipped.push(format!("{name} {}", clean(&v.reason)));
                }
                CheckResult {
                    name,
                    command: v
                        .command
                        .as_deref()
                        .map(clean)
                        .or_else(|| v.artifact.map(|a| clean(&a.argv.join(" ")))),
                    outcome: v.outcome,
                    exit_code: v.exit_code,
                    reason: clean(&v.reason),
                    evidence_id: id.clone(),
                    replayed_findings,
                }
            })
            .collect();
        Ok((
            Report {
                drawer_id: super::read_current(db, &storage_key(a))?.map(|d| d.id),
                hosted: hosted(a),
                failures: a.failures.clone(),
                round: a.round,
                tier: a.tier,
                reasons,
                replaced: (a.tier == Tier::Thorough
                    && selected != Slot::Claude
                    && a.required_roles.iter().any(|r| r.slot == Slot::Opus)
                    && !a.required_roles.iter().any(|r| r.slot == selected))
                .then_some(selected),
                reviewers,
                checks,
                skipped,
                decision: hold
                    .as_ref()
                    .map(|h| format!("Hold ({})", h.summary()))
                    .unwrap_or_else(|| format!("{decision:?}")),
            },
            hold,
        ))
    }

    pub fn text(&self) -> String {
        let mut lines = vec![format!(
            "Review round {} · {:?} · {}",
            self.round, self.tier, self.decision
        )];
        if let Some(hosted) = &self.hosted {
            lines.push(format!(
                "  codex-github (model unreported) {} {:?} unpriced {}",
                hosted.head,
                hosted.verdict,
                clean(&hosted.reason)
            ));
        }
        for f in &self.failures {
            lines.push(format!(
                "  {:?} failed (launched {}, timed out {})",
                f.slot, f.launched, f.timed_out
            ));
        }
        if let Some(id) = &self.drawer_id {
            lines.push(format!("  Evidence drawer {id}"));
        }
        for r in &self.reasons {
            lines.push(format!("  {} {}", r.rule, r.paths.join(", ")));
        }
        if let Some(slot) = self.replaced {
            lines.push(format!("  Opus replaces the selected {slot:?} reviewer"));
        }
        for r in &self.reviewers {
            let cost = r
                .total_cost_usd
                .map(|n| format!("${n:.4}"))
                .unwrap_or_else(|| "unpriced".into());
            let verdict = match r.verdict {
                ReviewVerdict::Pass => "pass",
                ReviewVerdict::NeedsChanges => "needs_changes",
            };
            lines.push(format!(
                "  {:?} {} (requested {}) {} {} {:?} {}",
                r.slot,
                r.actual_model,
                r.requested_model,
                r.reviewed_sha,
                verdict,
                r.risk_class,
                cost
            ));
        }
        for c in &self.checks {
            lines.push(format!("  {}", c.summary()));
            for f in &c.replayed_findings {
                lines.push(format!("  Original finding {}", finding(f)));
            }
        }
        for s in &self.skipped {
            lines.push(format!("  Skipped or missing {s}"));
        }
        for f in self.reviewers.iter().flat_map(|r| &r.findings) {
            lines.push(format!(
                "  {} ({})",
                finding(f),
                clean(&f.proposed_checks.join(", "))
            ));
        }
        lines.join("\n")
    }

    /// Later prompts quote the first 1,200 characters of this record.
    /// Reserve space in that excerpt for both findings and objections.
    pub(super) fn review_context(&self, reason: Option<&str>) -> Option<String> {
        let brief = self.brief(reason)?;
        if !self
            .reviewers
            .iter()
            .any(|r| r.verdict == ReviewVerdict::NeedsChanges)
        {
            return Some(brief);
        }
        let Some(reason) = reason.filter(|s| !brief.contains(*s)) else {
            return Some(brief);
        };
        let findings = self.render_findings(None, super::remediate::MAX_FINDINGS_CHARS / 2)?;
        let limit =
            super::lineage::MAX_LINEAGE_FIELD_CHARS.saturating_sub(findings.chars().count() + 1);
        Some(format!(
            "{findings}\n{}",
            evidence::reason_excerpt(reason, limit)
        ))
    }

    fn brief(&self, reason: Option<&str>) -> Option<String> {
        self.render_findings(reason, super::remediate::MAX_FINDINGS_CHARS)
    }

    fn render_findings(&self, reason: Option<&str>, limit: usize) -> Option<String> {
        let mut items = Vec::new();
        for c in self
            .checks
            .iter()
            .filter(|c| c.outcome == Outcome::Reproduced)
        {
            let details = self
                .reviewers
                .iter()
                .flat_map(|r| &r.findings)
                .chain(&c.replayed_findings)
                .filter(|f| f.proposed_checks.contains(&c.name))
                .collect::<Vec<_>>();
            let locations = details
                .iter()
                .map(|f| clean(&f.location))
                .collect::<Vec<_>>()
                .join(", ");
            let compact = format!("{locations} {}\nEvidence {}", c.summary(), c.evidence_id);
            let details = details
                .into_iter()
                .map(finding)
                .collect::<Vec<_>>()
                .join("\n");
            items.push((
                format!("{}\n{}\nEvidence {}", details, c.summary(), c.evidence_id),
                compact,
                c.evidence_id.clone(),
            ));
        }
        let reproduced = items.len();
        for f in self.reviewers.iter().flat_map(|r| &r.findings) {
            if f.category != super::review::structured::Category::Other
                && !self.checks.iter().any(|c| {
                    c.outcome == Outcome::Reproduced && f.proposed_checks.contains(&c.name)
                })
            {
                items.push((
                    finding(f),
                    clean(&f.location),
                    format!("assessment round {}", self.round),
                ));
            }
        }
        // Preserve the bounded reason in the review. Later reviewers work
        // without MCP access. Only the fixing agent needs a shorter brief.
        if items.is_empty() {
            return reason.map(str::to_owned);
        }
        let link = self
            .drawer_id
            .as_ref()
            .map(|id| format!("Evidence: get_drawer({{\"id\":\"{id}\"}})"))
            .unwrap_or_else(|| format!("See PR assessment round {}", self.round));
        let mut out = String::new();
        let mut remaining = limit.saturating_sub(link.chars().count() + 1);
        // Spend the budget in priority order. Reserve references for
        // later items, never an equal share for an unverified finding.
        let reference_size = |id: &str| "Evidence ".len() + id.chars().count() + 1;
        let mut reserved: usize = items
            .iter()
            .take(reproduced)
            .map(|(_, _, id)| reference_size(id))
            .sum();
        for (index, (item, compact, id)) in items.into_iter().enumerate() {
            if index < reproduced {
                reserved -= reference_size(&id);
            }
            let allowance = remaining.saturating_sub(reserved);
            let text = if item.chars().count() < allowance {
                item
            } else if compact.chars().count() < allowance {
                compact
            } else {
                format!("Evidence {id}")
            };
            if text.chars().count() < remaining {
                remaining -= text.chars().count() + 1;
                out.push_str(&text);
                out.push('\n');
            }
        }
        if let Some(reason) = reason.filter(|s| s.chars().count() < remaining) {
            out.push_str(reason);
            out.push('\n');
        }
        out.push_str(&link);
        Some(out)
    }
}

/// Shorten a free-form objection only for the fixing agent. A hosted
/// comment is one whole line after collection, a local reason is one item.
pub(super) fn remediation_reason(
    db: &Database,
    a: &Assessment,
    selected: Slot,
    reason: &str,
) -> Result<String, MemoryError> {
    use crate::autopilot::remediate::MAX_FINDINGS_CHARS;
    // Rebuild the fixing agent's brief independently of the later-review
    // excerpt. Reproductions have first claim on its entire budget.
    let mut objections = Vec::new();
    let structured = if a.hosted.is_none() {
        let (report, _) = Report::load(db, a, selected, Decision::Remediate)?;
        for reviewer in &report.reviewers {
            if reviewer.verdict == ReviewVerdict::NeedsChanges {
                objections.push(if report.reviewers.len() == 1 {
                    reviewer.reason.clone()
                } else {
                    format!("{:?}: {}", reviewer.slot, reviewer.reason)
                });
            }
        }
        let raw = if objections.is_empty() {
            // A reproduced defect can override unanimous passes.
            report
                .reviewers
                .iter()
                .map(|r| r.reason.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            objections.join("\n")
        };
        report.brief(Some(&raw))
    } else {
        None
    };
    let reason = structured.as_deref().unwrap_or(reason);
    let hosted_notice = assessment::hosted_notice(a.key.pr);
    let hosted = a.hosted.is_some();
    if reason.chars().count() <= MAX_FINDINGS_CHARS && !(hosted && reason.ends_with(&hosted_notice))
    {
        return Ok(reason.to_string());
    }
    let reference = super::read_current(db, &storage_key(a))?
        .map(|d| format!(r#"Evidence: get_drawer({{"id":"{}"}})"#, d.id))
        .unwrap_or_else(|| format!("See PR assessment round {}", a.round));
    let limit = MAX_FINDINGS_CHARS.saturating_sub(reference.chars().count() + 1);
    if !hosted {
        let mut remaining = limit;
        let mut out = String::new();
        for objection in objections {
            let size = objection.chars().count() + 1;
            if size <= remaining {
                remaining -= size;
                out.push_str(&objection);
                out.push('\n');
            }
        }
        out.push_str(&reference);
        return Ok(out);
    }
    let comments = assessment::hosted_reason(reason, a.key.pr, limit);
    Ok(format!("{comments}\n{reference}"))
}

fn finding(f: &Finding) -> String {
    format!(
        "{} expected {}, observed {}. Reproduce with {}",
        clean(&f.location),
        clean(&f.expected),
        clean(&f.observed),
        clean(&f.reproduction_steps.join(" / "))
    )
}
impl CheckResult {
    fn summary(&self) -> String {
        let status = self
            .exit_code
            .map(|n| format!(" (exit {n})"))
            .unwrap_or_default();
        format!(
            "{} — {:?}{status} {}",
            self.command.as_ref().unwrap_or(&self.name),
            self.outcome,
            self.reason
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::autopilot::evidence_report::*;
    #[test]
    fn oversized_second_finding_is_replaced_with_its_artifact_reference() {
        let check = |name: &str, id: &str| CheckResult {
            name: name.to_string(),
            command: Some(format!("cargo test {name}")),
            outcome: Outcome::Reproduced,
            exit_code: Some(101),
            reason: "failed".into(),
            evidence_id: id.into(),
            replayed_findings: vec![],
        };
        let mut report = Report {
            drawer_id: None,
            hosted: None,
            failures: vec![],
            round: 3,
            tier: Tier::Deep,
            reasons: vec![],
            replaced: None,
            reviewers: vec![],
            checks: vec![
                check("small", "artifact-a"),
                check(&"long".repeat(400), "artifact-b"),
            ],
            skipped: vec![],
            decision: "Remediate".into(),
        };
        let brief = report.brief(Some("approved")).unwrap();
        assert!(brief.contains("artifact-a") && brief.contains("artifact-b"));
        assert!(brief.contains("cargo test small") && !brief.contains("long"));
        assert!(brief.chars().count() <= super::super::remediate::MAX_FINDINGS_CHARS);
        let mut large = check("rollover", "artifact-c");
        large.replayed_findings.push(Finding {
            location: "src/lib.rs:77".into(),
            expected: "count days ".repeat(200),
            observed: "incorrect number".into(),
            reproduction_steps: vec!["run regression".into()],
            category: super::super::review::structured::Category::Correctness,
            proposed_checks: vec!["rollover".into()],
        });
        report.checks = vec![large, check("short", "artifact-d")];
        let brief = report.brief(Some("boundary error")).unwrap();
        for token in [
            "src/lib.rs:77",
            "cargo test rollover",
            "Reproduced",
            "artifact-c",
            "cargo test short",
            "boundary error",
        ] {
            assert!(brief.contains(token), "{token}");
        }
        assert!(brief.chars().count() <= super::super::remediate::MAX_FINDINGS_CHARS);

        let mut defect = report.checks[0].replayed_findings[0].clone();
        defect.expected = "count days ".repeat(27);
        let mut unverified = defect.clone();
        unverified.expected = "observe ".repeat(10);
        unverified.proposed_checks.clear();
        report.checks.truncate(1);
        report.checks[0].replayed_findings = vec![defect.clone()];
        report.reviewers = vec![Reviewer {
            slot: Slot::Claude,
            requested_model: String::new(),
            actual_model: String::new(),
            reviewed_sha: String::new(),
            verdict: ReviewVerdict::NeedsChanges,
            reason: String::new(),
            risk_class: RiskClass::Logic,
            total_cost_usd: None,
            findings: vec![unverified.clone(), unverified.clone()],
        }];
        let brief = report.brief(None).unwrap();
        assert!(brief.starts_with(&finding(&defect)), "{brief}");
        assert_eq!(brief.matches(&finding(&unverified)).count(), 2);
    }
}

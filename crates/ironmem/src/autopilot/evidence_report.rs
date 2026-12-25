//! Public projection of an assessment. Keep prompts, paths to private checkouts,
//! raw output and temporary test source out of reports and GitHub comments.
use super::assessment::{self, Assessment};
use super::evidence::{self, Decision, DecisionDetail, HoldReason};
use super::focused::Outcome;
use super::merge::MergeHold;
use super::review::structured::{Finding, Slot};
use super::review::{ReviewVerdict, RiskClass};
use super::tier::{Tier, Trigger};
use crate::db::schema::Database;
use crate::error::MemoryError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub round: u64,
    pub tier: Tier,
    pub reasons: Vec<Trigger>,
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

fn clean(s: &str) -> String {
    let scrubbed = super::scrub::scrub_and_bound(s, super::lineage::MAX_LINEAGE_FIELD_CHARS);
    crate::sanitize::collapse_whitespace_and_control(&scrubbed.text, true)
}

impl Report {
    pub(super) fn load(
        db: &Database,
        a: &Assessment,
        selected: Slot,
        decision: Decision,
    ) -> Result<(Self, Option<MergeHold>), MemoryError> {
        let reviews = assessment::review_results(db, &a.key, a.round)?;
        let checks = assessment::check_results(db, &a.key, a.round)?;
        let hold = if decision == Decision::Hold {
            Some(
                match evidence::decide_detailed(a, selected, &reviews, &checks, &[]) {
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
        let reviewers = reviews
            .into_iter()
            .map(|r| {
                let result = r.result;
                Reviewer {
                    slot: result.slot,
                    requested_model: clean(&result.requested_model),
                    actual_model: clean(&result.actual_model),
                    reviewed_sha: result.reviewed_sha,
                    verdict: result.judgment.verdict,
                    risk_class: result.judgment.risk_class,
                    total_cost_usd: result.total_cost_usd,
                    // assessment::record_review scrubs all finding fields.
                    findings: result.judgment.findings,
                }
            })
            .collect();
        let mut skipped: Vec<_> = a.missing_or_skipped.iter().map(|s| clean(s)).collect();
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
            for round in (1..a.round).rev() {
                let Some(prior) =
                    assessment::by_round(db, &a.key.repo, a.key.issue, a.key.pr, round)?
                else {
                    continue;
                };
                if !assessment::check_results(db, &prior.key, round)?
                    .iter()
                    .any(|c| {
                        c.verification.outcome == Outcome::Reproduced
                            && c.verification.artifact.as_ref() == Some(artifact)
                    })
                {
                    continue;
                }
                let findings = assessment::review_results(db, &prior.key, round)?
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
                round: a.round,
                tier: a.tier,
                reasons,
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
        for r in &self.reasons {
            lines.push(format!("  {} {}", r.rule, r.paths.join(", ")));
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

    pub(super) fn brief(&self, reason: Option<&str>) -> Option<String> {
        use super::remediate::MAX_FINDINGS_CHARS;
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
                .map(finding)
                .collect::<Vec<_>>()
                .join("\n");
            items.push((
                format!("{}\n{}\nEvidence {}", details, c.summary(), c.evidence_id),
                c.evidence_id.clone(),
            ));
        }
        for f in self.reviewers.iter().flat_map(|r| &r.findings) {
            if f.category != super::review::structured::Category::Other
                && !self.checks.iter().any(|c| {
                    c.outcome == Outcome::Reproduced && f.proposed_checks.contains(&c.name)
                })
            {
                items.push((finding(f), format!("assessment round {}", self.round)));
            }
        }
        if items.is_empty() {
            return reason.map(str::to_owned);
        }
        let link = format!(
            "See PR assessment round {} for all findings and check artifacts.",
            self.round
        );
        let mut out = String::new();
        for (item, id) in &items {
            // Reserve room for the next omitted artifact. IDs are generated
            // locally, independent of reviewer text and temporary source.
            if out.chars().count() + item.chars().count() + link.chars().count() + 128
                > MAX_FINDINGS_CHARS
            {
                out.push_str(&format!("Evidence {id}\n{link}"));
                return Some(out);
            }
            out.push_str(item);
            out.push('\n');
        }
        if let Some(reason) =
            reason.filter(|s| out.chars().count() + s.chars().count() <= MAX_FINDINGS_CHARS)
        {
            out.push_str(reason);
        }
        Some(out)
    }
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
    use super::*;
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
        let report = Report {
            round: 3,
            tier: Tier::Deep,
            reasons: vec![],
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
    }
}

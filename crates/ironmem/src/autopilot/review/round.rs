//! Select independent review slots for a review tier.
use crate::autopilot::budget::{self, ReviewAdmission, ReviewCharge, ReviewLimits};
use crate::autopilot::review::structured::{self, Request, ReviewError, ReviewerResult, Slot};
use crate::autopilot::review::ReviewRefusal;
use crate::autopilot::tier::Tier;
use crate::autopilot::today_utc;
use crate::db::schema::Database;
use crate::error::MemoryError;

/// Required fresh sessions for the initial review round.
pub fn slots(tier: Tier, selected: Slot) -> Result<Vec<Slot>, ReviewError> {
    if selected == Slot::Opus {
        return Err(ReviewError::InvalidRequest);
    }
    Ok(match tier {
        Tier::Standard => vec![selected],
        Tier::Thorough => vec![Slot::Opus],
        Tier::Deep => vec![Slot::Opus, selected],
    })
}

/// Additional session for a standard review escalated to require Opus.
pub fn escalation_slots(selected: Slot) -> Result<Vec<Slot>, ReviewError> {
    match selected {
        Slot::Codex | Slot::Muse => Ok(vec![Slot::Opus]),
        _ => Err(ReviewError::InvalidRequest),
    }
}

/// An escalation adds one session. Prior evidence stays outside all prompts.
#[derive(Clone, Copy)]
pub enum Plan<'a> {
    Initial(Tier, Slot),
    /// The coordinator (#462) must verify equality of the complete
    /// [`SnapshotKey`](crate::autopilot::snapshot::SnapshotKey) before reuse.
    /// Reviewer evidence alone can only establish a matching head SHA.
    Escalation(&'a ReviewerResult),
}

#[derive(Debug)]
pub enum Failure {
    Deferred(ReviewRefusal),
    Unavailable(Slot, ReviewError),
    Launched(Slot, ReviewError),
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// Finished results, including one whose save then failed.
    pub evidence: Vec<ReviewerResult>,
    /// Whether any reviewer process started, so may have been charged.
    pub launched: bool,
    pub failure: Option<Failure>,
}

/// Run the exact ordered requests returned by [`slots`] or [`escalation_slots`].
/// A batch id identifies one attempt on the UTC ledger. Use a new id for
/// each retry or escalation. No live review path calls this before #462.
pub fn run(
    db: &Database,
    id: &str,
    plan: Plan<'_>,
    requests: &[Request<'_>],
    limits: ReviewLimits,
) -> Result<Outcome, MemoryError> {
    run_in(
        db,
        id,
        plan,
        requests,
        limits,
        &std::env::var_os("PATH").unwrap_or_default(),
        today_utc,
    )
}

fn run_in(
    db: &Database,
    id: &str,
    plan: Plan<'_>,
    requests: &[Request<'_>],
    limits: ReviewLimits,
    path: &std::ffi::OsStr,
    today: impl Fn() -> String,
) -> Result<Outcome, MemoryError> {
    let mut out = Outcome::default();
    execute(
        db,
        id,
        plan,
        requests,
        limits,
        (path, today, None),
        &mut out,
        || true,
        |_| Ok(()),
    )?;
    Ok(out)
}

// Persist each completed session before the next one can incur a charge.
// `out` stays accurate on an error, so the caller can report what it paid for.
// `proceed` is asked before every session after the first. On `false` the rest
// stay pending and their reservations are released.
pub(crate) fn run_pending(
    db: &Database,
    batch: &crate::autopilot::assessment::ReviewBatch,
    requests: &[Request<'_>],
    limits: ReviewLimits,
    out: &mut Outcome,
    proceed: impl FnMut() -> bool,
    save: impl FnMut(&ReviewerResult) -> Result<(), MemoryError>,
) -> Result<(), MemoryError> {
    let plan = match requests {
        [first, second] if first.slot == Slot::Opus => Plan::Initial(Tier::Deep, second.slot),
        [single] if single.slot == Slot::Opus => Plan::Initial(Tier::Thorough, Slot::Claude),
        [single] => Plan::Initial(Tier::Standard, single.slot),
        _ => return Err(MemoryError::Validation("invalid pending slots".into())),
    };
    execute(
        db,
        &batch.id,
        plan,
        requests,
        limits,
        (
            &std::env::var_os("PATH").unwrap_or_default(),
            today_utc,
            Some(batch.date.as_str()),
        ),
        out,
        proceed,
        save,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute(
    db: &Database,
    id: &str,
    plan: Plan<'_>,
    requests: &[Request<'_>],
    limits: ReviewLimits,
    (path, today, reserved_date): (&std::ffi::OsStr, impl Fn() -> String, Option<&str>),
    out: &mut Outcome,
    mut proceed: impl FnMut() -> bool,
    mut save: impl FnMut(&ReviewerResult) -> Result<(), MemoryError>,
) -> Result<(), MemoryError> {
    let invalid = || MemoryError::Validation("inconsistent review plan or evidence".into());
    let first = requests.first().ok_or_else(invalid)?;
    let roles = match plan {
        Plan::Initial(tier, selected) => slots(tier, selected),
        Plan::Escalation(prior) => {
            if first.head != prior.reviewed_sha {
                return Err(invalid());
            }
            out.evidence.push(prior.clone());
            escalation_slots(prior.slot)
        }
    }
    .map_err(|_| invalid())?;
    if roles.len() != requests.len()
        || requests.iter().zip(&roles).any(|(r, slot)| {
            r.slot != *slot
                || r.head != first.head
                || r.requirements != first.requirements
                || r.evidence != first.evidence
        })
    {
        return Err(invalid());
    }

    let mut ready = Vec::new();
    for req in requests {
        match structured::resolve(req, path)
            .and_then(|bin| structured::prepare(req, &bin, Some(limits.max_budget_usd)))
        {
            Ok(prepared) => ready.push(prepared),
            Err(error) => {
                out.failure = Some(Failure::Unavailable(req.slot, error));
                return Ok(());
            }
        }
    }
    let date = reserved_date.map(str::to_owned).unwrap_or_else(&today);
    if let ReviewAdmission::Deferred(reason) =
        budget::reserve_reviews(db, &date, id, &roles, limits)?
    {
        out.failure = Some(Failure::Deferred(reason));
        return Ok(());
    }

    let launches = (|| -> Result<(), MemoryError> {
        for (index, (role, prepared)) in roles.into_iter().zip(ready).enumerate() {
            if index > 0 && !proceed() {
                break;
            }
            if today() != date {
                out.failure = Some(Failure::Deferred(ReviewRefusal::ReservationExpired));
                break;
            }
            if let ReviewAdmission::Deferred(reason) =
                budget::start_review(db, &date, id, index, limits.daily_budget_usd)?
            {
                out.failure = Some(Failure::Deferred(reason));
                break;
            }
            // The transaction itself may have waited for a writer across
            // midnight. No process has started yet, so refund this claim.
            if today() != date {
                budget::settle_review(db, &date, id, index, ReviewCharge::NotLaunched)?;
                out.failure = Some(Failure::Deferred(ReviewRefusal::ReservationExpired));
                break;
            }
            let attempt = match prepared.launch() {
                Ok(attempt) => attempt,
                Err(error) => {
                    budget::settle_review(db, &date, id, index, ReviewCharge::NotLaunched)?;
                    out.failure = Some(Failure::Unavailable(role, error));
                    break;
                }
            };
            out.launched = true;
            let failure = match attempt.result {
                Ok(result) => {
                    out.evidence.push(result);
                    None
                }
                Err(error) => Some(Failure::Launched(role, error)),
            };
            budget::settle_review(db, &date, id, index, ReviewCharge::Launched(attempt.cost))?;
            if failure.is_some() {
                out.failure = failure;
                break;
            }
            save(&out.evidence[out.evidence.len() - 1])?;
        }
        Ok(())
    })();
    // Also release remaining holds on ledger errors. A failed settlement
    // leaves the started slot fully charged for recovery.
    budget::release_unused_reviews(db, &date, id)?;
    launches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_slots_cover_selected_reviewer_and_escalation() {
        assert_eq!(
            slots(Tier::Standard, Slot::Codex).unwrap(),
            vec![Slot::Codex]
        );
        assert_eq!(slots(Tier::Thorough, Slot::Muse).unwrap(), vec![Slot::Opus]);
        assert_eq!(
            slots(Tier::Deep, Slot::Codex).unwrap(),
            vec![Slot::Opus, Slot::Codex]
        );
        assert_eq!(
            slots(Tier::Deep, Slot::Claude).unwrap(),
            vec![Slot::Opus, Slot::Claude]
        );
        assert_eq!(escalation_slots(Slot::Codex).unwrap(), vec![Slot::Opus]);
        assert_eq!(escalation_slots(Slot::Muse).unwrap(), vec![Slot::Opus]);
    }

    #[test]
    fn opus_is_a_required_role_never_an_operator_selection() {
        for tier in [Tier::Standard, Tier::Thorough, Tier::Deep] {
            assert!(slots(tier, Slot::Opus).is_err());
        }
        for slot in [Slot::Claude, Slot::Opus] {
            assert!(escalation_slots(slot).is_err());
        }
    }
}

#[cfg(all(test, unix))]
#[path = "round/tests.rs"]
mod process_tests;

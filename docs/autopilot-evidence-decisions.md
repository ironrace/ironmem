# Review evidence decisions

Review, advance and standalone merge use the [same evidence rules](AUTOPILOT.md#review-policy-and-evidence). A decision of `Satisfied` means the evidence policy is met; existing merge gates still apply. Deep requires a human and is held by this interface.

| Verdicts and evidence | Decision | Change from earlier verdict-only behavior |
| --- | --- | --- |
| Any verdict, current valid check reproduces a defect | Remediate | Yes: even a pass remediates |
| Missing required review, role, check or replay; incomplete history | Hold | Yes: missing tier evidence holds |
| Different reviewer verdicts | Hold | Yes: disagreement holds |
| Skipped or inconclusive check | Hold | Yes: inconclusive verification holds |
| Standard unanimous needs_changes, including an uncheckable finding, with tier evidence complete | Remediate | No: keeps the existing remediation path |
| Thorough or Deep unanimous needs_changes with no required focused check | Hold | Yes: missing tier-required evidence now holds |
| Unanimous needs_changes, check passes | Remediate | No: a check cannot overrule the verdict |
| Pass with correctness or security finding and no identifiable check | Hold | Yes: a pass no longer clears the finding by itself |
| Such a finding from an earlier review of the PR, at any head, still not settled by its check | Hold | Yes: neither a later pass nor a push clears it |
| Any votes and checks, when the PR changed after the last vote or changed under three reviews in a row | Hold | Yes: they are about a PR that is gone |
| Pass, all required checks pass and findings are linked to checks | Satisfied | No, if existing merge gates also pass |
| Pass with only nonblocking Other observations and complete evidence | Satisfied | No, if existing merge gates also pass |
| Deep evidence otherwise complete | Hold for human | Yes: human approval is mandatory |

A current reproduced defect has precedence over missing or conflicting evidence. A check is linked to a finding only by an exact, unambiguous check name in `proposed_checks`; names are untrusted and never executed. The coordinator must verify that the selected check actually exercises the finding. An unresolved reproduction carries the original `Check`, including generated source and the original recorded command, across heads and retargets. The replayed artifact must match the original including its command; recorded commands are never executed directly. It is cleared only by a later `NotReproduced` result for that same check with an artifact; missing artifacts and inconclusive results cannot clear it. Previously reproduced heads remain blocked after a later pass, including after a force-push or retarget. Evidence is tied to the full snapshot key.

A coordinator must store exactly one aggregate review verdict per judged assessment. A round that is retried or superseded stores its votes but no aggregate. The verdict is `needs_changes` for remediation, `pass` for satisfied, and no judged verdict for a hold. `decide_stored` reloads assessments and their records and ignores their saved decision. At merge, also use the existing gate/class/verdict decision: `eligible_to_merge` only narrows it. A changing snapshot or missing history holds. The coordinator must ensure the head remains current at the actual merge operation.

Repository identities use ASCII lowercase for assessment streams. An older noncanonical assessment stream is rejected for manual migration instead of being silently ignored.

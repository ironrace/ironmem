# Rechecking an updated issue branch (#415)

Dispatching an IC to merge the base would automate conflict resolution, but
requires a new dispatch trigger after success, an attempt budget and a policy
for ambiguous conflicts. It also leaves already pushed resolutions needing
recovery.

Choose an explicit operator command, `autopilot regate`. The operator resolves
and pushes the conflict and authorizes running the approved commands in the
trusted issue checkout. Require an existing success, the issue lock and a
clean checkout matching the open PR before and after execution. Only a
successful run can replace the green SHA. Preserve attempt counts, review
evidence and labels. Advance still compares exact heads and applies its usual
review rules, including whole-PR review across a merge.

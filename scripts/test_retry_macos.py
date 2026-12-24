"""Exercise allocation retry decisions without making GitHub writes."""
import unittest

from retry_macos import retry_job


class RetryTests(unittest.TestCase):
    def setUp(self):
        self.run = dict(id=17, run_attempt=1, path=".github/workflows/ci.yml",
                        event="pull_request", head_sha="abc", head_branch="feature",
                        pull_requests=[{"number": 42}], status="completed", conclusion="failure")
        self.job = dict(id=21, run_attempt=1, name="Test (macos-latest)", conclusion="cancelled",
                        runner_id=0, runner_name="", steps=[],
                        check_run_url="https://api.github.com/repos/o/r/check-runs/32")
        self.note = dict(annotation_level="failure", message=(
            "The job was not acquired by Runner of type hosted even after multiple attempts"))
        self.responses = {
            "actions/runs/17": self.run.copy(),
            "actions/runs/17/jobs?per_page=100": {"total_count": 1, "jobs": [self.job]},
            "check-runs/32/annotations": [self.note],
            "pulls/42": {"state": "open", "head": {"sha": "abc"}},
        }

    def decide(self):
        return retry_job(self.run, self.responses.__getitem__)

    def test_only_retry_the_unassigned_job(self):
        self.assertEqual(self.decide(), 21)
        for changes in (dict(steps=[{}]), dict(runner_name="hosted"), dict(runner_id=12),
                        dict(conclusion="failure"), dict(name="Test (ubuntu-24.04)")):
            with self.subTest(changes=changes):
                old = self.job.copy()
                self.job.update(changes)
                self.assertIsNone(self.decide())
                self.job.update(old)

    def test_requires_specific_annotation(self):
        self.note["message"] = "Cancelled by user"
        self.assertIsNone(self.decide())

    def test_no_retry_when_another_job_failed(self):
        self.responses["actions/runs/17/jobs?per_page=100"] = {
            "total_count": 2, "jobs": [self.job, dict(name="Lint", conclusion="failure")]}
        self.assertIsNone(self.decide())

    def test_stale_pr_or_closed(self):
        self.responses["pulls/42"]["state"] = "closed"
        self.assertIsNone(self.decide())
        self.responses["pulls/42"] = {"state": "open", "head": {"sha": "new"}}
        self.assertIsNone(self.decide())

    def test_push_and_cap(self):
        self.job["run_attempt"] = 2
        self.run.update(event="push", head_branch="main", run_attempt=2)
        self.responses["actions/runs/17"] = self.run.copy()
        self.responses["branches/main"] = {"commit": {"sha": "abc"}}
        self.assertEqual(self.decide(), 21)
        self.responses["branches/main"]["commit"]["sha"] = "new"
        self.assertIsNone(self.decide())
        self.responses["branches/main"]["commit"]["sha"] = "abc"
        self.run["run_attempt"] = 3
        self.responses["actions/runs/17"] = self.run.copy()
        self.assertIsNone(self.decide())

    def test_never_retry_a_carried_over_job(self):
        self.run["run_attempt"] = 2
        self.responses["actions/runs/17"] = self.run.copy()
        self.assertIsNone(self.decide())

    def test_partial_job_listing(self):
        self.responses["actions/runs/17/jobs?per_page=100"]["total_count"] = 101
        self.assertIsNone(self.decide())

    def test_already_retried(self):
        self.responses["actions/runs/17"]["run_attempt"] = 2
        self.assertIsNone(self.decide())

    def test_ignore_cancellation_unrelated_workflows_and_unknown_pr(self):
        for change in (dict(conclusion="cancelled"), dict(path="other.yml"),
                       dict(event="workflow_dispatch"), dict(pull_requests=[])):
            with self.subTest(change=change):
                event = dict(self.run, **change)
                self.assertIsNone(retry_job(event, self.responses.__getitem__))


if __name__ == "__main__":
    unittest.main()

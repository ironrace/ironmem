"""Retry only CI's unassigned macOS job, never a failed test or build."""
import json
import os
import subprocess
from pathlib import Path


def retry_job(run, get):
    if (run["path"] != ".github/workflows/ci.yml" or run["conclusion"] != "failure"
            or run["run_attempt"] not in (1, 2)):
        return None
    endpoint = f"actions/runs/{run['id']}"
    page = get(f"{endpoint}/jobs?per_page=100")
    # The default jobs filter returns the latest results, including jobs
    # carried over from an earlier attempt. Don't act on a partial listing.
    if page["total_count"] != len(page["jobs"]):
        return None
    stopped = [j for j in page["jobs"] if j["conclusion"] not in ("success", "skipped")]
    if len(stopped) != 1:
        return None
    job = stopped[0]
    if (job["name"] != "Test (macos-latest)" or job["conclusion"] != "cancelled"
            or job["run_attempt"] != run["run_attempt"]
            or job["runner_id"] or job["runner_name"] or job["steps"] != []):
        return None
    check = int(job["check_run_url"].rsplit("/", 1)[1])
    annotations = get(f"check-runs/{check}/annotations")
    if not any(a["annotation_level"] == "failure" and
               a["message"].startswith("The job was not acquired by Runner of type hosted")
               for a in annotations):
        return None

    # A delayed event must not revive a superseded run or another attempt.
    current = get(endpoint)
    if (current["status"] != "completed" or current["conclusion"] != "failure"
            or current["run_attempt"] != run["run_attempt"]):
        return None
    if run["event"] == "push" and run["head_branch"] in ("main", "master"):
        sha = get(f"branches/{run['head_branch']}")["commit"]["sha"]
    elif run["event"] == "pull_request" and len(run["pull_requests"]) == 1:
        pr = get(f"pulls/{int(run['pull_requests'][0]['number'])}")
        if pr["state"] != "open":
            return None
        sha = pr["head"]["sha"]
    else:
        return None
    return job["id"] if sha == run["head_sha"] else None


def main():
    run = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["workflow_run"]
    repo = "repos/" + os.environ["GITHUB_REPOSITORY"]

    def get(path):
        return json.loads(subprocess.check_output(["gh", "api", f"{repo}/{path}"]))

    job = retry_job(run, get)
    if job is None:
        print("No current, eligible macOS allocation failure.")
        return
    print(f"Retrying job {job} from run {run['id']} after attempt {run['run_attempt']}")
    subprocess.run(["gh", "api", "--method", "POST", f"{repo}/actions/jobs/{job}/rerun"],
                   check=True)


if __name__ == "__main__":
    main()

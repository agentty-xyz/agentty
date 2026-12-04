#!/usr/bin/env python3
"""Sends the corpus texts through a private throwaway GitHub repository and
saves what GitHub rendered and did, as snapshots; `classify.py` reads them.

Each case goes out twice, cleaned and raw as the control, and each time in
three pull requests, so that an effect names the channel that caused it:

- role A: the text is the pull request title, squash merged, which makes the
  title the squash commit's subject;
- role B: the text is the pull request body, squash merged;
- role C: the text is the message of the pushed commit, rebase merged, which
  lands it unchanged.

Every other field of a pull request is a placeholder. Before each merge the
two target issues are reopened, so a closing shows; processes that run at once
must not send cases that close or reference those issues together with others
that merge, or `classify.py` refuses the run when an issue was closed at a merge. Progress is saved after
every step, and a run resumes where it stopped.

    python3 -I collect.py --repo OWNER/REPO --corpus corpus.json \
        --cleaned cleaned-real.json --workdir CLONE --state state.json \
        [--only ID,ID] [--variants cleaned,control] [--suffix=-r2]

`CLONE` is a clone of the throwaway repository whose `origin` is it; run
several of them at once with a clone, a state file, and a set of cases each.
`--suffix` renames the branches of a case sent again.
"""

import argparse
import json
import os
import subprocess
import sys
import time

ROLES = {"A": "title", "B": "body", "C": "commit"}
PLACEHOLDER_TITLE = "Check of {id} ({variant}, {role})"
PLACEHOLDER_BODY = "Placeholder body."
PLACEHOLDER_COMMIT = "Add the case file"


def run(cmd, stdin=None, check=True, env=None):
    result = subprocess.run(cmd, input=stdin, capture_output=True, text=True, env=env)
    if check and result.returncode != 0:
        raise RuntimeError(f"{' '.join(cmd[:4])} failed: {result.stderr.strip()[:500]}")
    return result


def api(method, path, payload=None, retries=10):
    cmd = ["gh", "api", "-X", method, path]
    stdin = None
    if payload is not None:
        cmd += ["--input", "-"]
        stdin = json.dumps(payload)
    for attempt in range(retries):
        result = run(cmd, stdin=stdin, check=False)
        if result.returncode == 0:
            return json.loads(result.stdout) if result.stdout.strip() else None
        message = result.stderr + result.stdout
        if "modified" in message.lower() or "not mergeable" in message.lower():
            time.sleep(4 + attempt * 2)
            continue
        if any(word in message.lower() for word in ("rate limit", "abuse", "secondary", "502", "503", "timeout")):
            time.sleep(30 * (attempt + 1))
            continue
        raise RuntimeError(f"{method} {path.split('/')[-1]} failed: {message.strip()[:600]}")
    raise RuntimeError(f"{method} {path} kept failing")


def graphql(query, variables):
    cmd = ["gh", "api", "graphql", "--input", "-"]
    for attempt in range(6):
        result = run(cmd, stdin=json.dumps({"query": query, "variables": variables}), check=False)
        if result.returncode == 0:
            return json.loads(result.stdout)["data"]
        time.sleep(10 * (attempt + 1))
    raise RuntimeError("graphql kept failing: " + result.stderr[:300])


PR_QUERY = """query($o:String!,$r:String!,$n:Int!){repository(owner:$o,name:$r){pullRequest(number:$n){
 titleHTML bodyHTML isDraft state
 closingIssuesReferences(first:10){nodes{number}}
 commits(first:5){nodes{commit{oid messageHeadlineHTML messageBodyHTML}}}}}}"""

COMMIT_QUERY = """query($o:String!,$r:String!,$oid:GitObjectID!){repository(owner:$o,name:$r){
 object(oid:$oid){... on Commit{oid messageHeadlineHTML messageBodyHTML}}}}"""


def git(workdir, *args, stdin=None):
    return run(["git", "-C", workdir, *args], stdin=stdin).stdout.strip()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", required=True)
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--cleaned", required=True, help="cleaned.json with the real owner and repo")
    parser.add_argument("--workdir", required=True)
    parser.add_argument("--state", required=True)
    parser.add_argument("--only", default="", help="comma separated case ids")
    parser.add_argument("--variants", default="cleaned,control")
    parser.add_argument("--suffix", default="", help="added to branch names, for a second run of a case")
    args = parser.parse_args()

    owner, repo_name = args.repo.split("/")
    corpus = json.load(open(args.corpus))
    cleaned = json.load(open(args.cleaned))
    only = [c for c in args.only.split(",") if c]
    state = json.load(open(args.state)) if os.path.exists(args.state) else {"prs": {}}

    def save():
        json.dump(state, open(args.state + ".tmp", "w"))
        os.replace(args.state + ".tmp", args.state)

    base = git(args.workdir, "rev-parse", "origin/main")
    for case in corpus["cases"]:
        if only and case["id"] not in only:
            continue
        raw = case["text"].replace(corpus["owner"], owner).replace(corpus["repo"], repo_name)
        sent = {
            "cleaned": cleaned[case["id"]],
            "control": {
                "pr_title": " ".join(raw.split()),
                "pr_body": raw,
                "commit_message": raw,
            },
        }
        directory = "skipcases" if case["category"] == "skip" else "cases"
        for variant in args.variants.split(","):
            for role, which in ROLES.items():
                key = f"{case['id']}:{variant}:{role}"
                record = state["prs"].setdefault(key, {"id": case["id"], "variant": variant, "role": role})
                if record.get("done"):
                    continue
                texts = sent[variant]
                title = PLACEHOLDER_TITLE.format(id=case["id"], variant=variant, role=role)
                body = PLACEHOLDER_BODY
                message = PLACEHOLDER_COMMIT
                if role == "A":
                    title = texts["pr_title"]
                elif role == "B":
                    body = texts["pr_body"]
                else:
                    message = texts["commit_message"]
                branch = f"c-{case['id'].replace('_', '-')}-{variant}-{role.lower()}{args.suffix}"
                if "oid" not in record:
                    git(args.workdir, "checkout", "-q", "-B", branch, base)
                    path = f"{directory}/{branch}.txt"
                    os.makedirs(os.path.join(args.workdir, directory), exist_ok=True)
                    open(os.path.join(args.workdir, path), "w").write(f"{key}\n")
                    git(args.workdir, "add", path)
                    git(args.workdir, "commit", "-q", "--cleanup=verbatim", "-F", "-", stdin=message)
                    record["oid"] = git(args.workdir, "rev-parse", "HEAD")
                    record["sent"] = texts
                    for attempt in range(5):
                        pushed = run(["git", "-C", args.workdir, "push", "-q", "origin", f"{branch}:refs/heads/{branch}"], check=False)
                        if pushed.returncode == 0:
                            break
                        time.sleep(5 * (attempt + 1))
                    else:
                        raise RuntimeError("push kept failing: " + pushed.stderr[-300:])
                    record["branch"] = branch
                    save()
                if "number" not in record:
                    pr = api("POST", f"repos/{args.repo}/pulls",
                             {"title": title, "head": branch, "base": "main", "body": body})
                    record["number"] = pr["number"]
                    save()
                    time.sleep(3)
                if "pre" not in record:
                    data = graphql(PR_QUERY, {"o": owner, "r": repo_name, "n": record["number"]})
                    record["pre"] = data["repository"]["pullRequest"]
                    save()
                if "merge" not in record:
                    method = "rebase" if role == "C" else "squash"
                    for issue in (1, 2):
                        info = api("GET", f"repos/{args.repo}/issues/{issue}")
                        if info["state"] != "open":
                            api("PATCH", f"repos/{args.repo}/issues/{issue}", {"state": "open"})
                    merged = api("PUT", f"repos/{args.repo}/pulls/{record['number']}/merge", {"merge_method": method})
                    record["merge"] = merged
                    save()
                    time.sleep(5)
                if "post" not in record:
                    sha = record["merge"]["sha"]
                    for attempt in range(6):
                        data = graphql(COMMIT_QUERY, {"o": owner, "r": repo_name, "oid": sha})
                        if data["repository"]["object"]:
                            break
                        time.sleep(5 * (attempt + 1))
                    else:
                        raise RuntimeError("the merge commit is not visible")
                    record["post"] = data["repository"]["object"]
                    save()
                record["done"] = True
                save()
                print(f"done {key} #{record['number']}", flush=True)

    # Timelines and workflow runs, once the last merge settled.
    time.sleep(40)
    state["timelines"] = {
        str(n): api_paginated(args.repo, f"issues/{n}/timeline") for n in (1, 2)
    }
    state["runs"] = api_paginated(args.repo, "actions/runs", key="workflow_runs")
    save()
    print("collected", flush=True)


def api_paginated(repo, tail, key=None):
    items = []
    page = 1
    while True:
        sep = "&" if "?" in tail else "?"
        data = api("GET", f"repos/{repo}/{tail}{sep}per_page=100&page={page}")
        chunk = data[key] if key else data
        items += chunk
        if len(chunk) < 100:
            return items
        page += 1


if __name__ == "__main__":
    main()

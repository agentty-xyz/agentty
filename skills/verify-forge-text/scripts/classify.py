#!/usr/bin/env python3
"""Turns the snapshots `collect.py` saved into the observations of
`observed/github.json`: for each corpus case, each variant (the cleaned text
and the raw control), and each channel, the effects GitHub had.

Effects are named in `skills/verify-forge-text/SKILL.md`. Nothing here talks
to the forge except one read of the repository's merged pull requests, which
dates each merge.

    python3 -I classify.py --repo OWNER/REPO --corpus corpus.json \
        --standin cleaned.json --date YYYY-MM-DD --out github.json \
        --states state1.json [state2.json ...]

A key in a later state file replaces the same key in an earlier one, so a
case can be sent again.
"""

import argparse
import json
import re
import subprocess
import sys
from html.parser import HTMLParser

CHANNELS = ("pr_title", "pr_body", "squash_subject", "squash_message", "commit_message")

# The channel a pull request of each role is read through before it is merged,
# and the one its merge commit is read through after: role A carries the text in
# its title, B in its body, C in the message of its pushed commit.
CHANNEL_OF_ROLE = {
    "A": ("pr_title", "squash_subject"),
    "B": ("pr_body", "squash_message"),
    "C": ("commit_message", "commit_message"),
}

# Tags that GitHub's own Markdown never writes, so each comes from raw HTML.
RAW_HTML_TAGS = {
    "b", "i", "u", "kbd", "details", "summary", "sub", "sup", "ins", "center", "font",
    "small", "big", "mark", "abbr", "picture", "source", "video", "audio", "iframe",
    "style", "script",
}
DIAGRAM_LANGS = {"mermaid", "geojson", "topojson", "stl"}


class Tags(HTMLParser):
    """Collects the start tags of a fragment with their attributes."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.tags = []

    def handle_starttag(self, tag, attrs):
        self.tags.append((tag, dict(attrs)))

    handle_startendtag = handle_starttag


def classify_html(html, own_number, needle=None):
    """The effects of one rendered fragment; `own_number` is the pull request
    the fragment belongs to, whose own reference is no effect."""
    effects = set()
    parser = Tags()
    parser.feed(html or "")
    for tag, attrs in parser.tags:
        classes = (attrs.get("class") or "").split()
        if tag == "a":
            if "user-mention" in classes or "team-mention" in classes:
                effects.add("mention")
            elif "issue-link" in classes:
                target = attrs.get("data-url") or attrs.get("href") or ""
                found = re.search(r"/(?:issues|pull)/(\d+)$", target)
                if not found or int(found.group(1)) != own_number:
                    effects.add("issue_reference")
            elif "anchor" not in classes and attrs.get("href"):
                effects.add("link")
        elif tag == "span" and "issue-keyword" in classes:
            effects.add("closes_issue")
        elif tag == "img" and "emoji" not in classes:
            effects.add("image")
        elif tag in RAW_HTML_TAGS:
            effects.add("html_element")
        elif tag == "pre" and (attrs.get("lang") or "").lower() in DIAGRAM_LANGS:
            effects.add("diagram")
        elif tag == "math-renderer" or "data-type" in attrs:
            math = tag == "math-renderer" or attrs.get("data-type") in (None, "math")
            effects.add("math" if math else "diagram")
    if needle and needle not in html:
        effects.add("hidden_text")

    return effects


def load_states(paths):
    """Merges the state files; a key of a later file replaces an earlier one,
    and the replaced records are kept apart, since the forge still shows what
    they did."""
    prs, superseded, events, runs = {}, [], {"1": {}, "2": {}}, {}
    collected = False
    for path in paths:
        with open(path) as handle:
            state = json.load(handle)
        for key, record in state["prs"].items():
            if key in prs:
                superseded.append(prs[key])
            prs[key] = record
        if "timelines" in state and "runs" in state:
            collected = True
        for number, timeline in state.get("timelines", {}).items():
            for event in timeline:
                events[number][event.get("id") or json.dumps(event, sort_keys=True)] = event
        for run in state.get("runs", []):
            runs[run["id"]] = run
    if not collected:
        sys.exit("no state file holds the timelines and workflow runs: a run did not finish")

    return prs, superseded, events, runs


def merge_times(repo):
    merged = {}
    page = 1
    while True:
        listing = subprocess.run(
            ["gh", "api", f"repos/{repo}/pulls?state=closed&per_page=100&page={page}"],
            capture_output=True, text=True, check=True,
        ).stdout
        pulls = json.loads(listing)
        for pull in pulls:
            if pull.get("merged_at"):
                merged[pull["number"]] = pull["merged_at"]
        if len(pulls) < 100:
            return merged
        page += 1


def closed_at(events, number, moment):
    """Whether target issue `number` was closed just before `moment`, replaying
    its timeline."""
    closed = False
    for event in sorted(events[number].values(), key=lambda event: event["created_at"]):
        if event["created_at"] >= moment:
            break
        if event.get("event") == "closed":
            closed = True
        elif event.get("event") == "reopened":
            closed = False

    return closed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--standin", required=True,
                        help="the cleaned corpus written with the stand-in names")
    parser.add_argument("--date", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--states", nargs="+", required=True)
    args = parser.parse_args()

    with open(args.corpus) as handle:
        corpus = json.load(handle)
    with open(args.standin) as handle:
        standin = json.load(handle)
    owner, repo_name = args.repo.split("/")
    categories = {case["id"]: case["category"] for case in corpus["cases"]}
    needles = {case["id"]: case.get("needle") for case in corpus["cases"]}
    prs, superseded, timelines, runs = load_states(args.states)
    prs = {key: record for key, record in prs.items() if record["id"] in categories}
    problems = []

    # Every pull request of every case and variant is there, finished, and was
    # sent the text the stand-in file says, with the real names put back.
    expected = {(case["id"], variant, role) for case in corpus["cases"]
                for variant in ("cleaned", "control") for role in CHANNEL_OF_ROLE}
    found = {(r["id"], r["variant"], r["role"]) for r in prs.values()}
    if expected != found:
        problems.append(f"{len(expected - found)} pull requests missing, {len(found - expected)} unknown")
    for key, record in prs.items():
        if not (record.get("done") and record.get("pre") and record.get("post")):
            problems.append(f"{key} is unfinished or has no snapshot")
            continue
        if record["variant"] == "cleaned":
            want = {channel: (text or "").replace(corpus["owner"], owner).replace(corpus["repo"], repo_name)
                    for channel, text in standin[record["id"]].items()}
            if {channel: record.get("sent", {}).get(channel) or "" for channel in want} != want:
                problems.append(f"{key} was sent text other than the stand-in file holds")
    if problems:
        sys.exit("\n".join(problems[:20]))

    by_number = {record["number"]: record for record in prs.values()}
    old_numbers = {record["number"] for record in superseded if "number" in record}
    old_commits = {sha for record in superseded
                   for sha in (record.get("oid"), (record.get("merge") or {}).get("sha")) if sha}
    merged_at = merge_times(args.repo)
    shas_with_runs = {run["head_sha"] for run in runs.values()}

    # The innocuous commits of title and body pull requests that touch the
    # workflow's paths must have run, or a missing run proves nothing.
    baseline = [record["oid"] for record in prs.values()
                if categories[record["id"]] == "skip" and record["role"] in "AB"]
    if not all(oid in shas_with_runs for oid in baseline):
        sys.exit("the workflow did not run for a commit it must run for; wait and collect again")

    # A closing only shows while the target issues are open when a pull request
    # merges, which parallel runs can spoil.
    for record in prs.values():
        if categories[record["id"]] == "closing":
            for number in timelines:
                if closed_at(timelines, number, merged_at[record["number"]]):
                    sys.exit(f"target issue {number} was closed when {record['id']} merged; send it again")

    effects = {}

    def add(record, channel, found):
        effects.setdefault((record["id"], record["variant"], channel), set()).update(found)

    for record in prs.values():
        pre_channel, post_channel = CHANNEL_OF_ROLE[record["role"]]
        number = record["number"]
        needle = needles[record["id"]]
        pre, post = record["pre"], record["post"]
        if record["role"] == "A":
            add(record, pre_channel, classify_html(pre["titleHTML"], number, needle))
            add(record, post_channel, classify_html(post["messageHeadlineHTML"], number, needle))
        elif record["role"] == "B":
            add(record, pre_channel, classify_html(pre["bodyHTML"], number, needle))
            add(record, post_channel, classify_html(post["messageBodyHTML"], number, needle))
        else:
            for node in pre["commits"]["nodes"]:
                commit = node["commit"]
                html = commit["messageHeadlineHTML"] + commit["messageBodyHTML"]
                add(record, pre_channel, classify_html(html, number, needle))
            html = post["messageHeadlineHTML"] + post["messageBodyHTML"]
            add(record, post_channel, classify_html(html, number, needle))
        if pre.get("isDraft"):
            add(record, pre_channel, {"draft"})
        if pre["closingIssuesReferences"]["nodes"]:
            add(record, pre_channel, {"closes_issue"})

    # Timelines of the two target issues: a cross reference names the pull
    # request it came from; a commit reference or closing names the commit,
    # and a closing with no commit is a pull request body's, made by the merge
    # just before it. Every event belongs to a pull request of this run or to
    # one it replaced.
    commit_owner = {}
    for record in prs.values():
        if record["role"] == "C":
            commit_owner[record["oid"]] = (record, "commit_message")
        commit_owner[record["merge"]["sha"]] = (record, CHANNEL_OF_ROLE[record["role"]][1])
    unowned = []
    attributed = {"cross-referenced": 0, "referenced": 0, "closed": 0}
    for events in timelines.values():
        for event in events.values():
            kind = event.get("event")
            if kind == "cross-referenced":
                source = (event.get("source") or {}).get("issue") or {}
                record = by_number.get(source.get("number"))
                if record:
                    add(record, CHANNEL_OF_ROLE[record["role"]][0], {"issue_reference"})
                    attributed[kind] += 1
                elif source.get("number") not in old_numbers:
                    unowned.append((kind, source.get("number")))
            elif kind in ("referenced", "closed") and event.get("commit_id"):
                owned = commit_owner.get(event["commit_id"])
                if owned:
                    add(owned[0], owned[1],
                        {"issue_reference" if kind == "referenced" else "closes_issue"})
                    attributed[kind] += 1
                elif event["commit_id"] not in old_commits:
                    unowned.append((kind, event["commit_id"][:7]))
            elif kind == "closed":
                before = [(merged_at[record["number"]], record) for record in prs.values()
                          if record["role"] == "B" and categories[record["id"]] == "closing"
                          and merged_at[record["number"]] <= event["created_at"]]
                if before:
                    add(max(before, key=lambda pair: pair[0])[1], "squash_message", {"closes_issue"})
                    attributed[kind] += 1
                else:
                    unowned.append((kind, event["created_at"]))
    if unowned or not all(attributed.values()):
        sys.exit(f"events no pull request owns: {unowned}; attributed: {attributed}")

    # Skipped checks: a pushed or merged commit of a skip case that no workflow
    # run belongs to.
    for record in prs.values():
        if categories[record["id"]] != "skip":
            continue
        if record["role"] == "C" and record["oid"] not in shas_with_runs:
            add(record, "commit_message", {"checks_skipped"})
        if record["merge"]["sha"] not in shas_with_runs:
            add(record, CHANNEL_OF_ROLE[record["role"]][1], {"checks_skipped"})

    observed = {"forge": "github", "checked": args.date, "cases": {}}
    for case in corpus["cases"]:
        entry = {"input": case["text"], "sent": standin[case["id"]], "cleaned": {}, "control": {}}
        for variant in ("cleaned", "control"):
            for channel in CHANNELS:
                found = effects.get((case["id"], variant, channel), set())
                entry[variant][channel] = sorted(found)
        observed["cases"][case["id"]] = entry
    with open(args.out, "w") as handle:
        json.dump(observed, handle, indent=2)
        handle.write("\n")
    print(f"{len(prs)} pull requests, events attributed: {attributed}", file=sys.stderr)


if __name__ == "__main__":
    main()

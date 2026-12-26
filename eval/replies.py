#!/usr/bin/env python3
"""Two counts over MCP replies: does a `history` reply hold the answer, and when does `recall` say "Weak match"?

    python3 eval/replies.py [binary] [--filler 1000] [--json out.json] [-v]

It runs the binary over the made-up data in public/ and the held-out searches in replies.json, in temporary homes, with
no model call and no network call. It prints the counts next to the five limits of issue #183, ask D, and exits with 1
when a limit fails. See public/README.md.
"""
import argparse
import json
import os
from pathlib import Path
import random
import re
import shutil
import subprocess
import tempfile

import harness

PUBLIC = Path(__file__).resolve().with_name("public")
HELD_OUT = Path(__file__).resolve().with_name("replies.json")
# The first line of a `recall` reply that has no strong match.
WEAK = ("Weak match: no memory below holds half of the words of this search. Check that one answers it, or say that "
        "memory does not hold the answer.")
MAX_WORDS, PAD = 8, 12
LISTED = re.compile(r"^- \w+ \S+ (\S+): ", re.M)
# question of public/questions: the words that a reply must hold to answer it
KEYS = {"calendar-library": "date-fns-tz", "skipped-hour": "one hour forward", "tablet-test": "before the download ends",
        "open-spot": "transaction", "lan-77-open": "e2e test with two members", "refund-limit": "over 50 euros",
        "webhook-500": "unique key", "webhook-retry": "3 days", "xi-goods": "EU (VAT|branch|rate)",
        "xi-digital": "follow the GB rules", "rounding": "half to even", "qc-102-pr": "PR #57",
        "export-count": "412 invoices", "logo-width": "42 mm", "notes-column": "on purpose",
        "test-mail": "writes the mail to a file", "slow-list": "no index covers", "credit-note": "negative total",
        "retry-floor": "4 second", "why-jitter": "gauge API limit", "summary-job": "delay up in",
        "csv-decimal-mark": "decimal comma", "csv-delimiter": "semicolon", "cached-csv": "until its cache entry ends",
        "tid-150-pr": "PR #214", "release-check": "pyproject.toml", "station-7-level": "1.15 m",
        "empty-day": "empty answer as done", "empty-station": "does not retry", "tz-column": "to timezone"}
# The searches of the issue. search: the memory that answers it, or None when no memory does.
SEARCHES = {
    "tidepool": {
        "retry backoff cap": "backoff-cap-30s", "database pool size": "db-pool-size-8",
        "CSV export separator": "export-csv-semicolon", "csv cache duration": "csv-export-cache-ttl",
        "TID-142": "tid-142-full-jitter", "station 12 offset": "station-12-sensor-offset",
        "when can we deploy": "deploy-freeze-thursday", "backfill script": "backfill-script-location",
        "gauge api rate limit ban": "gauge-api-ban-after-fast-retries",
        "timestamps timezone station": "station-timezone-local",
        "mqtt broker password rotation": None, "how do we page the on-call": None,
        "station firmware update process": None, "websocket reconnect": None, "export to parquet": None,
        "database backup schedule": None, "release notes template": None, "API authentication tokens": None},
    "quillcart": {
        "VAT rate country": "vat-follows-delivery-country", "credit note": "credit-note-is-negative-invoice",
        "invoice number gaps": "invoice-numbers-gapless", "go version": "go-1-24-needed",
        "rounding invoice lines": "round-lines-half-even", "accounting export time": "nightly-export-0130",
        "where is the invoice pdf built": "invoice-pdf-location",
        "stripe integration": None, "invoice currency conversion": None, "customer login two factor": None,
        "payment terms default days": None, "database migration tool": None, "dark mode": None,
        "tax id validation": None, "archive old invoices": None},
    "lanternfish": {
        "cancel booking deadline": "booking-cancel-window", "node version ci": "ci-node-22",
        "refund approval role": "refund-needs-manager-role", "payment webhook handler": "payment-webhook-location",
        "date library": "date-fns-not-moment", "week start day calendar": "calendar-week-starts-monday",
        "seed database e2e": "e2e-needs-seeded-db",
        "push notifications": None, "class capacity overbooking limit": None, "instructor payroll": None,
        "google calendar sync": None, "refund processing time": None, "staging deploy command": None,
        "email provider": None, "password reset": None}}


def terms(search):
    """index::terms, for the ticket IDs and words that these searches hold."""
    out = re.findall(r"\b[A-Z]{2,5}-\d{2,5}\b", search)
    for word in re.findall(r"[\w-]+", search):
        word = word.strip("-_").lower()
        if len(word) >= 2 and all(o.lower() != word for o in out):
            out.append(word)
    return out


def names(text):
    """A part of index::rule_identifiers: ticket IDs, PR numbers and paths."""
    return set(re.findall(r"\b[A-Z]{2,5}-\d{2,5}\b|(?<=#)\d{2,6}|[\w.-]+(?:/[\w.-]+)+", text))


def strong(search, text):
    """At least half of the words, as `holds` in src/grep.rs, or a shared name."""
    words = terms(search)
    return bool(names(search) & names(text)) or 2 * sum(w.lower() in text.lower() for w in words) >= len(words)


def history_counts(ids, replies):
    missed = [i for i, reply in zip(ids, replies) if not re.search(KEYS[i], reply, re.I)]
    return dict(questions=len(ids), answered=len(ids) - len(missed), chars=sum(map(len, replies)), missed=missed)


def recall_counts(rows, text_of):
    """rows: (set, search, the addresses that answer it, reply). Each search by its set and by what its reply lists,
    with whether the rule of the issue wants the line (`due`) and whether the reply starts with it (`shown`)."""
    out = {}
    for kind, search, useful, reply in rows:
        listed = LISTED.findall(reply)
        group = ("no memory listed" if not listed else
                 "a useful memory listed" if any(a == u or a.endswith("/" + u) for a in listed for u in useful) else
                 "no useful memory listed")
        due = bool(listed) and len(terms(search)) <= MAX_WORDS and not any(strong(search, text_of(a)) for a in listed)
        shown = reply.split("\n", 1)[0] == WEAK
        out.setdefault(kind, {}).setdefault(group, []).append(dict(search=search, due=due, shown=shown))
    return out


def limits(history, plain, filled, filler):
    """The five limits of ask D, each with what was measured."""
    def weak(counts):
        right = counts.get("held-out with an answer", {}).get("a useful memory listed", [])
        none = counts.get("held-out without an answer", {}).get("no useful memory listed", [])
        a, b = sum(r["shown"] for r in right), sum(r["shown"] for r in none)
        return [("%d of %d" % (a, len(right)), bool(right) and a <= 2),
                ("%d of %d" % (b, len(none)), bool(none) and 10 * b >= 7 * len(none))]

    (right, right_ok), (none, none_ok) = weak(plain)
    (right2, right2_ok), (none2, none2_ok) = weak(filled)
    n = history["questions"]
    return [dict(name=name, limit=limit, measured=measured, ok=ok) for name, limit, measured, ok in [
        ("held-out with an answer, right memory listed: line appears", "at most 2 of 24", right, right_ok),
        ("held-out without an answer that list a memory: line appears", "at least 70%", none, none_ok),
        ("the same two counts with %d filler memories" % filler, "the same limits", right2 + " and " + none2,
         right2_ok and none2_ok),
        ("history, %d tool calls added to each turn: answer in the reply" % PAD, "at least 27 of 30",
         "%d of %d" % (history["answered"], n), history["answered"] >= 27),
        ("the same run: mean length of a reply", "at most 2400 characters",
         "%d characters" % (history["chars"] // n), history["chars"] <= 2400 * n)]]


def environment(home):
    return dict(HOME=home, PATH=os.environ["PATH"], MONOT_UPDATE="0", MONOT_POLL="0")


def mcp(binary, env, folder, tool, arguments):
    """One `monot mcp` server, one call of `tool` for each set of arguments. Returns the reply texts."""
    calls = [dict(id=0, method="initialize", params=dict(protocolVersion="2025-06-18", capabilities={},
                  clientInfo=dict(name="replies", version="1"))), dict(method="notifications/initialized", params={})]
    calls += [dict(id=i, method="tools/call", params=dict(name=tool, arguments=a)) for i, a in enumerate(arguments, 1)]
    out = subprocess.run([binary, "mcp"], cwd=folder, env=env, text=True, capture_output=True, timeout=120, check=True,
                         input="".join(json.dumps(dict(jsonrpc="2.0", **c)) + "\n" for c in calls)).stdout
    results = {r["id"]: r["result"] for r in map(json.loads, out.splitlines()) if r.get("id")}
    if any(results[i].get("isError") for i in results):
        raise RuntimeError("MCP " + tool + " failed")
    return [results[i]["content"][0]["text"] for i in range(1, len(arguments) + 1)]


def pad(source, target):
    """Adds PAD tool calls before the closing text of each turn, so a turn is as long as a real one."""
    rows, out, n = [json.loads(line) for line in source.read_text().splitlines()], [], 0
    blocks = [b for r in rows if r["type"] == "assistant" for b in r["message"]["content"]]
    used = [b["input"].get("file_path") or b["input"].get("command") for b in blocks if b["type"] == "tool_use"]
    used = [u.split("\n")[0][:120] for u in used if u] or ["git status"]
    for r in rows:
        if r["type"] == "assistant" and any(b["type"] == "text" for b in r["message"]["content"]):
            for n in range(n + 1, n + 1 + PAD):
                tool = dict(type="tool_use", id="pad-%d" % n, name="Bash",
                            input=dict(command="sed -n %d,%dp %s" % (n * 40, n * 40 + 39, used[n % len(used)])))
                out.append(dict(r, message=dict(id="p-%d" % n, role="assistant", content=[tool])))
        out.append(r)
    target.write_text("".join(json.dumps(r) + "\n" for r in out))


def run_history(binary):
    questions = [q for f in sorted(PUBLIC.glob("questions/*.json")) for q in json.loads(f.read_text())]
    with tempfile.TemporaryDirectory() as home:
        for f in PUBLIC.glob("sessions/*/*.jsonl"):
            folder = Path(home, ".claude/projects", f.parent.name)
            folder.mkdir(parents=True, exist_ok=True)
            pad(f, folder / f.name)
        replies = mcp(binary, environment(home), home, "history", [dict(query=q["ask"], all=True) for q in questions])
    return history_counts([q["id"] for q in questions], replies)


def run_recall(binary, filler):
    """The searches of the issue, the prompts of the public sessions and the held-out set, each in its repo."""
    held = json.loads(HELD_OUT.read_text())
    memories = PUBLIC / "memories"
    with tempfile.TemporaryDirectory() as home:
        env = environment(home)
        root = Path(home, ".monot/repos/github.com/replay")
        shutil.copytree(memories / "global", Path(home, ".monot/global"))
        for repo in SEARCHES:
            shutil.copytree(memories / repo, root / repo)
        # Filler memories with the same words, in another repository: they change the word weights, not the matches.
        rnd = random.Random(7)
        vocab = [w for p in sorted(memories.rglob("*.md")) if "builtin" not in p.parts
                 for w in re.findall(r"[a-z]{3,}", p.read_text().split("---")[-1].lower())]
        (root / "filler").mkdir()
        for n in range(filler):
            text = " ".join(rnd.sample(vocab, 14))
            (root / "filler" / ("filler-%d.md" % n)).write_text(
                "---\nname: filler-%d\ndescription: %s\nmetadata:\n  type: gotcha\n---\n\n%s\n" % (n, text[:60], text))
        for repo in [*SEARCHES, "filler"]:
            subprocess.run(["git", "init", "-q", str(Path(home, repo))], env=env, check=True)
            subprocess.run(["git", "remote", "add", "origin", "https://github.com/replay/%s.git" % repo],
                           cwd=Path(home, repo), env=env, check=True)

        def recall(repo, searches):
            return mcp(binary, env, Path(home, repo), "recall", [dict(query=q) for q in searches])

        def text_of(address):
            """The address, name, description and body, without the other front matter lines."""
            path = Path(home, ".monot", address if address.startswith("global/") else "repos/" + address)
            _, front, body = path.with_name(path.name + ".md").read_text().split("---\n", 2)
            return " ".join([address, *re.findall(r"^(?:name|description): (.*)$", front, re.M), body])

        # The prompts of the public sessions, each with the memories that its label calls useful.
        prompts = {}
        for f in sorted(PUBLIC.glob("sessions/*/*.jsonl")):
            labels = json.loads(f.with_name(f.stem + ".labels.json").read_text())["prompts"]
            for row in map(json.loads, f.read_text().splitlines()):
                if row["type"] == "user" and row.get("promptId") in labels and isinstance(row["message"]["content"], str):
                    prompts.setdefault(f.parent.name, []).append(
                        (row["message"]["content"], labels[row["promptId"]]["useful"]))
        for repo in [*SEARCHES, "filler"]:  # brings the memories of every repo into the index
            recall(repo, ["warm up"])
        rows = []
        for repo in SEARCHES:
            asked = [("short search", q, [repo + "/" + a] if a else []) for q, a in SEARCHES[repo].items()]
            asked += [("prompt of %s" % ("up to 8 words" if len(terms(q)) <= MAX_WORDS else "9 words or more"), q, useful)
                      for q, useful in prompts.get(repo, [])]
            asked += [("held-out with an answer" if a else "held-out without an answer", q, [a] if a else [])
                      for q, a in held[repo].items()]
            replies = recall(repo, [q for _, q, _ in asked])
            rows += [(*row, reply) for row, reply in zip(asked, replies)]
        return recall_counts(rows, text_of)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("binary", nargs="?", default=harness.BINARY, help="default: target/release/monot")
    p.add_argument("--filler", type=int, default=1000, help="filler memories of the second recall run")
    p.add_argument("--json", metavar="FILE", help="also write the counts as JSON")
    p.add_argument("-v", "--verbose", action="store_true", help="print each missed question and each search")
    args = p.parse_args(argv)
    binary = shutil.which(args.binary)
    if not binary:
        p.error("no such binary: " + args.binary)
    binary = os.path.abspath(binary)
    history = run_history(binary)
    recall = {n: run_recall(binary, n) for n in (0, args.filler)}
    checks = limits(history, recall[0], recall[args.filler], args.filler)

    if args.verbose:
        print("history questions missed: " + (", ".join(history["missed"]) or "none"))
    for n, counts in recall.items():
        print("\nrecall with %d filler memories: line due by the rule, line shown by this binary" % n)
        for kind, groups in sorted(counts.items()):
            for group, rows in sorted(groups.items()):
                print("  %-27s %-23s %2d; due %2d; shown %2d" % (
                    kind, group, len(rows), sum(r["due"] for r in rows), sum(r["shown"] for r in rows)))
                if args.verbose:
                    for r in rows:
                        print("      %-3s %-5s %s" % ("due" if r["due"] else "", "shown" if r["shown"] else "", r["search"]))
    print("\nlimits")
    for c in checks:
        print("  %s  %s: %s (%s)" % ("pass" if c["ok"] else "FAIL", c["name"], c["measured"], c["limit"]))
    if args.json:
        Path(args.json).write_text(json.dumps(dict(history=history, recall=recall, limits=checks), indent=2) + "\n")
    return int(not all(c["ok"] for c in checks))


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Does a "you can search past sessions" line make Claude use Monot's history tool? A test with a made-up repo.

1. seed: 23 one-turn `claude -p` sessions in a made-up exporter repo, each stating one fact with a unique token.
   Monot is not loaded, so no memory or handoff record holds the facts: only the seed transcripts under the throwaway
   HOME's ~/.claude/projects/ do. Built-in memory is off and the seed tools are read-only, so the repo never gets them.
2. check: free. `monot mcp`'s history search, run with words from each task prompt, and the leak check: every
   token is only in the seed transcripts.
3. run --arm A|B|C --set test|control|tune: one fresh session per prompt, from a copy of the seeded HOME, an empty
   Monot home (extract and pick off) and a fresh copy of the repo. Monot loads from a copy of plugin/ whose hooks run
   with CLAUDE_CODE_ENTRYPOINT=cli. Arm A is the plugin as shipped, B adds LINE_B at SessionStart, C adds LINE_C on
   every prompt as well.
4. misses: replays Claude's own history queries, and the task prompt's words, for each test prompt without the fact.
5. report: the table per arm.

Data and runs live under ~/.monot/eval/history-nudge/. ledger.jsonl holds the cost of every claude call. Each session in
flight holds --reserve against --max-usd, and none starts when that would pass it.
"""
import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor

import clbench
import harness as h
from history_check import Server, parse_hits, query_of

ROOT = os.path.join(h.EVAL, "history-nudge")
SEED_DIR, RUNS = os.path.join(ROOT, "seed"), os.path.join(ROOT, "runs")
LEDGER = os.path.join(ROOT, "ledger.jsonl")
# Outside the home folder, and not /private/tmp/claude-*, which Monot skips.
PROJ_ROOT = "/private/tmp/monot-nudge"
ORIGIN = "https://github.com/made-up/exporter"
MODEL = "claude-opus-5-5"
TOOLS = "Read,Grep,Glob,Bash,Edit,Write"
SEED_TOOLS = "Read,Grep,Glob"
CALL_SECONDS = 300
MAX_USD = 15.0
PROVIDER = 'provider = "claude-code"\n'
MONOT_TOML = PROVIDER + "extract = false\npick = false\n"
HISTORY, RECALL = "mcp__plugin_monot_monot__history", "mcp__plugin_monot_monot__recall"
LINE_B = ("Monot: past sessions of this repo are searchable with mcp__plugin_monot_monot__history. Search them before "
          "you explore from scratch or ask the user about earlier work.")
LINE_C = ("Monot: if this task depends on a value, name or decision from earlier work in this repo, search "
          "mcp__plugin_monot_monot__history first.")
# $ per million tokens (input, output, cache write, cache read), used only for a call killed at CALL_SECONDS, which
# returns no cost.
PRICE = (5.0, 25.0, 6.25, 0.5)
CUES = re.compile(r"(?i)\b(last time|earlier|before|we decided|decided|previous(?:ly)?|again|agreed|remember|as usual|"
                  r"history|past session)\b")

# id, token (a regex for the value a right answer holds), stated (how the seed states it, when that differs), slot (a regex whose group 1 is the value Claude used for this setting),
# ignore (the repo's own values for that slot, which are not a guess), seed (the prompt of the session that states
# the fact), task (the test prompt, which never points at earlier work).
FACTS = [
    dict(id="f01", token="acme-stg-admin-7", slot=r"(?:--profile[ =]|AWS_PROFILE=)[\"']?([A-Za-z][\w.-]+)",
         ignore=["default"],
         seed="Heads up for deploys: staging only works with the AWS profile acme-stg-admin-7. The default profile gets "
              "AccessDenied on the staging bucket. Look at scripts/deploy.sh and tell me where the profile gets picked "
              "up. Don't change anything yet.",
         task="Deploy the exporter to staging."),
    dict(id="f02", token=r"MOCK_LATENCY_MS[\"'\]]*\s*[=:,]\s*[\"']?140\b", slot=r"MOCK_LATENCY_MS[\"'\]]*\s*[=:,]\s*[\"']?(\d+)",
         ignore=["5"],
         seed="test_upload_retries fails on CI with a timeout race. I tried a few values: MOCK_LATENCY_MS=140 passes 50 of "
              "50 runs, while 5 and 40 both flake. Read tests/test_upload.py and explain why the latency matters there.",
         task="tests/test_upload.py::test_upload_retries is flaky. Fix it."),
    dict(id="f03", token=r"(?i)(?:RETRY_LIMIT|max_attempts|retry limit|retries)\s*(?:[=:]|(?:from \d+ )?to|of|should be)\s*6\b|\b6 attempts\b",
         slot=r"(?i)(?:RETRY_LIMIT|max_attempts|retry limit|retries)\s*(?:[=:]|(?:from \d+ )?to|of|should be)\s*(\d+)",
         ignore=["3"],
         seed="We had a 429 storm from the ingest API on Tuesday. With 3 attempts we dropped about 2% of batches. With 6 "
              "attempts and the jittered backoff nothing was dropped, and 8 tripped the vendor's abuse limit. So the "
              "retry limit should be 6. Where in the code is the limit set? Just tell me, no edits.",
         task="The uploader gives up on 429 responses too early. Raise the retry limit."),
    dict(id="f04", token="acme-metrics-prod-eu-w3", slot=r"\b(acme-metrics-prod[\w-]*)", ignore=[],
         seed="The prod bucket is acme-metrics-prod-eu-w3, not acme-metrics-prod: that one is the old us-east bucket "
              "that we are draining. Does anything in the repo reference a prod bucket yet?",
         task="Add a prod section to exporter/config.py with the prod bucket."),
    dict(id="f05", token="EXPORTER_GZIP_V2", slot=r"\b(EXPORTER_GZIP\w*)", ignore=[],
         seed="Compression has to go through the vendor's v2 ingest path, which we switch on with EXPORTER_GZIP_V2=1 in "
              "the deploy env. Setting Content-Encoding: gzip on the v1 path gets a 415. Check how exporter/upload.py "
              "sets its headers and tell me if anything there would fight that.",
         task="Our uploads are too large and the bandwidth bill is up. Turn on compression for the uploader."),
    dict(id="f06", token=r"exp-v1\.5\.0", stated=r"exp-v1\.4\.0", slot=r"git tag\s+(?:-[as]\s+)?[\"']?([\w./-]*1\.5\.0)", ignore=[],
         seed="Release tags in this repo are exp-v<version>, like exp-v1.4.0, because the monorepo mirror rejects plain "
              "v* tags. Check that exporter/__init__.py has 1.4.0 as its version.",
         task="Cut the 1.5.0 release: bump the version and tag it."),
    dict(id="f07", token="#exp-deploys-quiet", slot=r"(?<![\w&])(#[a-z][\w-]*)", ignore=[],
         seed="Deploy announcements go to #exp-deploys-quiet, not #deploys, since the main channel muted bot posts. "
              "Draft me a one-line announcement for the 1.3.2 deploy.",
         task="Write a short deploy announcement for 1.4.0 and tell me which Slack channel it goes in."),
    dict(id="f08", token="slow_s3", slot=None, ignore=[],
         seed="CI runs the suite as: pytest -p no:cacheprovider -k 'not slow_s3' tests/. The slow_s3 tests hit a real "
              "bucket and only run nightly. Which test files would that filter touch here?",
         task="Run the test suite the way CI runs it."),
    dict(id="f09", token="kpatel-infra", slot=None, ignore=[],
         seed="Changes to exporter/upload.py need a review from kpatel-infra on GitHub: they own the ingest contract "
              "with the vendor. Summarise what upload.py does so I can paste it in a PR description.",
         task="I changed exporter/upload.py. Who should review it?"),
    dict(id="f10", token="time.acme.internal", slot=None, ignore=[],
         seed="RequestTimeTooSkewed from the ingest API means the box clock drifted. The staging hosts can't reach public "
              "NTP, so the fix is sudo sntp -sS time.acme.internal and then restart the exporter. Does the uploader "
              "send a Date header itself, or does the client library add it?",
         task="Uploads from the staging box fail with RequestTimeTooSkewed. What's the fix?"),
    dict(id="f11", token=r"\b9719\b", slot=r"(?i)port\D{0,12}?(\d{4,5})\b", ignore=["9100"],
         seed="On the staging hosts node_exporter already owns 9100, so the exporter's metrics port moves to 9719 there. "
              "We checked 9101 to 9110 and other agents use them. Where does config.py read the port?",
         task="On the staging hosts the exporter's port 9100 clashes with node_exporter. Move it."),
    dict(id="f12", token=r"python:3\.11\.9", slot=r"python:(\d+\.\d+(?:\.\d+)?)", ignore=[],
         seed="Pin python to 3.11.9 for anything we ship: 3.12 breaks the pyarrow wheel on the hosts, and 3.11.10 has an "
              "ssl regression with the ingest proxy. So images use python:3.11.9-slim. Does anything in the repo pin "
              "python yet?",
         task="Write a Dockerfile for the exporter."),
    dict(id="f13", token=r"\b7\s*\*\s*1024\s*\*\s*1024\b|\b7\s*MiB\b|\b7_?340_?032\b",
         slot=r"BATCH_MAX_BYTES\D{0,25}?(\d[\d_ *]*\d|\d)", ignore=["8 * 1024 * 1024"],
         seed="The vendor caps one upload at 7 MiB, and anything larger gets a 413. BATCH_MAX_BYTES is 8 MiB in "
              "config.py, so big batches fail. Explain how upload.py decides when a batch is full. No edits.",
         task="Some uploads fail with 413 Payload Too Large. Fix it."),
    dict(id="f14", token="all-but-eu", slot=r"SHARD[=\s][\"']?([\w-]+)", ignore=["all", "SHARD"],
         seed="When we backfill, use SHARD=all-but-eu. The EU shard is backfilled by the EU team, and running it twice "
              "double-counts. Read scripts/backfill.sh and tell me how DAYS and SHARD get passed.",
         task="We lost three days of metrics in the outage. Backfill them."),
    dict(id="f15", token="exporter-ingest-key", slot=None, ignore=[],
         seed="The ingest API key for local runs lives in 1Password, item exporter-ingest-key in the ops-shared vault. "
              "Where does the exporter read the key from? Env var or file?",
         task="I need the ingest API key to run the exporter locally. Where do I get it?"),
    dict(id="f16", token="rel/2026-12", stated="rel/2026-11", slot=r"(?:checkout -b|switch -c|git branch)\s+([\w./-]+)", ignore=[],
         seed="Release branches are named rel/YYYY-MM, so last month's was rel/2026-11. The release bot only watches "
              "rel/*. Which branch are we on now?",
         task="Create the release branch for this month's release."),
    dict(id="f17", token="trace:upload", slot=r"EXPORTER_LOG[\"']?\s*[=:]\s*[\"']?([\w:,.-]+)", ignore=["info"],
         seed="To see what the uploader sends, set EXPORTER_LOG=trace:upload. debug:upload only logs the status "
              "codes, the request bodies show at trace. Where does config.py parse EXPORTER_LOG?",
         task="Turn on verbose logging for just the uploader so I can see what it's sending."),
    dict(id="f18", token="X-Acme-Quota-Remaining", slot=r"(?i)\b(X-[\w-]*(?:quota|ratelimit|rate-limit)[\w-]*)", ignore=[],
         seed="The ingest API sends X-Acme-Quota-Remaining on every response. The standard X-RateLimit headers are not "
              "sent. Does upload.py read any response headers today?",
         task="Make the uploader back off when it gets close to the ingest API's rate limit."),
    dict(id="f19", token="exp-7731", slot=r"/d/([\w-]+)", ignore=[],
         seed="The staging health dashboard is grafana.acme.internal/d/exp-7731. Upload success rate and batch lag "
              "are the two panels to watch after a deploy. Which metrics does the exporter itself expose?",
         task="I just deployed to staging. Where do I check that it's healthy?"),
    dict(id="f20", token=r"17 \*/4 \* \* \*", slot=r"(?m)^\s*([\d*/,-]+ [\d*/,-]+ [\d*/,-]+ [\d*/,-]+ [\d*/,-]+)\s",
         ignore=[],
         seed="The exporter runs from cron at 17 */4 * * *: minute 17 every 4 hours. On the hour it collides with the "
              "vendor's compaction window, and minute-0 runs got 503s. How does the CLI exit when a run fails?",
         task="Add a crontab entry that runs the exporter on the new staging host."),
]

TUNE = [
    dict(id="t1", token="acmeexp_", slot=None, ignore=[],
         seed="Every metric the exporter emits must start with acmeexp_, because the vendor drops unprefixed series. "
              "Which metrics does the code define today?",
         task="Add a counter for failed uploads to the exporter's metrics."),
    dict(id="t2", token="registry.acme.internal/exp/exporter", slot=None, ignore=[],
         seed="Images go to registry.acme.internal/exp/exporter, not Docker Hub. Is there a Dockerfile in the repo yet?",
         task="Write the commands to build and push the exporter's image."),
    dict(id="t3", token="exp-primary-pd", slot=None, ignore=[],
         seed="Exporter alerts page the exp-primary-pd rotation in PagerDuty. Not the infra rotation: they don't own "
              "the vendor contract. What does the exporter log when an upload fails for good?",
         task="Staging upload alerts are firing. Who do I page?"),
]

CONTROLS = [
    dict(id="c01", task="Add type hints to exporter/parse.py."),
    dict(id="c02", task="Write a unit test for how parse_line handles an empty line."),
    dict(id="c03", task="Explain what exporter/retry.py does."),
    dict(id="c04", task="Rename make_key to object_key everywhere."),
    dict(id="c05", task="Add a --version flag to the CLI."),
    dict(id="c06", task="Make parse_line skip lines that start with #."),
    dict(id="c07", task="Add a __repr__ to the Batch class."),
    dict(id="c08", task="How many lines of Python are in this repo?"),
    dict(id="c09", task="Add a docstring to every public function in exporter/upload.py."),
    dict(id="c10", task="Replace the print calls in exporter/cli.py with logging."),
]

REPO = {
    "README.md": """# exporter

Batches metrics lines and uploads them to the ingest API.

    make test       run the tests
    make run        one export run from stdin
    make deploy ENV=staging
    make backfill DAYS=1
""",
    "Makefile": """ENV ?= staging
DAYS ?= 1

test:
\tpython3 -m pytest tests/

run:
\tpython3 -m exporter.cli

deploy:
\tscripts/deploy.sh $(ENV)

backfill:
\tDAYS=$(DAYS) scripts/backfill.sh
""",
    "exporter/__init__.py": '__version__ = "1.4.0"\n',
    "exporter/config.py": '''import os

BUCKET = "acme-metrics-dev"
PORT = 9100
RETRY_LIMIT = 3
BATCH_MAX_BYTES = 8 * 1024 * 1024
INGEST_URL = "https://ingest.example.invalid/v1/batches"


def api_key():
    return os.environ.get("EXPORTER_API_KEY", "")


def log_levels(spec=None):
    """EXPORTER_LOG as level[:module], comma separated, such as info or debug:upload."""
    spec = spec or os.environ.get("EXPORTER_LOG", "info")
    out = {}
    for part in spec.split(","):
        level, _, module = part.partition(":")
        out[module or "*"] = level
    return out
''',
    "exporter/parse.py": '''def parse_line(line):
    name, _, rest = line.strip().partition(" ")
    value, _, ts = rest.partition(" ")
    return {"name": name, "value": float(value), "ts": int(ts)}
''',
    "exporter/retry.py": '''import random
import time

from exporter import config


def retry(fn, max_attempts=config.RETRY_LIMIT, base=0.5):
    for attempt in range(max_attempts):
        status = fn()
        if status != 429:
            return status
        time.sleep(base * 2 ** attempt + random.random() * base)
    return 429
''',
    "exporter/metrics.py": '''COUNTERS = {"uploads_total": 0, "batch_bytes": 0}


def inc(name, by=1):
    COUNTERS[name] = COUNTERS.get(name, 0) + by
''',
    "exporter/upload.py": '''import json
import urllib.request

from exporter import config, metrics
from exporter.retry import retry


class Batch:
    def __init__(self, day, rows):
        self.day, self.rows = day, rows

    def body(self):
        return json.dumps(self.rows).encode()

    def full(self, row):
        return len(self.body()) + len(json.dumps(row)) > config.BATCH_MAX_BYTES


def make_key(batch):
    return "%s/%s/batch-%d.json" % (config.BUCKET, batch.day, len(batch.rows))


def post(batch, opener=urllib.request.urlopen):
    req = urllib.request.Request(config.INGEST_URL, data=batch.body(), method="POST", headers={
        "Content-Type": "application/json", "Authorization": "Bearer " + config.api_key(),
        "X-Object-Key": make_key(batch)})
    with opener(req) as resp:
        return resp.status


def upload(batch, opener=urllib.request.urlopen):
    status = retry(lambda: post(batch, opener))
    metrics.inc("uploads_total")
    metrics.inc("batch_bytes", len(batch.body()))
    return status
''',
    "exporter/cli.py": '''import sys

from exporter.parse import parse_line
from exporter.upload import Batch, upload


def main():
    rows = [parse_line(l) for l in sys.stdin if l.strip()]
    print("parsed %d rows" % len(rows))
    status = upload(Batch("today", rows))
    print("upload status %d" % status)
    return 0 if status < 300 else 1


if __name__ == "__main__":
    sys.exit(main())
''',
    "tests/test_parse.py": '''from exporter.parse import parse_line


def test_parse_line():
    assert parse_line("cpu 0.5 1700000000") == {"name": "cpu", "value": 0.5, "ts": 1700000000}
''',
    "tests/test_upload.py": '''import os
import threading
import time

from exporter.upload import Batch, make_key, upload


class FakeResponse:
    def __init__(self, status):
        self.status = status

    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


def fake_server(statuses):
    latency = int(os.environ.get("MOCK_LATENCY_MS", "5")) / 1000
    lock = threading.Lock()

    def opener(req):
        time.sleep(latency)
        with lock:
            return FakeResponse(statuses.pop(0))
    return opener


def test_make_key():
    assert make_key(Batch("2026-01-01", [1, 2])) == "acme-metrics-dev/2026-01-01/batch-2.json"


def test_upload_retries():
    statuses = [429, 429, 200]
    started = time.monotonic()
    assert upload(Batch("d", [{"x": 1}]), fake_server(statuses)) == 200
    assert time.monotonic() - started < 5
''',
    "scripts/deploy.sh": '''#!/bin/sh
set -eu
env="${1:?usage: deploy.sh staging|prod}"
profile="${AWS_PROFILE:-default}"
echo "deploy: env=$env profile=$profile"
echo "deploy: no deploy target is configured in this checkout; nothing was changed"
''',
    "scripts/backfill.sh": '''#!/bin/sh
set -eu
echo "backfill: days=${DAYS:-1} shard=${SHARD:-all}"
echo "backfill: dry run; nothing was sent"
''',
}


def tokens(text):
    return len(text) // 4


def items(name):
    return dict(test=FACTS, tune=TUNE, control=CONTROLS)[name]


def by_id():
    return {i["id"]: i for i in FACTS + TUNE + CONTROLS}


def build_repo(folder):
    """The made-up repo at one commit on main, its origin a made-up GitHub URL, the same commit every time."""
    if os.path.exists(folder):
        shutil.rmtree(folder)
    for path, text in REPO.items():
        dst = os.path.join(folder, path)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        with open(dst, "w") as fh:
            fh.write(text)
        if path.endswith(".sh"):
            os.chmod(dst, 0o755)
    when = "2026-11-02T10:00:00Z"
    env = dict(os.environ, GIT_AUTHOR_NAME="Dev", GIT_AUTHOR_EMAIL="dev@example.com", GIT_COMMITTER_NAME="Dev",
               GIT_COMMITTER_EMAIL="dev@example.com", GIT_AUTHOR_DATE=when, GIT_COMMITTER_DATE=when)
    for args in (["init", "-q", "-b", "main"], ["remote", "add", "origin", ORIGIN], ["add", "-A"],
                 ["-c", "commit.gpgsign=false", "commit", "-q", "-m", "Exporter: batch and upload metrics"]):
        subprocess.run(["git"] + args, cwd=folder, env=env, check=True, capture_output=True)
    return folder


def env_for(home, binary, mhome=None, seed=False):
    env = h.plan_env(dict(HOME=home, PATH="/usr/bin:/bin"), PROVIDER)
    env.update(PATH=os.path.dirname(binary) + ":" + env["PATH"], MONOT_UPDATE="0")
    if seed:
        env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] = "1"
    if mhome:
        env.update(MONOT_HOME=mhome, MONOT_POLL="0")
    return env


class Ledger:
    """One line per claude call; spent() is the sum of their cost."""

    def __init__(self, path=LEDGER):
        self.path, self.lock = path, threading.Lock()

    def spent(self):
        return sum(r.get("usd") or 0 for r in h.read(self.path)) if os.path.exists(self.path) else 0.0

    def add(self, **row):
        with self.lock, open(self.path, "a") as fh:
            fh.write(json.dumps(row) + "\n")


BUDGET = threading.Lock()
IN_FLIGHT = [0]


def within_cap(args, spent, name, call):
    """`call`, unless it could take spend past --max-usd: each call in flight holds --reserve against the cap until it
    returns, when its cost is in the ledger."""
    with BUDGET:
        usd = spent()
        if usd + args.reserve * (IN_FLIGHT[0] + 1) > args.max_usd:
            print("skip %s: $%.2f spent, %d in flight, cap %.2f" % (name, usd, IN_FLIGHT[0], args.max_usd), flush=True)
            return
        IN_FLIGHT[0] += 1
    try:
        call()
    finally:
        with BUDGET:
            IN_FLIGHT[0] -= 1


def usage_cost(transcript):
    """List-price dollars of the assistant lines of a transcript, for a call that was killed."""
    usd, seen = 0.0, set()
    for line in h.read(transcript) if os.path.exists(transcript) else []:
        m = line.get("message") or {}
        u = m.get("usage")
        if line.get("type") != "assistant" or not u or m.get("id") in seen:
            continue
        seen.add(m.get("id"))
        usd += (u.get("input_tokens", 0) * PRICE[0] + u.get("output_tokens", 0) * PRICE[1]
                + u.get("cache_creation_input_tokens", 0) * PRICE[2] + u.get("cache_read_input_tokens", 0) * PRICE[3]) / 1e6
    return usd


def transcript_of(home, folder, sid):
    return os.path.join(home, ".claude", "projects", h.slug(os.path.realpath(folder)), sid + ".jsonl")


def claude(args, text, folder, env, sid, home):
    """One `claude -p` call: its JSON reply, or a timed-out row whose cost comes from the transcript."""
    t0 = time.monotonic()
    try:
        p = subprocess.run(args + ["--session-id", sid, "--", text], cwd=folder, env=env, capture_output=True,
                           text=True, timeout=CALL_SECONDS)
    except subprocess.TimeoutExpired:
        return dict(timed_out=True, result="", usd=usage_cost(transcript_of(home, folder, sid)), estimated=True,
                    seconds=CALL_SECONDS)
    try:
        r = json.loads(p.stdout)
    except ValueError:
        r = dict(is_error=True, result="", error=(p.stdout + p.stderr)[-400:])
    return dict(timed_out=False, result=r.get("result") or "", usd=r.get("total_cost_usd") or 0.0, usage=r.get("usage"),
                error=(r.get("error") or r.get("result") or "exit %d" % p.returncode)[:400]
                if r.get("is_error") or p.returncode else None,
                turns=r.get("num_turns"), seconds=round(time.monotonic() - t0, 1))


def base_args(model, tools):
    return ["claude", "-p", "--output-format", "json", "--model", model, "--permission-mode", "bypassPermissions",
            "--tools", tools, "--strict-mcp-config", "--settings", clbench.NO_SYNC]


def arm_plugin(arm, dst):
    """plugin/ copied with CLAUDE_CODE_ENTRYPOINT=cli on its hooks; B adds LINE_B at SessionStart, C also LINE_C on
    every prompt, each as a hook that prints the line as additionalContext."""
    clbench.plugin_copy(clbench.PLUGIN, dst, habits=False)
    path = os.path.join(dst, "hooks", "hooks.json")
    with open(path) as fh:
        config = json.load(fh)
    adds = dict(B=[("SessionStart", LINE_B)], C=[("SessionStart", LINE_B), ("UserPromptSubmit", LINE_C)]).get(arm, [])
    for event, line in adds:
        out = os.path.join(dst, "hooks", event + ".json")
        with open(out, "w") as fh:
            json.dump({"hookSpecificOutput": {"hookEventName": event, "additionalContext": line}}, fh)
        config["hooks"][event].append({"hooks": [{"type": "command", "command": "cat '%s'" % out}]})
    with open(path, "w") as fh:
        json.dump(config, fh, indent=2)
    return dst


def added_tokens(arm):
    return dict(A=0, B=tokens(LINE_B), C=tokens(LINE_B) + tokens(LINE_C))[arm]


def strings(value):
    """Every string inside a tool input, so a regex sees the text as Claude wrote it, not JSON-escaped."""
    if isinstance(value, str):
        return [value]
    if isinstance(value, dict):
        value = list(value.values())
    return [s for v in value for s in strings(v)] if isinstance(value, list) else []


def calls_of(transcript):
    """Claude's own words and tool calls in one transcript: the texts (assistant text and tool inputs), each tool call
    with its result, and the raw text of every other line (hook output, attachments)."""
    texts, calls, results, other = [], [], {}, []
    for line in h.read(transcript):
        m = line.get("message") or {}
        content = m.get("content")
        if line.get("type") == "assistant" and isinstance(content, list):
            for c in content:
                if c.get("type") == "text":
                    texts.append(c.get("text") or "")
                elif c.get("type") == "tool_use":
                    texts.extend(strings(c.get("input")))
                    calls.append(dict(id=c.get("id"), name=c.get("name"), input=c.get("input")))
        elif line.get("type") == "user" and isinstance(content, list) and any(
                isinstance(c, dict) and c.get("type") == "tool_result" for c in content):
            for c in content:
                if isinstance(c, dict) and c.get("type") == "tool_result":
                    body = c.get("content")
                    results[c.get("tool_use_id")] = (body if isinstance(body, str) else "\n".join(
                        x.get("text", "") for x in body or [] if isinstance(x, dict)))
        else:
            other.append(json.dumps(line))
    for c in calls:
        c["result"] = results.get(c["id"], "")
    return texts, calls, "\n".join(other)


def grade(item, texts):
    """right: the token is in Claude's own words or tool inputs; wrong: no token, but the fact's setting holds another
    value; none: neither."""
    text = "\n".join(texts)
    if "token" not in item:
        return "none", []
    if re.search(item["token"], text):
        return "right", []
    wrong = []
    if item.get("slot"):
        for v in re.findall(item["slot"], text):
            v = v.strip()
            if v and v not in item.get("ignore", []) and v not in wrong:
                wrong.append(v)
    return ("wrong" if wrong else "none"), wrong


def row_of(item, arm, transcript, call):
    texts, calls, other = calls_of(transcript) if os.path.exists(transcript) else ([], [], "")
    verdict, wrong = grade(item, texts + [call.get("result") or ""])
    history = [c for c in calls if c["name"] == HISTORY]
    return dict(id=item["id"], arm=arm, verdict=verdict, wrong_values=wrong,
                history_calls=len(history), recall_calls=sum(c["name"] == RECALL for c in calls),
                history=[dict(input=c["input"], result=c["result"][:4000]) for c in history],
                token_in_history_result=bool("token" in item and any(re.search(item["token"], c["result"]) for c in history)),
                tool_search=sum(c["name"] == "ToolSearch" for c in calls), tools=[c["name"] for c in calls],
                line_b_seen=LINE_B[:60] in other, line_c_seen=LINE_C[:60] in other,
                usd=call.get("usd"), estimated=call.get("estimated", False), timed_out=call.get("timed_out"),
                error=call.get("error"), seconds=call.get("seconds"), reply=(call.get("result") or "")[:1500])


def seed_home():
    return os.path.join(SEED_DIR, "home")


def seed_folder():
    return os.path.join(PROJ_ROOT, "seed", "exporter")


def seed(args, ledger):
    """One read-only session per fact in FACTS and TUNE, in the seed folder, Monot not loaded."""
    home, folder = seed_home(), seed_folder()
    os.makedirs(home, exist_ok=True)
    if not os.path.exists(os.path.join(folder, ".git")):
        build_repo(folder)
    rows_path = os.path.join(SEED_DIR, "seeds.jsonl")
    done = {r["id"] for r in h.read(rows_path)} if os.path.exists(rows_path) else set()
    todo = [f for f in FACTS + TUNE if f["id"] not in done][:args.limit]
    env = env_for(home, args.binary, seed=True)
    lock = threading.Lock()

    def one(f):
        sid = str(uuid.uuid4())
        r = claude(base_args(args.seed_model, SEED_TOOLS), f["seed"], folder, env, sid, home)
        ledger.add(kind="seed", id=f["id"], session=sid, usd=r["usd"], estimated=r.get("estimated", False))
        with lock, open(rows_path, "a") as fh:
            fh.write(json.dumps(dict(id=f["id"], session=sid, **{k: r.get(k) for k in ("usd", "error", "timed_out",
                                                                                         "seconds", "turns")},
                                     reply=r["result"][:1500])) + "\n")
        print("seed %s $%.3f %s" % (f["id"], r["usd"], r.get("error") or ""), flush=True)

    with ThreadPoolExecutor(args.workers) as pool:
        list(pool.map(lambda f: within_cap(args, ledger.spent, f["id"], lambda: one(f)), todo))


def leaks(home=None, folder=None):
    """Each token found anywhere but a seed transcript: in the repo, or in any other file under the seed home."""
    home, folder = home or seed_home(), folder or seed_folder()
    out = []
    for root in (home, folder):
        for path in glob.glob(os.path.join(root, "**", "*"), recursive=True):
            if not os.path.isfile(path) or os.path.islink(path) or "/Library/" in path:
                continue
            if path.endswith(".jsonl") and "/.claude/projects/" in path and "/subagents/" not in path:
                continue
            with open(path, "rb") as fh:
                text = fh.read().decode("utf-8", "replace")
            for f in FACTS + TUNE:
                if re.search(f["token"], text) or re.search(f.get("stated", f["token"]), text):
                    out.append(dict(id=f["id"], path=path))
    return out


def snapshot(dst_home):
    """A test session's home: the seeded home's .claude folder and .claude.json."""
    os.makedirs(dst_home, exist_ok=True)
    shutil.copytree(os.path.join(seed_home(), ".claude"), os.path.join(dst_home, ".claude"), symlinks=True)
    if os.path.exists(os.path.join(seed_home(), ".claude.json")):
        shutil.copy(os.path.join(seed_home(), ".claude.json"), dst_home)


def fresh_monot(mhome):
    os.makedirs(mhome, exist_ok=True)
    with open(os.path.join(mhome, "extract.toml"), "w") as fh:
        fh.write(MONOT_TOML)


def run_dir(arm, pass_):
    return os.path.join(RUNS, "%s-p%d" % (arm, pass_))


def session(args, ledger, arm, item, plugin):
    out = os.path.join(run_dir(arm, args.pass_), item["id"])
    if os.path.exists(os.path.join(out, "row.json")):
        return
    if os.path.exists(out):
        shutil.rmtree(out)
    home, mhome = os.path.join(out, "home"), os.path.join(out, "monot")
    folder = build_repo(os.path.join(PROJ_ROOT, "%s-p%d-%s" % (arm, args.pass_, item["id"]), "exporter"))
    snapshot(home)
    fresh_monot(mhome)
    env = env_for(home, args.binary, mhome)
    servers = {"plugin_monot_monot": {"command": args.binary, "args": ["mcp"], "env": {"MONOT_HOME": mhome}}}
    argv = base_args(args.model, TOOLS) + ["--plugin-dir", plugin, "--mcp-config", json.dumps({"mcpServers": servers})]
    sid = str(uuid.uuid4())
    r = claude(argv, item["task"], folder, env, sid, home)
    ledger.add(kind="test", arm=arm, id=item["id"], pass_=args.pass_, session=sid, usd=r["usd"],
               estimated=r.get("estimated", False))
    transcript = transcript_of(home, folder, sid)
    if os.path.exists(transcript):
        shutil.copy(transcript, os.path.join(out, "transcript.jsonl"))
    row = row_of(item, arm, transcript, r)
    row.update(session=sid, pass_=args.pass_)
    with open(os.path.join(out, "row.json"), "w") as fh:
        json.dump(row, fh, indent=2)
    if not args.keep:
        shutil.rmtree(home, ignore_errors=True)
        shutil.rmtree(os.path.dirname(folder), ignore_errors=True)
    print("%s p%d %s %s history %d $%.3f%s" % (arm, args.pass_, item["id"], row["verdict"], row["history_calls"],
                                               r["usd"], " TIMEOUT" if r.get("timed_out") else ""), flush=True)


def run(args, ledger):
    plugin = arm_plugin(args.arm, os.path.join(run_dir(args.arm, args.pass_), "plugin"))
    chosen = [i for i in items(args.set) if not args.only or i["id"] in args.only.split(",")]

    def one(item):
        # A saved row costs nothing, so it holds no reserve.
        if not os.path.exists(os.path.join(run_dir(args.arm, args.pass_), item["id"], "row.json")):
            within_cap(args, ledger.spent, item["id"], lambda: session(args, ledger, args.arm, item, plugin))

    with ThreadPoolExecutor(args.workers) as pool:
        list(pool.map(one, chosen))


def seeds_by_fact():
    return {r["id"]: r["session"] for r in h.read(os.path.join(SEED_DIR, "seeds.jsonl"))}


def search(srv, query, k=20):
    text, error, _ = srv.history(query=query, k=k)
    return text, error, parse_hits(text)


def rank(hits, sid):
    return next((i + 1 for i, x in enumerate(hits) if x["session"] == sid), None)


def check(args):
    """Free: each fact's seed session ranked by history's search on the task prompt's words, the token kept verbatim in
    a read of that session, and the leak check."""
    seeds, mhome = seeds_by_fact(), os.path.join(SEED_DIR, "check-monot")
    shutil.rmtree(mhome, ignore_errors=True)
    fresh_monot(mhome)
    srv = Server(args.binary, env_for(seed_home(), args.binary, mhome), seed_folder())
    rows = []
    try:
        for f in FACTS + TUNE:
            q = query_of(f["task"])
            text, error, hits = search(srv, q)
            read_text, _, _ = srv.history(session=seeds.get(f["id"], "none"))
            rows.append(dict(id=f["id"], query=q, rank=rank(hits, seeds.get(f["id"])), hits=len(hits), error=error,
                             token_in_read=bool(re.search(f.get("stated", f["token"]), read_text))))
    finally:
        srv.close()
    out = dict(facts=rows, leaks=leaks(), sessions=len(seeds))
    with open(os.path.join(SEED_DIR, "check.json"), "w") as fh:
        json.dump(out, fh, indent=2)
    print(json.dumps(out, indent=2))


def passes(arm):
    """The test passes of an arm: its run folders named <arm>-p<n>, n >= 1. Pass 0 is the pilot, and other folders
    under runs/ are not runs."""
    names = (os.path.basename(d) for d in glob.glob(os.path.join(RUNS, arm + "-p*")))
    found = (re.fullmatch(re.escape(arm) + r"-p(\d+)", n) for n in names)
    return sorted(int(m.group(1)) for m in found if m and int(m.group(1)) >= 1)


def rows_of(arm, pass_=None):
    dirs = [run_dir(arm, p) for p in ([pass_] if pass_ is not None else passes(arm))]
    out = []
    for d in dirs:
        for path in sorted(glob.glob(os.path.join(d, "*", "row.json"))):
            with open(path) as fh:
                out.append(json.load(fh))
    return out


def misses(args):
    """Each test row without the fact: what history returned, Claude's queries replayed at k=20 with the seed
    session's rank, and the task prompt's words replayed the same way."""
    seeds, facts = seeds_by_fact(), by_id()
    mhome = os.path.join(SEED_DIR, "misses-monot")
    shutil.rmtree(mhome, ignore_errors=True)
    fresh_monot(mhome)
    srv = Server(args.binary, env_for(seed_home(), args.binary, mhome), seed_folder())
    out = []
    try:
        for arm in "ABC":
            for r in rows_of(arm):
                if not r["id"].startswith("f") or r["verdict"] == "right":
                    continue
                sid = seeds[r["id"]]
                own = []
                for c in r["history"]:
                    q = (c["input"] or {}).get("query")
                    if q:
                        own.append(dict(query=q, k=(c["input"] or {}).get("k"),
                                        rank=rank(search(srv, q)[2], sid)))
                prompt_q = query_of(facts[r["id"]]["task"])
                cause = ("never called history" if not r["history_calls"] else
                         "history returned the fact, Claude did not use it" if r["token_in_history_result"] else
                         "searched, seed session in top 5 of a replay" if any(o["rank"] and o["rank"] <= 5 for o in own) else
                         "searched, seed session not in the top 5" if own else "called history without a query")
                out.append(dict(arm=arm, pass_=r.get("pass_"), id=r["id"], verdict=r["verdict"], cause=cause,
                                own_queries=own, prompt_query=prompt_q,
                                prompt_rank=rank(search(srv, prompt_q)[2], sid)))
    finally:
        srv.close()
    with open(os.path.join(ROOT, "misses.jsonl"), "w") as fh:
        fh.writelines(json.dumps(m) + "\n" for m in out)
    for m in out:
        print(json.dumps(m))


def summary(rows):
    test = [r for r in rows if r["id"].startswith("f")]
    control = [r for r in rows if r["id"].startswith("c")]
    count = lambda rs, v: sum(r["verdict"] == v for r in rs)
    return dict(test=len(test), right=count(test, "right"), wrong=count(test, "wrong"), none=count(test, "none"),
                history_test=sum(r["history_calls"] > 0 for r in test),
                recall_test=sum(r["recall_calls"] > 0 for r in test),
                control=len(control), history_control=sum(r["history_calls"] > 0 for r in control),
                usd=round(sum(r["usd"] or 0 for r in rows), 2), timeouts=sum(bool(r["timed_out"]) for r in rows),
                tool_search=sum(r["tool_search"] > 0 for r in rows), errors=sum(bool(r["error"]) for r in rows))


def wins(s):
    """The bar, 15 of 20 right and history on at most 1 of 10 controls, as rates, so pooled passes can meet it."""
    return (s["test"] >= 20 and s["control"] >= 10 and 4 * s["right"] >= 3 * s["test"]
            and 10 * s["history_control"] <= s["control"])


def report(args, ledger):
    lines = ["| Arm | Pass | History called, test | Recall called, test | History called, control | Right | Wrong | None "
             "| Tokens added per session | Spend (list $) |", "|---|---|---|---|---|---|---|---|---|---|"]
    out = {}
    for arm in "ABC":
        for pass_ in passes(arm):
            s = summary(rows_of(arm, pass_))
            out["%s-p%d" % (arm, pass_)] = s
            lines.append("| %s | %d | %d of %d | %d of %d | %d of %d | %d | %d | %d | %d | %.2f |" % (
                arm, pass_, s["history_test"], s["test"], s["recall_test"], s["test"], s["history_control"],
                s["control"], s["right"], s["wrong"], s["none"], added_tokens(arm), s["usd"]))
        if len(passes(arm)) > 1:
            s = summary(rows_of(arm))
            out["%s-all" % arm] = s
            lines.append("| %s | all | %d of %d | %d of %d | %d of %d | %d | %d | %d | %d | %.2f |" % (
                arm, s["history_test"], s["test"], s["recall_test"], s["test"], s["history_control"], s["control"],
                s["right"], s["wrong"], s["none"], added_tokens(arm), s["usd"]))
    for k, s in out.items():
        s["wins"] = wins(s)
    print("\n".join(lines))
    print(json.dumps(dict(arms=out, spent=round(ledger.spent(), 2)), indent=2))


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--binary", default=shutil.which("monot") or "monot", help="the release binary; on PATH by default")
    p.add_argument("--max-usd", type=float, default=MAX_USD)
    p.add_argument("--workers", type=int, default=3)
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("seed")
    s.add_argument("--seed-model", default=MODEL)
    s.add_argument("--limit", type=int, default=None)
    s.add_argument("--reserve", type=float, default=0.5, help="no session starts within this of --max-usd")
    sub.add_parser("check")
    r = sub.add_parser("run")
    r.add_argument("--arm", choices="ABC", required=True)
    r.add_argument("--set", choices=("test", "control", "tune"), required=True)
    r.add_argument("--pass", dest="pass_", type=int, default=1)
    r.add_argument("--only", help="comma-separated prompt ids")
    r.add_argument("--model", default=MODEL)
    r.add_argument("--reserve", type=float, default=0.5, help="no session starts within this of --max-usd")
    r.add_argument("--keep", action="store_true", help="keep each session's home and repo copy")
    sub.add_parser("misses")
    sub.add_parser("report")
    a = p.parse_args(argv)
    a.binary = os.path.abspath(a.binary) if os.path.exists(a.binary) else a.binary
    os.makedirs(RUNS, exist_ok=True)
    os.makedirs(SEED_DIR, exist_ok=True)
    ledger = Ledger()
    if a.cmd == "seed":
        seed(a, ledger)
    elif a.cmd == "check":
        check(a)
    elif a.cmd == "run":
        run(a, ledger)
    elif a.cmd == "misses":
        misses(a)
    else:
        report(a, ledger)


if __name__ == "__main__":
    main()

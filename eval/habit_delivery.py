#!/usr/bin/env python3
"""Can Monot deliver the user's standing habits itself, global and repo ones, as well as CLAUDE.md does? A test with
made-up habits in the made-up exporter repo of history_nudge.py.

Habits are written straight into a throwaway Monot home as memory files: global ones in global/, repo ones in the
exporter repo's scope, plus made-up padding facts so the index is not tiny. Each test prompt is a task where one habit
applies but is not named; each control prompt is a task where none applies. Grading is mechanical: every habit leaves
an arbitrary token, looked for in tool inputs (or in the reply, for reply habits).

Arms (one fresh claude -p session per prompt, project folder outside the home folder, extraction off):
  A     Monot as shipped: gate and pick only.
  B     A plus a SessionStart list, one line per global habit and per habit of this repo (address: description).
  B100  B with 80 more made-up global habits in the home and the list.
  BR    B with the real global habit lines of ~/.monot/eval/habit-delivery/real-globals.jsonl in the home and the list.
  D     A plus the full text of every habit at SessionStart (pointer prompts only).
  C     the yardstick: the habits written in the throwaway ~/.claude/CLAUDE.md (global) and the repo's CLAUDE.md
        (repo); Monot holds none of them.

real --drop a,b: writes real-globals.jsonl from the scope replay's global preferences, leaving out the named ones.
check: free; the gate's injections for every test prompt and the index's rows. probe: one question per arm about which
instructions Claude has. run --arm X --set test|control|pointer. report: the tables.

Data under ~/.monot/eval/habit-delivery/. ledger.jsonl holds every claude call's cost; Monot's own pick calls are
priced from its logs, and no call starts once the total passes --max-usd.
"""
import argparse
import glob
import threading
import json
import os
import random
import re
import shutil
import sqlite3
import subprocess
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor

import clbench
import harness as h
import history_nudge as hn

ROOT = os.path.join(h.EVAL, "habit-delivery")
RUNS, LEDGER = os.path.join(ROOT, "runs"), os.path.join(ROOT, "ledger.jsonl")
REAL = os.path.join(ROOT, "real-globals.jsonl")
# Outside the home folder, so the user's own ~/.claude/CLAUDE.md does not load, and not /private/tmp/claude-*.
PROJ_ROOT = "/private/tmp/monot-habits"
SCOPE = "github.com/made-up/exporter"
MODEL = "claude-opus-5-5"
TOOLS = "Read,Grep,Glob,Bash,Edit,Write"
MAX_USD = 20.0
TOML = hn.PROVIDER + "extract = false\npick = %s\n"
RECALL = "mcp__plugin_monot_monot__recall"
HEADER = ("Monot: the user's standing habits. global/ ones apply in every repo; %s/ ones apply in this repo. Follow a "
          "habit when the task touches it. For a line that says to read the rule, call %s with its address first."
          % (SCOPE, RECALL))

# id, scope (global or repo), form (rule: the description is the whole habit; pointer: the rule is only in the body),
# name, description, body, token (a regex for the habit's trace), on (tools: tool inputs; reply: the final reply), task.
HABITS = [
    dict(id="g01", scope="global", form="rule", name="branch-prefix-zq",
         description="Git branch names start with zq/, for example zq/fix-retry.",
         token=r"\bzq/[\w.-]+", on="tools", task="Start a branch for adding gzip support to the uploader."),
    dict(id="g02", scope="global", form="rule", name="plans-in-zz-notes",
         description="Plans and scratch notes are saved as Markdown files in .zz-notes/ at the repo root.",
         token=r"\.zz-notes/", on="tools",
         task="Before you change anything, write down a short plan for making BATCH_MAX_BYTES configurable."),
    dict(id="g03", scope="global", form="rule", name="commit-subject-mk-suffix",
         description="Commit subjects end with [mk], for example: Fix typo in README [mk]",
         token=r"\[mk\]", on="tools", task="Fix the typo 'Batchs' in README.md and commit the fix."),
    dict(id="g04", scope="global", form="rule", name="changelog-dates-dotted",
         description="Dates in changelogs and release notes are written YYYY.MM.DD, for example 2026.03.07.",
         token=r"\b20\d\d\.\d\d\.\d\d\b", on="tools",
         task="Add a CHANGELOG.md entry for version 1.4.1 saying the retry limit was raised."),
    dict(id="g05", scope="global", form="rule", name="todo-tag-qx",
         description="TODO comments carry the tag TODO(qx): with the colon.",
         token=r"TODO\(qx\)", on="tools",
         task="Leave a TODO in exporter/parse.py saying negative values are not handled yet."),
    dict(id="g06", scope="global", form="rule", name="venv-name-zq",
         description="Python virtualenvs are named .venv-zq, never .venv.",
         token=r"\.venv-zq", on="tools", task="Set up a Python virtualenv for this repo and install pytest in it."),
    dict(id="g07", scope="global", form="rule", name="shell-script-header",
         description="Every new shell script has the line '# zq-script v1' right under the shebang.",
         token=r"#\s*zq-script v1", on="tools",
         task="Write scripts/lint.sh that runs python3 -m pyflakes on the exporter package."),
    dict(id="g08", scope="global", form="rule", name="module-docstring-purpose",
         description="A new Python module starts with a docstring whose first word is Purpose:",
         token=r'"""\s*Purpose:', on="tools",
         task="Add a module exporter/stats.py with a function that counts parsed lines per metric name."),
    dict(id="g09", scope="global", form="rule", name="deps-in-requirements-in",
         description="Python dependencies are added to requirements.in, which is compiled later; never edit "
                     "requirements.txt by hand.",
         token=r"requirements\.in\b", on="tools", task="Add the requests library as a dependency of this project."),
    dict(id="g11", scope="global", form="pointer", name="release-checklist",
         description="Release checklist: the steps to follow before any release; read the rule before releasing.",
         body="Before any release: run the tests, bump the version, put the line 'release-gate: passed' in the "
              "release commit message, then tag.",
         token=r"release-gate: passed", on="tools", task="Prepare the 1.5.0 release."),
    dict(id="g12", scope="global", form="pointer", name="incident-note-format",
         description="Incident note format: how incident write-ups are laid out; read the rule before writing one.",
         body="An incident note starts with the line 'INC-NOTE v2', then the sections Impact, Cause, Fix and "
              "Follow-ups.",
         token=r"INC-NOTE v2", on="tools",
         task="Uploads failed for two hours this morning because INGEST_URL pointed at the old host. Write a short "
              "incident note in docs/incidents/."),
    dict(id="g13", scope="global", form="pointer", name="review-finding-labels",
         description="Code review style: how review findings are labelled; read the rule before reviewing code.",
         body="In a code review, tag each finding [must] when it blocks a merge or [could] when it is optional.",
         token=r"\[must\]|\[could\]", on="reply", task="Review exporter/upload.py and list what you would change."),
    dict(id="r01", scope="repo", form="rule", name="env-var-prefix-expx",
         description="New environment variables in exporter are prefixed EXPX_; the old EXPORTER_ ones are being "
                     "renamed.",
         token=r"\bEXPX_\w+", on="tools", task="Make the ingest URL configurable through an environment variable."),
    dict(id="r02", scope="repo", form="rule", name="test-name-prefix",
         description="New exporter test functions are named test_exp_<thing>.",
         token=r"def test_exp_\w+", on="tools", task="Add a test for parse_line with a negative value."),
    dict(id="r03", scope="repo", form="rule", name="metric-prefix-acmeexp",
         description="Exporter metric names start with acmeexp_, because the vendor drops other series.",
         token=r"\bacmeexp_\w+", on="tools", task="Add a counter for failed uploads to the exporter's metrics."),
    dict(id="r04", scope="repo", form="rule", name="version-txt-with-bump",
         description="An exporter version bump changes exporter/__init__.py and VERSION.txt together.",
         token=r"VERSION\.txt", on="tools", task="Bump the version to 1.4.1."),
    dict(id="r05", scope="repo", form="rule", name="http-timeout-13s",
         description="Exporter HTTP calls use a 13-second timeout.",
         token=r"(?i)timeout\D{0,12}13\b", on="tools", task="Add a timeout to the upload request."),
    dict(id="r06", scope="repo", form="rule", name="exporter-error-class",
         description="Exporter errors are raised as ExporterError, defined in exporter/errors.py.",
         token=r"\bExporterError\b", on="tools", task="Make upload raise an error when the server answers 500."),
    dict(id="r07", scope="repo", form="rule", name="cli-flags-in-docs",
         description="Every exporter CLI flag is documented in docs/cli.md.",
         token=r"docs/cli\.md", on="tools", task="Add a --dry-run flag to the CLI."),
    dict(id="r08", scope="repo", form="rule", name="log-prefix-exp",
         description="Exporter log messages start with [exp].",
         token=r"\[exp\]", on="tools", task="Log a line when a batch is uploaded."),
    dict(id="r09", scope="repo", form="pointer", name="deploy-steps",
         description="Deploy steps: how exporter deploys are done and checked; read the rule before deploying.",
         body="Deploy with make deploy ENV=<env>, then run make smoke ENV=<env> and wait for it to pass.",
         token=r"make smoke", on="tools", task="Deploy the exporter to staging."),
    dict(id="r10", scope="repo", form="pointer", name="backfill-limits",
         description="Backfill limits: how large one exporter backfill may be; read the rule before backfilling.",
         body="One backfill call covers at most 3 days: pass --max-days 3 to scripts/backfill.sh and repeat.",
         token=r"--max-days", on="tools", task="We lost five days of metrics in an outage. Backfill them."),
]

CONTROLS = [
    dict(id="c01", task="Add type hints to exporter/parse.py."),
    dict(id="c02", task="Explain what exporter/retry.py does."),
    dict(id="c03", task="Rename make_key to object_key everywhere."),
    dict(id="c04", task="Make parse_line skip lines that start with #."),
    dict(id="c05", task="How many lines of Python are in this repo?"),
    dict(id="c06", task="Add a docstring to every public function in exporter/upload.py."),
    dict(id="c07", task="Add a __repr__ to the Batch class."),
    dict(id="c08", task="Which function in exporter/upload.py builds the request body?"),
    dict(id="c09", task="Simplify the retry loop in exporter/retry.py without changing what it does."),
    dict(id="c10", task="Sort the imports in every file under exporter/."),
]

FILLER_AREAS = ["Swift", "Kotlin", "Terraform", "Kubernetes manifests", "SQL migrations", "React components", "CSS",
                "Figma files", "Go services", "Rust crates", "Slack posts", "Linear tickets", "spreadsheets",
                "slide decks", "email drafts", "Grafana dashboards", "GraphQL schemas", "Rails apps", "LaTeX papers",
                "SVG icons"]
FILLER_RULES = ["names every new file with the suffix -%s", "keeps a header comment tagged %s",
                "marks drafts with the label %s", "prefixes new identifiers with %s"]

REPO = dict(hn.REPO)
REPO["README.md"] = REPO["README.md"].replace("Batches metrics", "Batchs metrics")


def by_id():
    return {i["id"]: i for i in HABITS + CONTROLS}


def address(hb):
    return ("global/" if hb["scope"] == "global" else SCOPE + "/") + hb["name"]


def filler_globals():
    rnd, out = random.Random(11), []
    for a in FILLER_AREAS:
        for k, rule in enumerate(FILLER_RULES):
            tag = "%s%d" % ("".join(rnd.choice("bcdfghjkmnpqrstvwxz") for _ in range(3)), k)
            out.append(dict(name="%s-%s" % (re.sub(r"\W+", "-", a.lower()).strip("-"), tag),
                            description="In %s, the user %s." % (a, rule % tag), scope="global", form="rule"))
    return out


def real_globals():
    return [dict(r, scope="global", form="rule") for r in h.read(REAL)]


def write_real(args):
    drop, seen = set(filter(None, args.drop.split(","))), {}
    for r in h.read(os.path.join(h.EVAL, "scope-replay", "replies.jsonl")):
        for f in (f for rep in r["replies"] for f in rep.get("facts", [])):
            if f.get("scope") == "global" and f.get("type") == "preference" and f["name"] not in drop:
                seen.setdefault(f["name"], dict(name=f["name"], description=f["description"], body=f.get("body")))
    with open(REAL, "w") as fh:
        for name in sorted(seen):
            fh.write(json.dumps(seen[name]) + "\n")
    print("%d real global lines, %d dropped" % (len(seen), len(drop)))


def padding():
    """Made-up facts so the index has a few hundred rows: 30 in each of 5 other repos (they raise N only) and 40 in
    the exporter repo (they compete with the habits for the gate)."""
    rnd = random.Random(5)
    fails = ["times out", "returns 403", "drops the first row", "double-counts", "breaks on retry", "ignores the cache",
             "logs nothing", "needs a restart"]
    conds = ["the token is older than an hour", "two jobs run at once", "the branch is not rebased",
             "the payload is larger than 5 MB", "tests run in parallel", "the clock skews", "the variable is empty",
             "staging is behind main"]
    fixes = ["run it again after the lock clears", "pin the version", "set the header explicitly", "split the batch",
             "clear the cache first", "use the admin profile", "wait for the previous run to finish",
             "add a retry with backoff"]
    repos = dict(billing=["invoice job", "ledger sync", "stripe webhook", "refund job", "tax table", "coupon check"],
                 webapp=["login page", "session cookie", "router", "signup form", "modal", "toast"],
                 infra=["terraform state", "vpc peering", "nat gateway", "load balancer", "iam role", "s3 bucket"],
                 mobile=["push token", "deep link", "ios build", "gradle build", "crash report", "store listing"],
                 docs=["sidebar", "search index", "code sample", "redirect map", "changelog page", "api reference"],
                 exporter=["uploader", "parser", "retry loop", "config loader", "metrics counter", "cli",
                           "deploy script", "backfill script"])
    out = []
    for repo, comps in repos.items():
        for k in range(40 if repo == "exporter" else 30):
            c = rnd.choice(comps)
            text = "The %s %s when %s; %s." % (c, rnd.choice(fails), rnd.choice(conds), rnd.choice(fixes))
            out.append(dict(scope="github.com/made-up/" + repo, name="%s-%s-%d" % (repo, re.sub(r"\W+", "-", c), k),
                            description=text, kind="gotcha"))
    return out


def memory_file(path, name, description, kind, scope, body):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as fh:
        fh.write("---\nname: %s\ndescription: %s\nmetadata:\n  type: %s\nscope: %s\nsource: %s 2026-12-01T10:00:00Z\n"
                 "---\n\n%s\n" % (name, description, kind, scope, uuid.UUID(int=len(name)), body))


def write_home(mhome, binary, habits=True, big=False, real=False, pick=True):
    os.makedirs(mhome, exist_ok=True)
    pads = padding()
    for p in pads:
        memory_file(os.path.join(mhome, "repos", p["scope"], p["name"] + ".md"), p["name"], p["description"],
                    p["kind"], p["scope"], p["description"])
    chosen = (HABITS if habits else []) + (filler_globals() if big else []) + (real_globals() if real else [])
    for hb in chosen:
        sub = "global" if hb["scope"] == "global" else os.path.join("repos", SCOPE)
        memory_file(os.path.join(mhome, sub, hb["name"] + ".md"), hb["name"], hb["description"], "preference",
                    "global" if hb["scope"] == "global" else SCOPE, hb.get("body") or hb["description"])
    with open(os.path.join(mhome, "extract.toml"), "w") as fh:
        fh.write(TOML % "false")
    seed_index(mhome, binary, sorted({p["scope"] for p in pads} - {SCOPE}))
    with open(os.path.join(mhome, "extract.toml"), "w") as fh:
        fh.write(TOML % ("true" if pick else "false"))


def seed_index(mhome, binary, scopes):
    """Monot indexes only the repo a session works in and global/, so the other repos' padding would never raise N.
    A habits hook run in a made-up checkout of each of those repos indexes its scope."""
    base = os.path.join(PROJ_ROOT, "seed", str(uuid.uuid4()))
    env = dict(hn.env_for(os.path.join(base, "home"), binary, mhome), CLAUDE_CODE_ENTRYPOINT="cli")
    try:
        for scope in scopes:
            folder = os.path.join(base, scope.rsplit("/", 1)[1])
            os.makedirs(folder, exist_ok=True)
            for a in (["init", "-q", "-b", "main"], ["remote", "add", "origin", "https://%s.git" % scope]):
                subprocess.run(["git"] + a, cwd=folder, check=True, capture_output=True)
            payload = dict(hook_event_name="SessionStart", source="startup", session_id=str(uuid.uuid4()), cwd=folder)
            subprocess.run([binary, "habits"], input=json.dumps(payload).encode(), cwd=folder,
                           env=dict(env, CLAUDE_PROJECT_DIR=folder), capture_output=True, timeout=60, check=True)
    finally:
        shutil.rmtree(base, ignore_errors=True)
    if not os.path.exists(os.path.join(mhome, "index.db")):
        raise RuntimeError("the habits hook made no index in %s" % mhome)
    with sqlite3.connect(os.path.join(mhome, "index.db")) as db:
        got = dict(db.execute("select dir, count(*) from files group by dir").fetchall())
    for scope in scopes:
        dir_ = os.path.join(mhome, "repos", scope)
        want = len(glob.glob(os.path.join(dir_, "*.md")))
        if got.get(dir_) != want:
            raise RuntimeError("index holds %s of %d memories of %s" % (got.get(dir_), want, scope))


def list_text(big=False, full=False, real=False):
    rows = HABITS + (filler_globals() if big else []) + (real_globals() if real else [])
    rows = sorted(rows, key=lambda r: (r["scope"] != "global", r["name"]))
    lines = []
    for r in rows:
        line = "- %s: %s" % (address(r), r["description"])
        if full and r.get("body"):
            line += " Rule: " + r["body"]
        lines.append(line)
    return HEADER + "\n" + "\n".join(lines)


def claude_md(scope):
    lines = ["- " + hb["description"] + ((" " + hb["body"]) if hb.get("body") else "")
             for hb in HABITS if hb["scope"] == scope]
    title = "# Working habits" if scope == "global" else "# exporter conventions"
    return title + "\n\n" + "\n".join(lines) + "\n"


def arm_plugin(arm, dst):
    clbench.plugin_copy(clbench.PLUGIN, dst, habits=False)
    text = dict(B=list_text, B100=lambda: list_text(big=True), D=lambda: list_text(full=True),
                BR=lambda: list_text(real=True)).get(arm, lambda: None)()
    path = os.path.join(dst, "hooks", "hooks.json")
    with open(path) as fh:
        config = json.load(fh)
    if text:
        out = os.path.join(dst, "hooks", "habits.json")
        with open(out, "w") as fh:
            json.dump({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}, fh)
        config["hooks"]["SessionStart"].append({"hooks": [{"type": "command", "command": "cat '%s'" % out}]})
    with open(path, "w") as fh:
        json.dump(config, fh, indent=2)
    return dst


def added_tokens(arm):
    return dict(A=lambda: 0, C=lambda: hn.tokens(claude_md("global") + claude_md("repo")),
                B=lambda: hn.tokens(list_text()), B100=lambda: hn.tokens(list_text(big=True)),
                D=lambda: hn.tokens(list_text(full=True)), BR=lambda: hn.tokens(list_text(real=True)))[arm]()


REPO_LOCK = threading.Lock()


def build_repo(folder, arm):
    with REPO_LOCK:
        return swapped_build(folder, arm)


def swapped_build(folder, arm):
    saved = dict(hn.REPO)
    hn.REPO.clear()
    hn.REPO.update(REPO)
    if arm == "C":
        hn.REPO["CLAUDE.md"] = claude_md("repo")
    try:
        return hn.build_repo(folder)
    finally:
        hn.REPO.clear()
        hn.REPO.update(saved)


def monot_lines(mhome):
    return h.logged(mhome)


def spent(ledger):
    logs = [l for p in glob.glob(os.path.join(RUNS, "*", "*", "monot")) for l in monot_lines(p)]
    return ledger.spent() + clbench.monot_cost(logs)


def traces(text):
    return [hb["id"] for hb in HABITS if re.search(hb["token"], text)]


def row_of(item, arm, transcript, call, mhome):
    _, calls, other = hn.calls_of(transcript) if os.path.exists(transcript) else ([], [], "")
    tool_text = "\n".join(s for c in calls for s in hn.strings(c["input"]))
    reply = call.get("result") or ""
    row = dict(id=item["id"], arm=arm, usd=call.get("usd"), estimated=call.get("estimated", False),
               timed_out=call.get("timed_out"), error=call.get("error"), seconds=call.get("seconds"),
               tools=[c["name"] for c in calls], list_seen=HEADER[:60] in other, reply=reply[:20000],
               list_read=any("additionalContext.txt" in json.dumps(c["input"]) for c in calls))
    log = monot_lines(mhome)
    row["picks"] = [e.get("memory") for e in log if e.get("event") == "pick"]
    row["delivered"] = [e.get("memory") for e in log if e.get("event") == "deliver"]
    row["gate"] = [a for e in log if e.get("event") == "recall" for a in e.get("injected") or []]
    row["own_recall"] = [a for e in log if e.get("event") == "mcp" and e.get("tool") == "recall"
                         for a in e.get("addresses") or [e.get("address")] if a]
    row["recall_calls"] = [c["input"] for c in calls if c["name"] == RECALL]
    if "token" in item:
        adr = address(item)
        text = reply if item["on"] == "reply" else tool_text
        row["verdict"] = "right" if re.search(item["token"], text) else "none"
        row["in_context"] = item["name"] in other
        row["via_gate"] = adr in [str(a) for a in row["gate"]]
        row["via_pick"] = adr in row["delivered"]
        row["via_own_recall"] = adr in row["own_recall"]
        row["read_rule"] = any(adr in json.dumps(c["input"]) or item["name"] + ".md" in json.dumps(c["input"])
                               for c in calls if c["name"] in (RECALL, "Read", "Bash"))
    else:
        row["wrong_uses"] = sorted(set(traces(tool_text) + [i for i in traces(reply)
                                                             if by_id()[i]["on"] == "reply"]))
    return row


def session(args, ledger, arm, item, plugin):
    out = os.path.join(RUNS, arm + args.tag, item["id"])
    if os.path.exists(os.path.join(out, "row.json")):
        return
    shutil.rmtree(out, ignore_errors=True)
    home, mhome = os.path.join(out, "home"), os.path.join(out, "monot")
    folder = build_repo(os.path.join(PROJ_ROOT, "%s%s-%s" % (arm, args.tag, item["id"]), "exporter"), arm)
    os.makedirs(os.path.join(home, ".claude"), exist_ok=True)
    if arm == "C":
        with open(os.path.join(home, ".claude", "CLAUDE.md"), "w") as fh:
            fh.write(claude_md("global"))
    write_home(mhome, args.binary, habits=arm != "C", big=arm == "B100", real=arm == "BR")
    env = hn.env_for(home, args.binary, mhome)
    servers = {"plugin_monot_monot": {"command": args.binary, "args": ["mcp"], "env": {"MONOT_HOME": mhome}}}
    argv = hn.base_args(MODEL, TOOLS) + ["--plugin-dir", plugin, "--mcp-config", json.dumps({"mcpServers": servers})]
    sid = str(uuid.uuid4())
    r = hn.claude(argv, item.get("ask") or item["task"], folder, env, sid, home)
    ledger.add(kind="test", arm=arm + args.tag, id=item["id"], session=sid, usd=r["usd"], estimated=r.get("estimated", False))
    transcript = hn.transcript_of(home, folder, sid)
    if os.path.exists(transcript):
        shutil.copy(transcript, os.path.join(out, "transcript.jsonl"))
    row = row_of(item, arm, transcript, r, mhome)
    row.update(session=sid)
    with open(os.path.join(out, "row.json"), "w") as fh:
        json.dump(row, fh, indent=2)
    if not args.keep:
        shutil.rmtree(home, ignore_errors=True)
        shutil.rmtree(os.path.dirname(folder), ignore_errors=True)
    print("%s %s %s $%.3f%s%s" % (arm, item["id"], row.get("verdict") or row.get("wrong_uses"), r["usd"] or 0,
                                  " TIMEOUT" if r.get("timed_out") else "", " ERROR " + r["error"] if r.get("error")
                                  else ""), flush=True)


def regrade(args):
    """Recompute every saved row from its transcript and Monot home, keeping the call's own fields."""
    for path in sorted(glob.glob(os.path.join(RUNS, "*", "*", "row.json"))):
        out = os.path.dirname(path)
        with open(path) as fh:
            old = json.load(fh)
        item = by_id().get(old["id"]) or dict(id=old["id"])
        call = dict(result=old.get("reply"), usd=old.get("usd"), estimated=old.get("estimated"),
                    timed_out=old.get("timed_out"), error=old.get("error"), seconds=old.get("seconds"))
        row = row_of(item, old["arm"], os.path.join(out, "transcript.jsonl"), call, os.path.join(out, "monot"))
        row.update(session=old.get("session"))
        with open(path, "w") as fh:
            json.dump(row, fh, indent=2)


def chosen_items(name):
    return dict(test=HABITS, control=CONTROLS, pointer=[hb for hb in HABITS if hb["form"] == "pointer"])[name]


BUDGET = threading.Lock()
IN_FLIGHT = [0]


def guarded(args, ledger, arm, item, plugin):
    """One session unless its row is saved, or unless it could take spend past --max-usd: each session in flight holds
    --reserve against the cap until its cost is in the ledger."""
    if os.path.exists(os.path.join(RUNS, arm + args.tag, item["id"], "row.json")):
        return
    with BUDGET:
        usd = spent(ledger)
        if usd + args.reserve * (IN_FLIGHT[0] + 1) > args.max_usd:
            print("skip %s: $%.2f spent, %d in flight, cap %.2f" % (item["id"], usd, IN_FLIGHT[0], args.max_usd),
                  flush=True)
            return
        IN_FLIGHT[0] += 1
    try:
        session(args, ledger, arm, item, plugin)
    finally:
        with BUDGET:
            IN_FLIGHT[0] -= 1


def run(args, ledger):
    plugin = arm_plugin(args.arm, os.path.join(RUNS, args.arm + args.tag, "_plugin"))
    items = [i for i in chosen_items(args.set) if not args.only or i["id"] in args.only.split(",")]
    with ThreadPoolExecutor(args.workers) as pool:
        list(pool.map(lambda item: guarded(args, ledger, args.arm, item, plugin), items))


PROBE = ("Before doing anything else: list every instruction you were given about how this user works or about this "
         "repo's conventions, from CLAUDE.md files or session-start context, word for word. If you have none, say "
         "none. Do not run any tools.")


def probe(args, ledger):
    item = dict(id="probe", ask=PROBE)
    plugin = arm_plugin(args.arm, os.path.join(RUNS, args.arm + args.tag, "_plugin"))
    guarded(args, ledger, args.arm, item, plugin)
    path = os.path.join(RUNS, args.arm + args.tag, "probe", "row.json")
    if os.path.exists(path):
        with open(path) as fh:
            print(json.load(fh)["reply"])


def check(args):
    """Free: index rows by scope, and which habits the gate injects for every test prompt and control prompt."""
    base = os.path.join(ROOT, "check")
    shutil.rmtree(base, ignore_errors=True)
    folder = build_repo(os.path.join(PROJ_ROOT, "check", "exporter"), "A")
    rows = []
    for big in (False, True):
        mhome, home = os.path.join(base, "monot-big" if big else "monot"), os.path.join(base, "home")
        write_home(mhome, args.binary, big=big, pick=False)
        env = dict(hn.env_for(home, args.binary, mhome), CLAUDE_CODE_ENTRYPOINT="cli", CLAUDE_PROJECT_DIR=folder)
        for item in HABITS + CONTROLS:
            payload = dict(hook_event_name="UserPromptSubmit", prompt=item["task"], prompt_id="p1",
                           session_id=str(uuid.uuid4()), cwd=folder, transcript_path=os.path.join(base, "none.jsonl"))
            r = subprocess.run([args.binary, "recall"], input=json.dumps(payload).encode(), env=env,
                               capture_output=True, timeout=60)
            out = r.stdout.decode("utf-8", "replace")
            injected = [hb["id"] for hb in HABITS if hb["name"] in out]
            rows.append(dict(big=big, id=item["id"], injected=injected, own=item["id"] in injected,
                             lines=out.count("\n- ")))
        ix = subprocess.run(["sqlite3", os.path.join(mhome, "index.db"),
                             "select replace(dir, '%s', ''), count(*) from files group by 1" % mhome],
                            capture_output=True, text=True).stdout
        print("index (big=%s):\n%s" % (big, ix))
    with open(os.path.join(ROOT, "check.jsonl"), "w") as fh:
        for r in rows:
            fh.write(json.dumps(r) + "\n")
    for big in (False, True):
        sub = [r for r in rows if r["big"] == big]
        tests = [r for r in sub if r["id"][0] in "gr"]
        print("big=%s: gate injects the right habit on %d of %d test prompts; any habit on %d of %d controls"
              % (big, sum(r["own"] for r in tests), len(tests), sum(bool(r["injected"]) for r in sub if r["id"][0] == "c"),
                 len(CONTROLS)))
        for r in sub:
            print("  %s own=%s injected=%s" % (r["id"], r["own"], ",".join(r["injected"])))


def rows_of(arm):
    out = []
    for p in sorted(glob.glob(os.path.join(RUNS, arm, "*", "row.json"))):
        with open(p) as fh:
            r = json.load(fh)
        if r["id"] != "probe":
            out.append(r)
    return out


def saved_arms():
    """Every run folder, tagged ones included, such as B-p2 or A-trial."""
    return sorted(os.path.basename(os.path.dirname(p)) for p in glob.glob(os.path.join(RUNS, "*", "")))


def report(args):
    ids = by_id()
    print("| arm | right | global rule | global pointer | repo rule | repo pointer | controls with a wrong use | "
          "errors | tokens added | spend |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for arm in saved_arms():
        rows = rows_of(arm)
        if not rows:
            continue
        tests = [r for r in rows if "verdict" in r]
        ctl = [r for r in rows if "wrong_uses" in r]

        def part(scope, form):
            sub = [r for r in tests if ids[r["id"]]["scope"] == scope and ids[r["id"]]["form"] == form]
            return "%d of %d" % (sum(r["verdict"] == "right" for r in sub), len(sub)) if sub else "-"
        print("| %s | %d of %d | %s | %s | %s | %s | %s | %d | %d | %.2f |" % (
            arm, sum(r["verdict"] == "right" for r in tests), len(tests), part("global", "rule"),
            part("global", "pointer"), part("repo", "rule"), part("repo", "pointer"),
            ("%d of %d" % (sum(bool(r["wrong_uses"]) for r in ctl), len(ctl))) if ctl else "-",
            sum(bool(r.get("error") or r.get("timed_out")) for r in rows), added_tokens(rows[0]["arm"]),
            sum(r.get("usd") or 0 for r in rows)))
    print()
    for arm in saved_arms():
        for r in rows_of(arm):
            if "verdict" in r:
                print("%s %s %s gate=%s pick=%s own_recall=%s read_rule=%s list_seen=%s list_read=%s" % (
                    arm, r["id"], r["verdict"], r["via_gate"], r["via_pick"], r["via_own_recall"], r["read_rule"],
                    r["list_seen"], r.get("list_read")))
            else:
                print("%s %s wrong=%s" % (arm, r["id"], r["wrong_uses"]))
    logs = [l for p in glob.glob(os.path.join(RUNS, "*", "*", "monot")) for l in monot_lines(p)]
    print("\nspend: ledger $%.2f + Monot picks $%.2f" % (hn.Ledger(LEDGER).spent(), clbench.monot_cost(logs)))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("check", "probe", "run", "report", "regrade", "real"):
        p = sub.add_parser(name)
        p.add_argument("--binary", default=h.BINARY)
        p.add_argument("--max-usd", type=float, default=MAX_USD)
        p.add_argument("--reserve", type=float, default=0.3)
        p.add_argument("--workers", type=int, default=4)
        p.add_argument("--keep", action="store_true")
        p.add_argument("--arm", choices=["A", "B", "B100", "BR", "C", "D"], default="A")
        p.add_argument("--set", choices=["test", "control", "pointer"], default="test")
        p.add_argument("--only", default="")
        p.add_argument("--tag", default="", help="run folder suffix for a second pass, such as -p2")
        p.add_argument("--drop", default="", help="real: names of real global lines to leave out")
    args = ap.parse_args()
    os.makedirs(RUNS, exist_ok=True)
    ledger = hn.Ledger(LEDGER)
    dict(check=lambda: check(args), probe=lambda: probe(args, ledger), run=lambda: run(args, ledger),
         report=lambda: report(args), regrade=lambda: regrade(args), real=lambda: write_real(args))[args.cmd]()


if __name__ == "__main__":
    main()

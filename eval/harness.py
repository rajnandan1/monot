#!/usr/bin/env python3
"""Monot eval harness: the eval set, the baseline (built-in memory alone), and Monot replayed beside it.

    python3 eval/harness.py freeze                   # draw cases.jsonl once, append new handoff pairs to pairs.jsonl
    python3 eval/harness.py report [--binary PATH] [--picks]   # write runs/<UTC time>/report.md
    python3 eval/harness.py freeze-set FOLDER SINCE UNTIL     # a case set of the live prompts in a window
    python3 eval/harness.py report-set FOLDER [--binary PATH] [--picks]   # FOLDER/runs/<UTC time>/report.md
    python3 eval/harness.py daily [--home PATH]      # Daily stats: one row per local day of the home's log
    python3 eval/harness.py replay-case CASE [--runs N] [--binary PATH]   # a frozen case of eval/replay/CASE
    python3 eval/harness.py extract-replay NAME SET REF_BINARY CHANGED_BINARY   # Extraction replay of case set SET

Reads Claude Code transcripts under ~/.claude/projects and writes only under ~/.monot/eval/
(MONOT_HOME replaces ~/.monot). The first freeze needs appendix-a.jsonl there: one
{"id", "session", "at"} line per spec Appendix A prompt, `at` being the prompt line's timestamp.
The report replays every session through the monot binary (default: target/release/monot) in a
scratch world, then every frozen case for level 2, labeled by Jev through judge.py; without a binary it prints the
baseline alone. `--picks` also runs the pick job with the extract.toml settings, through the Plan provider.
A case set (ticket 06) is every searched real prompt of the live recall log in a window, each with frozen copies of
what its replay reads; FOLDER is under ~/.monot/eval/ and SINCE and UNTIL are ISO times.
A replay case (spec 3.12) runs N times, each on a fresh scratch home, and prints each pass question's share of runs;
its layout is in ~/.monot/eval/replay/README.md.
"""
import contextlib
import glob
import json
import math
import os
import random
import re
import select
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from collections import Counter, defaultdict
from datetime import datetime, timedelta, timezone
from functools import reduce
from operator import add

PROJECTS = os.path.expanduser("~/.claude/projects")
EVAL = os.path.join(os.environ.get("MONOT_HOME") or os.path.expanduser("~/.monot"), "eval")
HOME = os.path.expanduser("~")
CASES = 100
WINDOW = timedelta(days=7)
QUIET = timedelta(minutes=30)
# Measured 2026-11-20: a prompt's transcript line starts within 657 ms before its hook (p99 778 ms after), and a
# queued prompt's queue line lands 2,039 ms before to 2,683 ms after its hook.
OWN_TURN_MS = 1000
QUEUED_MS = (2500, 3000)
CLASSES = ("tickets", "prs", "commits", "paths")
TRUNK = {"", "main", "master", "HEAD"}
TICKET = re.compile(r"\b[A-Z]{2,5}-\d{2,5}\b")
LOWER = re.compile(r"\b[a-z]{2,5}-\d{2,5}\b")
PR = re.compile(r"(?:\bPR\s*#?|pull/|(?<![\w/])#)(\d{2,6})\b")
GH_PR = re.compile(r"\bgh pr \w+ (\d{2,6})\b")
PR_URL = re.compile(r"https?://\S*?pull/\d{3,6}\b")
COMMIT = re.compile(r"(?<![\w-])(?=[0-9a-f]*[a-f])(?=[0-9a-f]*\d)[0-9a-f]{7,40}(?![\w-])")
PATH = re.compile(r"(?<![\w/:@$.})\]-])(?<![\w})][\"'])(?!(?<=\*)/)(?:~/|/)?(?:[\w.@-]+/)+[\w.@-]*[A-Za-z][\w.@-]*\.[A-Za-z]\w{0,7}(?::\d+(?:-\d+)?)?(?![\w/])")
FRAME = re.compile(r"^Handoff record for branch (.*), last written .* on this task \((.*)\)\. It reflects")
EDITS = {"Edit", "Write", "NotebookEdit", "MultiEdit"}
GIT_COMMIT = re.compile(r"\bgit(?:\s+-C\s+\S+)?\s+commit\b")
IDENT = re.compile(r"\b[A-Z]{2,5}-\d{2,5}\b|#\d{2,6}\b|/pull/\d+|\b[\w.-]+/[\w./-]+|`[^`\s]{3,}`|\b[0-9a-f]{7,40}\b|https?://\S+")
GOAL = 0.67
PICK_WAIT = 310  # the binary gives one pick call up to 300 s, through the Plan provider
PICK_CAP = 50  # src/extract.rs PICK_CAP: the pick cap of an extract.toml with no pick_cap line
# Spec Appendix A, rows 0 to 13, in the order of appendix-a.jsonl (A00 to A13).
HAND = ["useful", "useful", "useful", "partly", "partly", "useful", "noise", "noise", "useful", "partly", "noise",
        "noise", "noise", "noise"]
BINARY = os.path.abspath(os.environ.get("MONOT_BINARY") or os.path.join(os.path.dirname(os.path.abspath(__file__)), "..",
                                                                        "target", "release", "monot"))
MCP_RECALL = "mcp__plugin_monot_monot__recall"
STAMP = re.compile(r"\d{4}-\d{2}-\d{2}T\d{6}Z")
DOC = re.compile(r"\.(?:md|txt|rst|org|adoc)$", re.I)
MAX_DOC_BYTES = 262144
NOT_A_PROMPT = ("<local-command-stdout>", "<local-command-caveat>", "<system-reminder>", "<bash-input>",
                "This session is being continued from a previous conversation",
                "<artifact-content-authored-by-others", "<bash-stdout>", "[Request interrupted")


def ts_of(s):
    return datetime.fromisoformat(s.replace("Z", "+00:00")).astimezone(timezone.utc)


def prompt_of(o):
    """The prompt a user line carries, as the UserPromptSubmit hook sees it, or None."""
    if o.get("isMeta") and o.get("turnOrigin") != "scheduled":
        return None
    c = o.get("message", {}).get("content")
    if isinstance(c, list):
        if any(isinstance(b, dict) and b.get("type") == "tool_result" for b in c):
            return None
        c = "\n".join(b.get("text", "") for b in c if isinstance(b, dict) and b.get("type") == "text")
    if not isinstance(c, str) or not c.strip():
        return None
    if "<command-name>" in c:
        name = re.search(r"<command-name>(.*?)</command-name>", c, re.S)
        args = re.search(r"<command-args>(.*?)</command-args>", c, re.S)
        return ("%s %s" % (name.group(1).strip() if name else "/?", args.group(1).strip() if args else "")).strip()
    if not is_notification(c) and c.lstrip().startswith(NOT_A_PROMPT):
        return None
    return c


# The first words of the prompts that Orca types into a session: a coordinator's brief and a hand-over.
RELAYED = ("Please carry out this task from my Orca coordinator", "Continue work from the prior Orca session")


def relayed(o, ask):
    """True when the prompt of user line `o` is not the person's: its `origin` is not the person, or Orca typed it."""
    first = ask.lstrip().split("\n", 1)[0]
    return ((o.get("origin") or {}).get("kind") not in (None, "human") or first.startswith(RELAYED)
            or first.startswith("You have ") and " orchestration message" in first)


NOTICE = re.compile(r"You have \d+ orchestration messages?\. Run `orca orchestration check[^`\n]*`\.")


def is_notification(prompt):
    """True for a task notification: Claude Code writes it, so it starts with a tag, and it is no paste."""
    start = prompt.lstrip()
    return start.startswith("<") and not start.startswith("<pasted_content") and "<task-notification>" in prompt


def wake_up(o, ask):
    """True for a prompt that no person typed and that carries no task: a task notification, a scheduled fire or
    Orca's one-line message notice."""
    return (is_notification(ask) or o.get("turnOrigin") == "scheduled"
            or bool(NOTICE.fullmatch(ask.strip())))


def typed_by_person(t):
    """A real prompt (`real` leaves out wake-up prompts and built-in commands) that no program typed."""
    return t["real"] and not t["relayed"]


def scan(path, until=None):
    """One transcript: its turns (a prompt, then the assistant messages, tool calls and branch after it)."""
    s = dict(sid=os.path.basename(path)[:-6], path=path, entrypoint=None, first=None, last=None, cwd=None, turns=[],
             instructions=None, recalled=0, end_line=0, compacts=[], queued=[])
    tools, groups, cur = {}, {}, None
    with open(path, encoding="utf-8", errors="replace") as fh:
        for n, line in enumerate(fh):
            try:
                o = json.loads(line)
            except ValueError:
                continue
            if not o.get("timestamp"):
                continue
            t = ts_of(o["timestamp"])
            if until and t > until:
                continue
            s["end_line"] = n + 1
            s["first"] = min(s["first"] or t, t)
            s["last"] = max(s["last"] or t, t)
            s["entrypoint"] = s["entrypoint"] or o.get("entrypoint")
            s["cwd"] = s["cwd"] or o.get("cwd")
            typ, branch = o.get("type"), o.get("gitBranch")
            if typ == "queue-operation":
                if o.get("operation") == "enqueue":
                    s["queued"].append((t.timestamp() * 1000, fnv(o.get("content") or "")))
                continue
            if typ == "attachment":
                a = o.get("attachment") or {}
                s["recalled"] += str(a.get("type")).startswith("relevant_memor")
                if a.get("type") == "instructions" and s["instructions"] is None:
                    s["instructions"] = "\n".join(f.get("content", "") for f in a.get("files") or [])
                continue
            if typ == "system" and o.get("subtype") == "compact_boundary":
                s["compacts"].append(t)
                continue
            if o.get("isSidechain"):
                continue
            if typ == "user":
                text = prompt_of(o)
                if text is not None:
                    cur = dict(line=n, at=o["timestamp"], start=t, end=t, ask=text, real=not wake_up(o, text),
                               branch_start=branch, branch_end=branch, tools=[], groups=[], results=[],
                               prompt_id=o.get("promptId"), relayed=relayed(o, text))
                    s["turns"].append(cur)
                    groups = {}
                    continue
            if cur is None or typ not in ("user", "assistant") or o.get("isApiErrorMessage"):
                continue
            cur["end"] = max(cur["end"], t)
            cur["branch_end"] = branch or cur["branch_end"]
            content = o.get("message", {}).get("content")
            blocks = [b for b in content if isinstance(b, dict)] if isinstance(content, list) else []
            if typ == "user":
                for b in blocks:
                    if b.get("type") == "tool_result" and b.get("tool_use_id") in tools:
                        name, inp = tools[b["tool_use_id"]]
                        r = o.get("toolUseResult")
                        out = r.get("stdout", "") if isinstance(r, dict) else r if isinstance(r, str) else ""
                        if name == "Bash" and out:
                            cur["results"].append((inp.get("command", ""), out[:4000]))
                continue
            mid = o.get("message", {}).get("id") or o.get("requestId") or o.get("uuid")
            if mid not in groups:
                msg = o.get("message") or {}
                groups[mid] = dict(ts=t, text=[], model=msg.get("model"), usage=msg.get("usage") or {})
                cur["groups"].append(groups[mid])
            for b in blocks:
                if b.get("type") == "text" and b.get("text"):
                    groups[mid]["text"].append(b["text"])
                elif b.get("type") == "tool_use":
                    tools[b.get("id")] = (b.get("name"), b.get("input") or {})
                    cur["tools"].append(tools[b.get("id")])
                    cur.setdefault("tool_at", t)
    for t in s["turns"]:
        # Ticket 15: a built-in command (/model, /effort, ...) never reaches the hook or the model, so it is no prompt.
        t["builtin"] = t["ask"].startswith("/") and not t["groups"]
        t["real"] = t["real"] and not t["builtin"]
    return s


def is_scratch(cwd):
    return not cwd or "scratchpad" in cwd or "/tmp/" in cwd


def repo_of(folder):
    m = re.match(r"^(.*/orca/workspaces/[^/]+)/", folder + "/")
    return os.path.basename(m.group(1)) if m else os.path.basename(folder)


def tickets_in(ask):
    """The tickets a prompt names, each lower-case form such as `abc-12` in `handoff-abc-12.md` in upper case (issue 14).
    task_key() and push_is_right() meet them with an alias set, and that meeting is the guard."""
    return set(TICKET.findall(ask)) | {t.upper() for t in LOWER.findall(ask)}


def load(until=None):
    """Interactive, non-scratch sessions with a real prompt, oldest first, plus every session that has a
    relevant_memories attachment. `until` cuts each transcript at that time."""
    sessions, recalled = [], []
    for path in sorted(glob.glob(os.path.join(PROJECTS, "*", "*.jsonl"))):
        s = scan(path, until)
        if s["recalled"]:
            recalled.append(s["sid"])
        s["real"] = [t for t in s["turns"] if t["real"]]
        if not s["real"] or is_scratch(s["cwd"]) or (s["entrypoint"] or "").startswith("sdk-"):
            continue
        s["repo"] = repo_of(s["cwd"])
        s["tickets"] = {tk for t in s["real"] for tk in tickets_in(t["ask"])}
        s["first3"] = {tk for t in s["real"][:3] for tk in tickets_in(t["ask"])}
        b = (s["real"][1]["branch_start"] if len(s["real"]) > 1 else s["real"][0]["branch_end"]) or ""
        s["settled"] = "" if b in TRUNK else b
        sessions.append(s)
    return sorted(sessions, key=lambda s: s["first"]), recalled


def norm_path(p, folder):
    p = re.sub(r":\d+(?:-\d+)?$", "", p.strip().strip("`'\"(),;:"))
    if any(x in p for x in ("://", "node_modules", "/tmp/", "/.claude/", "scratchpad", "..")) or p.startswith("origin/"):
        return None
    if p.startswith("~/"):
        p = HOME + p[1:]
    if folder and p.startswith(folder + "/"):
        p = p[len(folder) + 1:]
    elif p.startswith(HOME + "/"):
        p = "~" + p[len(HOME):]
    return (p[2:] if p.startswith("./") else p) or None


def mine(text, *folders):
    """Identifiers by class. Paths are made relative to whichever folder they sit under."""
    ids = {c: set() for c in CLASSES}
    ids["tickets"].update(TICKET.findall(text))
    ids["prs"].update(PR.findall(text) + GH_PR.findall(text))
    ids["commits"].update(COMMIT.findall(text))
    for m in PATH.findall(text):
        ids["paths"].update(p for p in (norm_path(m, f) for f in folders) if p)
    return ids


def present(cls, ident, found):
    """Ticket 16's presence test against what mine() found in a text: whole tokens, a commit on its first 7 characters."""
    if cls == "commits":
        return ident[:7] in {c[:7] for c in found["commits"]}
    return ident in found[cls]


def final_state(E, before):
    groups = sorted((g for t in E["turns"] for g in t["groups"] if g["text"] and g["ts"] < before), key=lambda g: g["ts"])
    ids = {c: set() for c in CLASSES}
    for g in groups[-5:]:
        for c, found in mine("\n".join(g["text"]), E["cwd"]).items():
            ids[c] |= found
    return ids


def before(E, S):
    """E's branches and prompt tickets from the turns it finished before S started: a session running beside S
    shares its worktree's HEAD, so its later turns can land on the branch S switched to."""
    turns = [t for t in E["turns"] if t["end"] < S["first"]]
    return ({t["branch_end"] for t in turns} - TRUNK - {None},
            {tk for t in turns if t["real"] for tk in TICKET.findall(t["ask"])})


def task_key(S, E):
    """Ticket 12: S settled on a branch E worked on in the same repo, or S's first 3 prompts name one of E's aliases."""
    branches, tickets = before(E, S)
    alias = bool(S["first3"] & tickets)
    branch = bool(S["settled"]) and S["repo"] == E["repo"] and S["settled"] in branches
    return "both" if alias and branch else "alias" if alias else "branch" if branch else None


def pairs(sessions, match=task_key, window=WINDOW):
    """Each session with the most recent earlier session that matches and was active within the window before it."""
    out = []
    for S in sessions:
        best = None
        for E in sessions:
            acts = [t["end"] for t in E["turns"] if t["end"] < S["first"]]
            if E["first"] >= S["first"] or not acts or S["first"] - max(acts) > window:
                continue
            rule = match(S, E)
            if rule and (best is None or max(acts) > best[1]):
                best = (E, max(acts), rule)
        if best:
            out.append((S, best[0], best[2]))
    return out


def right_push(S, E, rule):
    """Ticket 13: the new session shares an alias with the record, or does 2 or more real turns on its branch."""
    return rule != "branch" or bool(S["tickets"] & before(E, S)[1]) or sum(t["branch_end"] == S["settled"] for t in S["real"]) >= 2


def still_a_pair(p, by_sid):
    """A frozen pair passes the pair rule as corrected in build step 2, or its transcripts are gone and cannot tell."""
    S, E = by_sid.get(p["new"]), by_sid.get(p["earlier"])
    rule = S and E and task_key(S, E)
    return not (S and E) or bool(rule and right_push(S, E, rule))


def searchable(ask):
    """Ticket 15: a real prompt gets the level-2 search unless its query (slash arguments, else the text) is empty,
    or under 4 words with no identifier."""
    query = ask.partition(" ")[2] if ask.startswith("/") else ask
    return len(query.split()) >= 4 or bool(IDENT.search(query))


def draw(pool, k, rng):
    """k items of (repo, ...) at random, proportional by repo, largest remainder first."""
    by = defaultdict(list)
    for item in pool:
        by[item[0]].append(item)
    k = min(k, len(pool))
    quota = {r: k * len(v) / len(pool) for r, v in by.items()}
    n = {r: int(q) for r, q in quota.items()}
    for r in sorted(quota, key=lambda r: n[r] - quota[r])[:k - sum(n.values())]:
        n[r] += 1
    return [x for r in by for x in rng.sample(by[r], n[r])]


def git_dirs(folder):
    d = folder
    while d and d != os.path.dirname(d):
        g = os.path.join(d, ".git")
        if os.path.isdir(g):
            return d, g
        if os.path.isfile(g):
            with open(g) as fh:
                gd = os.path.normpath(os.path.join(d, fh.read().split("gitdir:", 1)[-1].strip()))
            if os.path.isfile(os.path.join(gd, "commondir")):
                with open(os.path.join(gd, "commondir")) as fh:
                    gd = os.path.normpath(os.path.join(gd, fh.read().strip()))
            return d, gd
        d = os.path.dirname(d)
    return None, None


def normalize(url):
    u = re.sub(r"^[\w+.-]+://", "", url)
    u = re.sub(r"^[^@/]+@", "", u)
    u = re.sub(r"^([^/:]+):(\d+/)?", r"\1/", u)
    return re.sub(r"(\.git)?/*$", "", u).lower()


def identity(folder):
    """Ticket 10: the folder holding .git, and the repo identity (None outside a repo). A removed Orca worktree
    `orca/workspaces/<repo>/<name>` takes the identity of `~/Code/<repo>` (issue 14), so the replay gives it no
    made-up repo owner."""
    root, gd = git_dirs(folder)
    gone = re.search(r"/orca/workspaces/([^/]+)/", folder + "/")
    if not gd and gone and not os.path.exists(folder):
        return root, identity(os.path.join(HOME, "Code", gone.group(1)))[1]
    if not gd:
        return root, None
    try:
        with open(os.path.join(gd, "config")) as fh:
            m = re.search(r'\[remote "origin"\]([^\[]*)', fh.read())
    except OSError:
        return root, None
    url = m and re.search(r"^\s*url\s*=\s*(\S+)", m.group(1), re.M)
    return root, normalize(url.group(1)) if url else "local" + os.path.dirname(gd)


def checkout(folder, branch, rename=False):
    """Replay branch changes in a scratch worktree. All branches share one real empty commit."""
    def git(*args):
        return subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", *args],
                              cwd=folder, env=dict(PATH="/usr/bin:/bin", GIT_CONFIG_NOSYSTEM="1",
                                                   GIT_CONFIG_GLOBAL=os.devnull),
                              check=True, capture_output=True, text=True).stdout

    if not os.path.isdir(os.path.join(folder, ".git", "objects")):
        git("init", "-q", "-b", "replay-base")
        git("commit", "-q", "--allow-empty", "-m", "base")
    if not branch or branch == "HEAD":
        git("switch", "-q", "--detach")
        return
    # Transcripts record checkouts but not deletions. Drop only scratch names
    # that cannot coexist with this branch, such as feat/a and feat/a/topic.
    refs = git("for-each-ref", "--format=%(refname:strip=2)", "refs/heads").splitlines()
    conflicts = [r for r in refs if branch.startswith(r + "/") or r.startswith(branch + "/")]
    if conflicts:
        if rename:
            current = git("symbolic-ref", "HEAD").strip()
            conflicts = [r for r in conflicts if "refs/heads/" + r != current]
        else:
            git("switch", "-q", "--detach")
        if conflicts:
            git("branch", "-D", "--", *conflicts)
    if rename:
        git("branch", "-M", "--", branch)
    else:
        git("switch", "-q", "-C", branch)


def moved(text, subs):
    for real, stand_in in subs:
        text = text.replace(real, stand_in)
    return text


def next_lines(s, st, upto, subs):
    """The transcript's lines from the last call up to line `upto`, with real paths moved into the world."""
    with open(s["path"], "rb") as src:
        src.seek(st["pos"])
        while st["done"] < upto:
            line = src.readline()
            if not line:
                break
            yield moved(line.decode("utf-8", "replace"), subs)
            st["done"] += 1
        st["pos"] = src.tell()


def copy_turns(s, st, upto, subs):
    """Appends the transcript's lines up to line `upto` to the session's copy, with real paths moved into the world."""
    with open(st["copy"], "ab") as dst:
        for line in next_lines(s, st, upto, subs):
            dst.write(line.encode("utf-8"))


@contextlib.contextmanager
def opencode_database(env):
    """The scratch OpenCode database of `env`, with the tables of the recorded version."""
    path = env["OPENCODE_DB"]
    new = not os.path.exists(path)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    db = sqlite3.connect(path)
    try:
        if new:
            with open(os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "tests", "opencode", "schema.sql")) as fh:
                db.executescript(fh.read())
        yield db
        db.commit()
    finally:
        db.close()


def copy_rows(env, s, st, upto, subs):
    """`copy_turns` for an OpenCode session: each line is a row of the database, with the parts of an assistant's step."""
    with opencode_database(env) as db:
        for line in next_lines(s, st, upto, subs):
            row = json.loads(line)
            db.execute("INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
                       (row["id"], "ses_" + s["sid"], row["type"], st["done"] + 1, row["at"], row["at"], json.dumps(row["data"])))
            db.executemany("INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
                           [(row["id"], "ses_" + s["sid"], n, part["type"], row["at"], row["at"], json.dumps(part)) for n, part in enumerate(row.get("parts", []))])


def scratch():
    """A scratch directory that is never under /private/tmp/claude-, which the binary treats as a session skip."""
    tmp = tempfile.mkdtemp(prefix="monot-replay-")
    if tmp.startswith(("/private/tmp/claude-", "/tmp/claude-")):
        shutil.rmtree(tmp)
        tmp = tempfile.mkdtemp(prefix="monot-replay-", dir="/var/tmp")
    return tmp


# The oldest OpenCode that Monot runs in, whose tables tests/opencode/ holds.
OPENCODE_VERSION = "2.7.0"


def rollout(env, s):
    """Where the transcript of the replayed Codex session `s` is in the scratch CODEX_HOME of `env`."""
    return os.path.join(env["CODEX_HOME"], "sessions", s["first"].strftime("%Y/%m/%d"),
                        "rollout-%s-%s.jsonl" % (s["first"].strftime("%Y-%m-%dT%H-%M-%S"), s["sid"]))


def run_hook(binary, env, folder, args, payload, check=False):
    """What one hook prints when its coding agent runs it in `folder`. An `env` with a CODEX_HOME is Codex's: `--codex`,
    or `coding_agent` in a capture job's input, and `turn_id` in place of `prompt_id`. One with an OPENCODE_DB is
    OpenCode's: the line that opencode-plugin/ sends, and the last text of the answer, which is the one of the recall.
    Else it is Claude Code's."""
    alive = (int(env["REPLAY_ALIVE"]),) if "REPLAY_ALIVE" in env else ()  # `replay`'s pipe, for the detached jobs
    if "OPENCODE_DB" in env:
        line = dict({k: v for k, v in payload.items() if k in ("prompt", "prompt_id")}, version=OPENCODE_VERSION,
                    session_id="ses_" + payload["session_id"])
        if args[0] == "capture":
            line["ended"] = "idle"
        out = subprocess.run((binary, args[0], "--opencode"), input=json.dumps(line).encode() + b"\n", env=env,
                             capture_output=True, check=check, pass_fds=alive).stdout
        texts = [x["text"] for x in map(json.loads, out.splitlines()) if "text" in x]
        return json.dumps(dict(hookSpecificOutput=dict(additionalContext=texts[-1]))).encode() if texts else b""
    if "CODEX_HOME" not in env:
        env = dict(env, CLAUDE_PROJECT_DIR=folder)
    else:
        payload = {"turn_id" if k == "prompt_id" else k: v for k, v in payload.items()}
        if args[-1] == "--job" and args != ("extract", "--job"):
            payload["coding_agent"] = "codex"
        else:
            args += ("--codex",)
    return subprocess.run((binary,) + args, input=json.dumps(dict(payload, cwd=folder)).encode(), env=env,
                          capture_output=True, check=check, pass_fds=alive).stdout


def replay(binary, sessions, snapshot=(), picks=False, before=None, codex=False, contexts=None, opencode=False):
    """Every session's hooks through the binary in time order, in a stand-in world (ticket 16): a scratch home, one
    stand-in folder per worktree whose `.git` holds the origin URL, HEAD and refs, and each transcript copied turn by
    turn with its folder and home moved into the world. Returns what each session was pushed (real prompt number, text,
    the record's branch and aliases), recall timings in ms, the binary's log events, and for each (earlier, new) pair
    in `snapshot` the earlier session's record as it stood when the new session started. `picks` starts the pick job
    on each prompt, against a provider that cannot answer (spec 5.4). `before(env, folder, at, kind, s, i)` runs ahead
    of each hook, so a caller can change the world as its time passes: `env` is what the binary runs in, `folder` the
    session's stand-in folder, `at` the hook's time, and `kind` 0 for the start of session `s`, 1 for the prompt of
    its turn `i`, 2 for that turn's end. With `codex` the sessions are Codex transcripts and the hooks are Codex's.
    With `opencode` they are rows of an OpenCode database, and the first prompt does the work of a session start."""
    tmp = scratch()
    home = os.path.join(tmp, "home")
    # MONOT_UPDATE=0: the handoff hook of a release build would otherwise start the update job, which can replace `binary`.
    env = dict(HOME=home, MONOT_HOME=os.path.join(home, ".monot"), PATH="/usr/bin:/bin", MONOT_UPDATE="0",
               **(dict(CODEX_HOME=os.path.join(home, ".codex")) if codex
                  else dict(OPENCODE_DB=os.path.join(home, ".local", "share", "opencode", "opencode.db")) if opencode
                  else dict(CLAUDE_CODE_ENTRYPOINT="cli")))
    if picks:
        pick_home(env["MONOT_HOME"], 'provider = "claude-code"\nmodel = "made-up"\n')

    env["MONOT_REPLAY_TRANSCRIPT"] = "1"
    known, worlds, state = {}, {}, {}
    for s in sessions:
        known[s["repo"]] = known.get(s["repo"]) or identity(s["cwd"])[1]
    for s in sessions:
        real_root = git_dirs(s["cwd"])[0]
        root = real_root or s["cwd"]
        if root not in worlds:
            ident = identity(root)[1] or known[s["repo"]] or "github.com/replay/" + s["repo"]
            url = "https://" + re.sub(r"^local/", "local.invalid/", ident)
            folder = os.path.join(tmp, "w%d" % len(worlds))
            os.makedirs(folder)
            if real_root or not os.path.exists(s["cwd"]):
                os.makedirs(os.path.join(folder, ".git"))
                with open(os.path.join(folder, ".git", "config"), "w") as fh:
                    fh.write('[remote "origin"]\n\turl = %s\n' % url)
            # Orca names the initial branch after the worktree. A transcript
            # alone gives no evidence that other branch changes are renames.
            workspace = re.search(r"/orca/workspaces/[^/]+/([^/]+)", root)
            initial = s["turns"][0]["branch_start"] if s["turns"] else None
            placeholder = initial if workspace and initial and initial.split("/")[-1] == workspace[1] else None
            worlds[root] = dict(folder=folder, first=s["sid"], placeholder=placeholder,
                                subs=[(root + "/", folder + "/"), ('"%s"' % root, '"%s"' % folder),
                                      (HOME + "/", home + "/")],
                                records=os.path.join(env["MONOT_HOME"], "repos", normalize(url), "handoffs"))
        copy = rollout(env, s) if codex else os.path.join(tmp, s["sid"] + ".jsonl")
        os.makedirs(os.path.dirname(copy), exist_ok=True)
        state[s["sid"]] = dict(w=worlds[root], pos=0, done=0, branch=None, prompts=0, copy=copy)
    events = []
    for s in sessions:
        events.append((s["first"], 0, len(events), s, None))
        done = s["first"]
        for i, t in enumerate(s["turns"]):
            # A queued prompt can be stamped before the turn ahead of it ends; its hook fires after that end.
            start = max(t["start"], done)
            done = max(t["end"], start)
            events += [(start, 1, len(events), s, i), (done, 2, len(events) + 1, s, i)]
    events.sort(key=lambda e: e[:3])
    after = {new: old for old, new in snapshot}
    pushes, timings, snaps = defaultdict(list), [], {}
    # Every job that a hook detaches inherits `alive`, so `ended` reads its end when the last one exits.
    ended, alive = os.pipe()
    env["REPLAY_ALIVE"] = str(alive)
    try:
        for at, kind, _, s, i in events:
            sid, st = s["sid"], state[s["sid"]]
            w = st["w"]
            if codex and kind == 0:
                copy_turns(s, st, 1, w["subs"])  # every Codex hook reads the transcript's first line
            if before:
                before(env, w["folder"], at, kind, s, i)
            if os.path.isdir(os.path.join(w["folder"], ".git")):
                branch = (s["turns"][i]["branch_start" if kind == 1 else "branch_end"] if i is not None
                          else s["turns"][0]["branch_start"] if s["turns"] else None)
                if "current" not in w or branch != w["current"]:
                    # Orca's first rename can appear at the next prompt or at Stop.
                    rename = (kind != 0 and sid == w["first"] and st["branch"] not in (None, "", "HEAD")
                              and st["branch"] == w.get("current") == w["placeholder"]
                              and branch not in (None, "", "HEAD"))
                    checkout(w["folder"], branch, rename)
                    if "current" in w:
                        w["placeholder"] = None
                    w["current"] = branch

            def call(*args, **payload):
                began = time.perf_counter()
                if codex:
                    payload.setdefault("transcript_path", st["copy"])
                out = run_hook(binary, env, w["folder"], args, dict(payload, session_id=sid))
                return out.decode("utf-8", "replace"), (time.perf_counter() - began) * 1000

            if opencode and kind == 0:
                with opencode_database(env) as db:
                    at_ms = int(at.timestamp() * 1000)
                    db.execute("INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES (?, 'p', 's', ?, ?, ?, ?)",
                               ("ses_" + sid, w["folder"], OPENCODE_VERSION, at_ms, at_ms))
            if kind == 0:
                earlier = state.get(after.get(sid))
                if earlier and earlier["branch"]:
                    record = os.path.join(earlier["w"]["records"], earlier["branch"].replace("/", "--") + ".md")
                    if os.path.exists(record):
                        with open(record) as fh:
                            snaps[sid] = fh.read()
                st["branch"] = s["turns"][0]["branch_start"] if s["turns"] else None
                if not opencode:
                    call("handoff", hook_event_name="SessionStart", source="startup")
                continue
            t = s["turns"][i]
            if kind == 1:
                st["prompts"] += t["real"]
                # Work that ends in the background wakes an OpenCode session without a prompt.
                if t["builtin"] or opencode and not t["real"]:
                    continue
                out, ms = call("recall", hook_event_name="UserPromptSubmit", prompt=moved(t["ask"], w["subs"]),
                               **(dict(prompt_id="t%d" % i, transcript_path=st["copy"]) if picks or codex else
                                  dict(prompt_id="%s-t%d" % (sid, i)) if opencode else {}))
                timings += [ms] if t["real"] else []
                text = json.loads(out)["hookSpecificOutput"]["additionalContext"] if out.strip() else ""
                if contexts is not None:
                    contexts[sid, i] = text
                text = text.split("\n\nRecalled memories from earlier sessions (Monot).")[0]
                m = FRAME.match(text)
                if m:
                    with open(os.path.join(env["MONOT_HOME"], "repos", m.group(2) + ".md")) as fh:
                        front = dict(l.split(": ", 1) for l in fh.read().split("\n---\n")[0].splitlines() if ": " in l)
                    pushes[sid].append(dict(prompt=st["prompts"], turn=i, text=text, branch=m.group(1),
                                            aliases=set(front.get("aliases", "").split(", ")) - {""}))
                continue
            if not t["groups"]:
                continue
            upto = s["turns"][i + 1]["line"] if i + 1 < len(s["turns"]) else s["end_line"]
            if opencode:
                copy_rows(env, s, st, upto, w["subs"])
                call("capture")
                st["branch"] = t["branch_end"] or st["branch"]
                continue
            copy_turns(s, st, upto, w["subs"])
            texts = [x for g in t["groups"] for x in g["text"]]
            call("capture", "--job", hook_event_name="Stop", stop_hook_active=False, transcript_path=st["copy"],
                 transcript_len=os.path.getsize(st["copy"]), last_assistant_message=texts[-1] if texts else "")
            st["branch"] = t["branch_end"] or st["branch"]
        log = os.path.join(env["MONOT_HOME"], "log", "monot.jsonl")
        events = read(log) if os.path.exists(log) else []
        for e in events if opencode else []:
            e["session"] = e.get("session", "").removeprefix("ses_")  # every id of OpenCode starts so, and none of the set
        routes = defaultdict(list)
        for e in events:
            if e.get("event") == "pushed":
                routes[e.get("session")].append(e.get("how"))
        for sid, xs in pushes.items():
            for x, how in zip(xs, routes[sid]):
                x["how"] = how
    finally:
        # A job that still runs would write the scratch home again after it is removed.
        os.close(alive)
        select.select([ended], [], [], 5)
        os.close(ended)
        shutil.rmtree(tmp, ignore_errors=True)
    return pushes, timings, events, snaps


def slug(path):
    """Claude Code's project slug: every character that is not ASCII alphanumeric becomes `-` (ticket 11)."""
    return re.sub(r"[^A-Za-z0-9]", "-", path)


def born(path):
    st = os.stat(path)
    return datetime.fromtimestamp(getattr(st, "st_birthtime", st.st_mtime), timezone.utc)


def front(path, key):
    """One flat frontmatter value, `type` also from under `metadata:`."""
    with open(path, encoding="utf-8", errors="replace") as fh:
        m = re.search(r"^\s*%s:\s*(.*)$" % key, fh.read(4000), re.M)
    return m.group(1).strip().strip("\"'") if m else ""


def fact_date(path):
    """A fact's `source` date (ticket 21): the time cut for Monot's own facts."""
    parts = front(path, "source").split()
    try:
        return ts_of(parts[1]) if len(parts) > 1 else None
    except ValueError:
        return None


def fact_at(path, at):
    """Ticket 06: a Monot fact as it stood at `at`. A replace keeps the old text as `replaced/<stem>.<UTC
    second>.md`, so the first copy stamped after `at` is that version; without one it is the file."""
    stem, cut = os.path.basename(path)[:-3], at.strftime("%Y-%m-%dT%H%M%SZ")
    copies = {os.path.basename(f)[len(stem) + 1:-3]: f
              for f in glob.glob(os.path.join(os.path.dirname(path), "replaced", glob.escape(stem) + ".*.md"))}
    later = sorted(s for s in copies if STAMP.fullmatch(s) and s > cut)
    return copies[later[0]] if later else path


def memories_at(c, main, at, orhome):
    """A case's memories by address: the built-in files of its main checkout born before the prompt, with today's
    text, and Monot's facts and globals as they stood then (fact_at), with a `source` date before the prompt."""
    out = {}
    if main and os.path.isdir(main):
        for f in glob.glob(os.path.join(PROJECTS, slug(main), "memory", "*.md")):
            if os.path.basename(f) != "MEMORY.md" and born(f) < at:
                out["builtin/%s/%s" % (slug(main), os.path.basename(f)[:-3])] = f
    for rel, prefix in ((os.path.join("repos", c["repo"] or ""), (c["repo"] or "") + "/"), ("global", "global/")):
        for f in glob.glob(os.path.join(orhome, rel, "*.md")) if c["repo"] or rel == "global" else []:
            version = fact_at(f, at)
            d = fact_date(version)
            if d and d < at:
                out[prefix + os.path.basename(f)[:-3]] = version
    return out


def home_path(address, folder):
    """Where a memory's file sits in a stand-in home whose project folder is `folder`."""
    parts = address.split("/")
    if parts[0] == "builtin":
        return os.path.join(".claude", "projects", slug(folder), "memory", parts[-1] + ".md")
    if parts[0] == "global":
        return os.path.join(".monot", "global", parts[-1] + ".md")
    return os.path.join(".monot", "repos", address + ".md")


def named_docs(prompt, folder):
    """The documents a prompt may name, a superset of what the binary's `turn::named_docs` reads: each word that ends
    in a document extension, without its `@` and line number, as (typed, kind, path); kind is abs, home or rel."""
    out = []
    for word in prompt.split():
        typed = re.sub(r":\d+(?:-\d+)?$", "", word.strip("`'\"()[]<>,;:!?*").rstrip(".").lstrip("@"))
        if not DOC.search(typed) or ".." in typed.split("/"):
            continue
        kind = "abs" if typed.startswith("/") else "home" if typed.startswith("~/") else "rel"
        path = typed if kind == "abs" else os.path.join(HOME, typed[2:]) if kind == "home" else os.path.join(folder, typed)
        out.append((typed, kind, os.path.normpath(path)))
    return out


def place(root, rel, src):
    """Copies `src` to `root/rel`. A folder on the way that is a link into a real checkout becomes a real folder of
    links first, so the copy never writes into the checkout."""
    d = root
    for part in os.path.normpath(rel).split(os.sep)[:-1]:
        d = os.path.join(d, part)
        if os.path.islink(d):
            target = os.path.realpath(d)
            os.remove(d)
            os.makedirs(d)
            for entry in os.listdir(target) if os.path.isdir(target) else []:
                os.symlink(os.path.join(target, entry), os.path.join(d, entry))
        os.makedirs(d, exist_ok=True)
    dst = os.path.join(d, os.path.basename(rel))
    if os.path.lexists(dst):
        os.remove(dst)
    shutil.copyfile(src, dst)


def memory_text(path):
    """The memory as the judge and the used signal read it: description and body, frontmatter stripped."""
    with open(path, encoding="utf-8", errors="replace") as fh:
        text = fh.read()
    body = text[4:].partition("\n---")[2] if text.startswith("---\n") and "\n---" in text[4:] else text
    return ("%s\n\n%s" % (front(path, "description"), body.strip())).strip()


def rot_of(path, main):
    """How a memory's cited paths stand under the main checkout: None when every cited path exists (or none is
    cited), "any" when at least one is missing, "all" when every one is. The binary drops only pointer facts
    (ticket 09); the report simulates the two stricter rules."""
    text = re.sub(r"https?://\S+", " ", memory_text(path))
    cited = [p for p in (norm_path(raw, main) for raw in PATH.findall(text)) if p]
    missing = [p for p in cited if not os.path.exists(
        os.path.join(HOME, p[2:]) if p.startswith("~/") else p if p.startswith("/") else os.path.join(main, p))]
    return None if not missing else "all" if len(missing) == len(cited) else "any"


def unexpired(path, at):
    """The binary drops a state fact whose `expires` is today or earlier; a replayed prompt judges it at its own time,
    so a fact still live then loses the field in the stand-in world."""
    with open(path) as fh:
        text = fh.read()
    m = re.search(r"^expires: (\d{4}-\d{2}-\d{2})\n", text, re.M)
    if m and m.group(1) > at.date().isoformat():
        with open(path, "w") as fh:
            fh.write(text.replace(m.group(0), "", 1))


def address_path(address, orhome):
    """Ticket 19: the file behind an address."""
    parts = address.split("/")
    if parts[0] == "builtin" and len(parts) == 3:
        return os.path.join(PROJECTS, parts[1], "memory", parts[2] + ".md")
    if parts[0] == "global":
        return os.path.join(orhome, "global", parts[1] + ".md")
    return os.path.join(orhome, "repos", address + ".md")


def when(ms):
    return datetime.fromtimestamp(ms / 1000, timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def unranked(e, orhome, n=10):
    """Build step 7: the `n` memories that share the most words with a written fact and were not among its logged
    candidates, from its repo's facts and the built-in files of its session's main checkout (the extraction queue
    entry names it). The check then also sees a repeat the binary's own search ranked too low."""
    path = address_path(e["address"], orhome)
    identity = e["address"].rsplit("/", 1)[0]
    pool = {"%s/%s" % (identity, os.path.basename(f)[:-3]): f for f in glob.glob(os.path.join(os.path.dirname(path), "*.md"))
            if os.path.basename(f) != "claude-md-suggestions.md"}
    try:
        with open(os.path.join(orhome, "extract", e["session"] + ".json")) as fh:
            main = json.load(fh).get("main")
    except (OSError, ValueError):
        main = None
    if main:
        pool.update(("builtin/%s/%s" % (slug(main), os.path.basename(f)[:-3]), f)
                    for f in glob.glob(os.path.join(PROJECTS, slug(main), "memory", "*.md")) if os.path.basename(f) != "MEMORY.md")
    words = lambda text: set(re.findall(r"[\w-]{4,}", text.lower()))
    fact = words(memory_text(path))
    logged = {c["address"] for c in e.get("candidates", [])} | {e["address"]}
    shared = sorted(((len(fact & words(memory_text(f))), a) for a, f in pool.items() if a not in logged), reverse=True)
    return [a for k, a in shared[:n] if k]


def reconciles(events):
    """Spec 4.3: each applied reconcile of a log, with its fact's stand-in, since the log holds no fact text: the
    remembered memory, else the address that the fact's own new, replace or skip decision logged."""
    own, out = {}, []
    for e in events:
        if e.get("event") == "dedupe" and e.get("action") != "reconcile":
            own[(e["session"], e["name"])] = e.get("address")
        elif e.get("event") == "dedupe" and e.get("copy"):
            out.append((e, e.get("remembered") or own.get((e["session"], e.get("name")))))
    return out


def rewrite_check(e, fact, path_of, dedupe_fn):
    """judge.dedupe_check of one reconcile, its stand-in and rewrite as they stood when logged (fact_at): `supersede`
    (the stand-in makes the `replaced/` copy out of date) and `kept` (the rewrite keeps its true detail), or None."""
    when = datetime.fromtimestamp(e["at"] / 1000, timezone.utc)
    path = path_of(e["address"])
    copy = os.path.join(os.path.dirname(path), "replaced", e["copy"])
    stand_in, rewrite = fact and fact_at(path_of(fact), when), fact_at(path, when)
    if not (stand_in and os.path.isfile(stand_in) and os.path.isfile(rewrite) and os.path.isfile(copy)):
        return None
    old = memory_text(copy)
    return dict(supersede=dedupe_fn(memory_text(stand_in), [old], None)["supersede"][0],
                kept=dedupe_fn(memory_text(rewrite), [], old)["kept"])


def extraction_lines(since, dedupe_fn=None, yes=0.7):
    """Tickets 17, 21 and 26 from the live log: health, facts, Jev's check (cached in dedupe.jsonl) of each written fact
    and applied reconcile, store size, new CLAUDE.md suggestions. `dedupe_fn` is judge.dedupe_check; None asks nothing."""
    orhome = os.path.dirname(EVAL)
    log = os.path.join(orhome, "log", "monot.jsonl")
    events = live_log(orhome)[0]
    extract = [e for e in events if e.get("event") == "extract"]
    runs = [e for e in extract if "to" in e]
    strikes = [e for e in extract if "strike" in e]
    stops = [e for e in extract if "stop" in e]
    off = [e for e in extract if "off" in e]
    failed = sorted({e["session"] for e in strikes if e.get("failed")})
    total = Counter()
    dropped = Counter()
    for e in runs:
        total.update({k: e.get(k, 0) for k in ("proposed", "new", "replaced", "reconciled", "skipped", "normalized",
                                              "suggestions", "tokens_in", "tokens_out")})
        dropped.update(e.get("dropped") or {})
    cost = sum(e.get("cost", 0) for e in runs)

    cache_path = os.path.join(EVAL, "dedupe.jsonl")
    key = lambda e: (e["session"], e["name"], e["at"], e["action"], e["address"])
    # A row from before build step 7 was checked against the logged candidates alone: it is asked again, once.
    cache = {key(r): r for r in (read(cache_path) if os.path.exists(cache_path) else []) if r.get("unranked")}
    written = [e for e in events if e.get("event") == "dedupe" and e.get("action") in ("new", "replace")]
    rewritten = reconciles(events)
    fresh = []
    for e in written:
        path = address_path(e["address"], orhome)
        if key(e) in cache or dedupe_fn is None or not os.path.exists(path):
            continue
        cands = [c["address"] for c in e.get("candidates", []) if c["address"] != e["address"]
                 and os.path.exists(address_path(c["address"], orhome))] + unranked(e, orhome)
        copy = os.path.join(os.path.dirname(path), "replaced", e.get("copy") or "")
        old = memory_text(copy) if e["action"] == "replace" and os.path.isfile(copy) else None
        got = dedupe_fn(memory_text(path), [memory_text(address_path(a, orhome)) for a in cands], old)
        fresh.append(dict(session=e["session"], name=e["name"], at=e["at"], address=e["address"], action=e["action"],
                          candidates=cands, unranked=True, **got))
    for e, fact in rewritten:
        got = None if key(e) in cache or dedupe_fn is None else rewrite_check(e, fact, lambda a: address_path(a, orhome),
                                                                              dedupe_fn)
        if got:
            fresh.append(dict(session=e["session"], name=e["name"], at=e["at"], address=e["address"], action=e["action"],
                              fact=fact, unranked=True, **got))
    if fresh:
        with open(cache_path, "a") as fh:
            fh.writelines(json.dumps(r) + "\n" for r in fresh)
        cache.update({key(r): r for r in fresh})
    checked = [cache[key(e)] for e in written if key(e) in cache]
    rechecked = [cache[key(e)] for e, _ in rewritten if key(e) in cache]
    still_true = [r["address"] for r in rechecked if r["supersede"] < yes]
    thinned = [r["address"] for r in rechecked if r["kept"] < 0.5]
    flag = lambda kind, own: ["%s (%s)" % (r["address"], a) for r in checked if r["action"] == "new"
                              for a, p in zip(r["candidates"], r[kind]) if p >= yes and own(a)]
    repeats = flag("repeat", lambda a: True)
    missed = flag("supersede", lambda a: not a.startswith(("builtin/", "global/")))
    builtin = flag("supersede", lambda a: a.startswith("builtin/"))
    merges = [r for r in checked if r["action"] == "replace" and r.get("kept") is not None]
    lost = [r["address"] for r in merges if r["kept"] < 0.5]

    sizes = Counter()
    repos = os.path.join(orhome, "repos")
    for f in glob.glob(os.path.join(repos, "**", "*.md"), recursive=True):
        rel = os.path.relpath(os.path.dirname(f), repos)
        if os.path.basename(f) != "claude-md-suggestions.md" and not re.search(r"(^|/)(handoffs|replaced)(/|$)", rel):
            sizes[rel] += 1
    added = []
    for f in sorted(glob.glob(os.path.join(repos, "**", "claude-md-suggestions.md"), recursive=True)):
        with open(f) as fh:
            for line in fh:
                m = re.search(r" \([\w-]+, (\d{4}-\d{2}-\d{2})\)$", line.rstrip())
                if m and (since is None or m.group(1) >= since.date().isoformat()):
                    added.append("`%s`: %s" % (os.path.relpath(f, orhome), line.rstrip()[2:]))
    listed = lambda xs: ": " + "; ".join(xs[:10]) + (" …" if len(xs) > 10 else "") if xs else ""
    return [
        "", "## Extraction", "",
        "From the live log, `%s`; nothing here is replayed." % os.path.relpath(log, orhome),
        "",
        "- Health: %d runs over %d sessions, last success %s; strikes %d; sessions marked failed %d%s; last stop: %s; "
        "last start with extraction off: %s." % (
            len(runs), len({e["session"] for e in runs}), when(max(e["at"] for e in runs)) if runs else "never",
            len(strikes), len(failed), listed(failed),
            "%s at %s" % (stops[-1]["stop"], when(stops[-1]["at"])) if stops else "none",
            "%s at %s" % (off[-1]["off"], when(off[-1]["at"])) if off else "none"),
        "- Facts: proposed %d, new %d, replaced %d, reconciled %d, skipped %d, dropped %d (%s); names normalized %d; "
        "tokens %d in, %d out; cost $%.2f." % (
            total["proposed"], total["new"], total["replaced"], total["reconciled"], total["skipped"],
            sum(dropped.values()), ", ".join("%s %d" % kv for kv in sorted(dropped.items())) or "none",
            total["normalized"], total["tokens_in"], total["tokens_out"], cost),
        "- Dedupe check (ticket 26; Jev, yes at %.1f or more): %d of %d written facts checked, each against its logged "
        "candidates and up to 10 unranked memories that share the most words with it. Repeats that got through: %d%s. "
        "Missed replaces of an own fact: %d%s. New facts that make a built-in file out of date: %d%s. "
        "Merges that lost old detail: %d of %d%s. Whether a merge kept the new fact's detail is not checked: the "
        "proposed text is never stored. Reconciles checked: %d of %d applied. Not out of date before the rewrite: %d%s. "
        "Rewrites that lost old detail: %d%s." % (
            yes, len(checked), len(written), len(repeats), listed(repeats), len(missed), listed(missed), len(builtin),
            listed(builtin), len(lost), len(merges), listed(lost), len(rechecked), len(rewritten), len(still_true),
            listed(still_true), len(thinned), listed(thinned)),
        "- Store size: %s." % (", ".join("%s %d" % kv for kv in sorted(sizes.items())) or "no Monot facts yet"),
        "- CLAUDE.md suggestions added since the last report%s: %d%s." % (
            " (%s)" % since.strftime("%Y-%m-%d") if since else "", len(added), listed(added)),
    ]


def mains_of(cases):
    """Each case's main checkout: from its folder's .git while the folder exists, else the checkout another case of
    the same repo identity has (one clone, one memory directory, ticket 11), else for a removed Orca worktree
    `~/Code/<repo>` when it has the case's identity, as identity() reads it (issue 14)."""
    by_repo, out = {}, {}
    for c in cases:
        gd = git_dirs(c["folder"])[1] if os.path.isdir(c["folder"]) else None
        if gd:
            out[c["id"]] = os.path.dirname(gd)
            by_repo.setdefault(c["repo"], out[c["id"]])
    for c in cases:
        gone = re.search(r"/orca/workspaces/([^/]+)/", c["folder"] + "/")
        code = os.path.join(HOME, "Code", gone.group(1)) if gone else None
        if c["id"] not in out and c["repo"]:
            out[c["id"]] = by_repo.get(c["repo"]) or (code if code and identity(code)[1] == c["repo"] else None)
    return out


def pick_home(orhome, toml):
    """Picks on in a scratch home: `toml` as extract.toml with `pick` set to true and no `extract` line, so a user
    who turned extraction off still replays it."""
    os.makedirs(orhome, exist_ok=True)
    lines = [l for l in toml.splitlines() if l.partition("=")[0].strip() not in ("pick", "extract")]
    with open(os.path.join(orhome, "extract.toml"), "w") as fh:
        fh.write("\n".join(lines + ["pick = true"]) + "\n")


def toml_value(toml, key):
    """`key`'s value in `toml`, read the way `Settings::load` reads it: the first `key` line, quotes off, None when empty."""
    lines = (l.split("=", 1) for l in toml.splitlines() if "=" in l)
    return next((v.strip().strip('"') for k, v in lines if k.strip() == key), None) or None


def names_plan_provider(toml):
    """Whether `toml` runs on the Plan provider, as `Settings::load` reads it: no provider line, or "claude-code"."""
    return toml_value(toml, "provider") in (None, "claude-code")


def pick_cap(toml):
    """`toml`'s `pick_cap`, parsed as Rust parses a u64, else PICK_CAP: a session with this many calls starts no pick job."""
    v = toml_value(toml, "pick_cap") or ""
    return int(v) if re.fullmatch(r"\+?[0-9]+", v) and int(v) < 2 ** 64 else PICK_CAP


def plan_env(env, provider):
    """A case home's `env` with what the Plan provider's `claude` needs when `provider` names it: the real login store
    linked into the scratch HOME (the Keychains of macOS, and the credentials file of Linux when there is one), USER,
    and the folder of `claude` on the harness's own PATH first on PATH."""
    if provider is None or not names_plan_provider(provider):
        return env
    claude = shutil.which("claude")
    if not claude:
        sys.exit("the Plan provider needs claude on PATH")
    link = os.path.join(env["HOME"], "Library", "Keychains")
    if not os.path.lexists(link):
        os.makedirs(os.path.dirname(link), exist_ok=True)
        os.symlink(os.path.join(HOME, "Library", "Keychains"), link)
    login, link = os.path.join(HOME, ".claude", ".credentials.json"), os.path.join(env["HOME"], ".claude", ".credentials.json")
    if os.path.exists(login) and not os.path.lexists(link):
        os.makedirs(os.path.dirname(link), exist_ok=True)
        os.symlink(login, link)
    return dict(env, USER=os.environ.get("USER", ""), PATH=os.path.dirname(claude) + ":" + env["PATH"])


def real_provider():
    """The user's extract.toml text, for the case homes of a `--picks` run (spec 5.2)."""
    orhome = os.path.dirname(EVAL)
    try:
        with open(os.path.join(orhome, "extract.toml")) as toml:
            return toml.read()
    except OSError:
        sys.exit("--picks needs extract.toml in %s" % orhome)


def transcript_before(c, dst):
    """Copies the case session's transcript up to, not including, the case's prompt to `dst` (spec 5.2). Nothing is
    copied when the transcript or the prompt is gone."""
    paths = glob.glob(os.path.join(PROJECTS, "*", c["session"] + ".jsonl"))
    turn = next((t for t in scan(paths[0])["turns"] if t["at"] == c["at"]), None) if paths else None
    if turn:
        copy_turns(dict(path=paths[0]), dict(copy=dst, pos=0, done=0), turn["line"], [])


def wait_pick(log, sid, prompt=None):
    """The `pick` line of session `sid`'s job, the job of the prompt with the id `prompt` when one is given, or an
    error line after PICK_WAIT seconds (spec 5.2)."""
    end = time.monotonic() + PICK_WAIT
    while time.monotonic() < end:
        try:
            line = next((e for e in read(log) if e.get("event") == "pick" and e.get("session") == sid
                         and prompt in (None, e.get("prompt_id"))), None)
        except (OSError, ValueError):
            line = None
        if line:
            return line
        time.sleep(0.1)
    return dict(event="pick", session=sid, memory=None, skip="error", error="no pick line in %d s" % PICK_WAIT, cost=0)


def replay_cases(binary, cases, mains, provider=None, frozen=None):
    """Ticket 16: each case through `monot recall` in its own stand-in world: a folder whose `.git` holds the
    case's origin and branch, the case's worktree (else the repo's main checkout) linked in so the path check sees
    today's tree, and a scratch home with the case's memories (memories_at) where the binary looks for them. Returns
    one result per case: candidates, injections, drops, timing. `provider`, the extract.toml text, turns picks on
    (spec 5.2).
    `frozen`, a case set's folder (freeze_set), replays from its copies: the memories, the session's ledger and pick
    calls, the transcript and the named documents."""
    tmp = scratch()
    orhome = os.environ.get("MONOT_HOME") or os.path.expanduser("~/.monot")
    results = []
    try:
        for i, c in enumerate(cases):
            folder, home = os.path.join(tmp, "w%d" % i), os.path.join(tmp, "h%d" % i)
            os.makedirs(folder)
            os.makedirs(home)
            at, main = ts_of(c["at"]), mains.get(c["id"])
            if c["repo"]:
                os.makedirs(os.path.join(folder, ".git", "refs", "heads"))
                with open(os.path.join(folder, ".git", "config"), "w") as fh:
                    fh.write('[remote "origin"]\n\turl = https://%s\n' % re.sub(r"^local/", "local.invalid/", c["repo"]))
                checkout(folder, c["branch"])
            tree = c["folder"] if c["repo"] and os.path.isdir(c["folder"]) else main
            if tree and os.path.isdir(tree):
                for entry in os.listdir(tree):
                    if entry != ".git":
                        os.symlink(os.path.join(tree, entry), os.path.join(folder, entry))
            if frozen:
                memories = {a: os.path.join(frozen, "blobs", h) for a, (h, _) in c["memories"].items()}
                times = {a: mtime for a, (_, mtime) in c["memories"].items()}
            else:
                memories = memories_at(c, main, at, orhome)
                times = {a: os.stat(f).st_mtime for a, f in memories.items()}
            for address, src in memories.items():
                dst = os.path.join(home, home_path(address, folder))
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copyfile(src, dst)
                os.utime(dst, (times[address], times[address]))
                if not address.startswith("builtin/"):
                    unexpired(dst, at)
            env = plan_env(dict(HOME=home, MONOT_HOME=os.path.join(home, ".monot"), CLAUDE_CODE_ENTRYPOINT="cli",
                                CLAUDE_PROJECT_DIR=folder, PATH="/usr/bin:/bin"), provider)
            ask = dict(session_id=c["session"], cwd=folder, prompt=c["prompt"], hook_event_name="UserPromptSubmit")
            drift = 0
            if frozen:
                os.makedirs(os.path.join(env["MONOT_HOME"], "sessions"))
                ledger = [re.sub(r"^builtin/[^/]+/", "builtin/%s/" % slug(folder), a) for a in c["state"]["ledger"]]
                with open(os.path.join(env["MONOT_HOME"], "sessions", c["session"] + ".json"), "w") as fh:
                    json.dump(dict(c["state"], ledger=ledger), fh)
                for typed, kind, h in c["docs"]:
                    if kind == "abs":
                        drift += not os.path.isfile(typed) or blob_hash(typed) != h
                    else:
                        place(home if kind == "home" else folder, typed[2:] if kind == "home" else typed,
                              os.path.join(frozen, "blobs", h))
            if provider is not None:
                pick_home(env["MONOT_HOME"], provider)
                ask.update(prompt_id=c["id"], transcript_path=os.path.join(tmp, "t%d.jsonl" % i))
                if frozen:
                    copy_turns(dict(path=os.path.join(frozen, c["transcript"])), dict(copy=ask["transcript_path"], pos=0, done=0),
                               c["lines"], [])
                else:
                    transcript_before(c, ask["transcript_path"])
            # The first call builds the index; the case's own call is timed the way a live prompt runs, warm.
            subprocess.run([binary, "recall"], env=env, capture_output=True, input=json.dumps(dict(
                session_id="warm", cwd=folder, prompt="warm the index with a prompt that recalls nothing")).encode())
            began = time.perf_counter()
            subprocess.run([binary, "recall"], env=env, capture_output=True, input=json.dumps(ask).encode())
            ms = (time.perf_counter() - began) * 1000
            log = os.path.join(env["MONOT_HOME"], "log", "monot.jsonl")
            events = read(log) if os.path.exists(log) else []
            recall = next((e for e in events if e.get("event") == "recall" and e.get("session") == c["session"]), {})
            stand_in, real = "builtin/%s/" % slug(folder), "builtin/%s/" % slug(main or "")
            fix = lambda a: a.replace(stand_in, real) if main else a
            rot = lambda a: rot_of(memories[a], main) if a in memories and main else None
            results.append(dict(
                case=c["id"], ms=round(ms, 1), terms=recall.get("terms", 0), index_size=recall.get("index_size", 0),
                blind=bool(c["repo"]) and not main,
                skipped=next((e["reason"] for e in events if e.get("event") == "skipped" and e.get("session") == c["session"]), None),
                candidates=[dict(x, address=fix(x["address"]), rot=rot(fix(x["address"]))) for x in recall.get("candidates", [])],
                injected=[fix(a) for a in recall.get("injected", [])], dropped=recall.get("dropped", {}),
                errors=[e.get("error", "")[:60] for e in events if e.get("event") == "error"], memories=memories,
                drift=drift))
            if provider is not None and not results[-1]["skipped"] and c.get("state", {}).get("picks", 0) < pick_cap(provider):
                line = wait_pick(log, c["session"])
                try:
                    with open(os.path.join(env["MONOT_HOME"], "picks", c["session"], c["id"] + ".json")) as fh:
                        address = fix(json.load(fh)["address"])
                except (OSError, ValueError, KeyError):
                    address = None
                take_pick(results[-1], dict(line, memory=line.get("memory") and fix(line["memory"])), address,
                          c["state"]["ledger"] if frozen else ())
    finally:
        shutil.rmtree(tmp)
    return results


def take_pick(r, line, address, ledger=()):
    """Spec 5.2: the pick job's log `line` and its result file's `address` (None without one) on a case's result. A
    pick that `recall` injected or that the session's `ledger` holds is the tool hook's `ledger` drop; any other is one
    more injection, in `picked`."""
    r["pick"], r["picked"] = dict(line), []
    if address is None:
        return
    if address in r["injected"] or address in ledger:
        r["pick"]["reason"] = "ledger"
        return
    hashes = {x["address"]: x["text_hash"] for x in r["candidates"]}
    if address not in hashes and address in r["memories"]:
        hashes[address] = blob_hash(r["memories"][address])
    r["picked"].append(dict(address=address, text_hash=hashes.get(address, "")))


def load_labels(path):
    return {(r["case"], r["address"], r["text_hash"]): r["label"] for r in (read(path) if os.path.exists(path) else [])}


def reply_before(s, at):
    """Claude's last text before the prompt at `at`, task notification turns aside, as the pick reads the session."""
    texts = [x for t in (s["turns"] if s else []) if "<task-notification>" not in t["ask"] and t["at"] < at
             for g in t["groups"] for x in g["text"]]
    return texts[-1] if texts else ""


def label_candidates(cases, results, by_sid, label_fn, path=None):
    """Ticket 16: every logged candidate and pick gets a label in `path` (the eval set's labels.jsonl by default),
    reused until the memory's text changes. The judge is called only for memories with no label yet, one call per
    case. A frozen case brings its own earlier prompts."""
    path = path or os.path.join(EVAL, "labels.jsonl")
    labels = load_labels(path)
    if not label_fn:
        return labels
    with open(path, "a") as fh:
        for c, r in zip(cases, results):
            todo = list({x["address"]: x for x in r["candidates"] + r.get("picked", [])
                         if (c["id"], x["address"], x["text_hash"]) not in labels}.values())
            if not todo:
                continue
            s = by_sid.get(c["session"])
            earlier = c["earlier"] if "earlier" in c else [t["ask"] for t in s["turns"] if t["real"] and t["at"] < c["at"]][-2:] if s else []
            for row in label_fn(c, todo, r["memories"], earlier, reply_before(s, c["at"])):
                labels[(row["case"], row["address"], row["text_hash"])] = row["label"]
                fh.write(json.dumps(row) + "\n")
    return labels


def kind_of(result, address):
    path = result["memories"].get(address)
    kind = front(path, "type") or "memory" if path else "?"
    return "builtin " + kind if address.startswith("builtin/") else kind


def gate_metrics(cases, results, labels, gate=None, rot=None, min_rows=0, picks=False):
    """Precision, misses and false injections (ticket 16) at the binary's own gate (None), or with the top 3
    candidates at `gate` or above injected in an index of `min_rows` rows or more, the 1,040-character cap left out.
    `rot` "any" or "all" also drops the candidates that rule would drop (rot_of). `picks` adds the picks of a
    `--picks` run to the binary's own gate."""
    m = dict(injections=0, useful=0, unlabeled=0, misses=0, false=0, cases=0, kinds=Counter(), kinds_useful=Counter())
    for c, r in zip(cases, results):
        label = lambda x: labels.get((c["id"], x["address"], x["text_hash"]))
        picked = r.get("picked", []) if picks and gate is None else []
        useful = {x["address"] for x in r["candidates"] + picked if label(x) == "useful"}
        kept = [x for x in r["candidates"] if not (rot and x.get("rot") in {"any": ("any", "all"), "all": ("all",)}[rot])]
        if gate is None:
            inj = [x for x in kept if x["address"] in r["injected"]] + picked
        elif r.get("index_size", 0) >= min_rows:
            inj = [x for x in kept if x["score"] >= gate][:3]
        else:
            inj = []
        m["cases"] += bool(inj)
        m["injections"] += len(inj)
        m["useful"] += sum(label(x) == "useful" for x in inj)
        m["unlabeled"] += sum(label(x) is None for x in inj)
        m["misses"] += len(useful - {x["address"] for x in inj})
        m["false"] += len(inj) if inj and not useful else 0
        for x in inj:
            m["kinds"][kind_of(r, x["address"])] += 1
            m["kinds_useful"][kind_of(r, x["address"])] += label(x) == "useful"
    return m


def sweep(cases, results, labels, min_rows=0):
    """The gate threshold, calibrated offline over the logged scores (ticket 16) with the gate closed below `min_rows`
    rows: the most useful injections at a precision of 0.67 or more over at least 5 injections; fewer false
    injections, then the higher threshold, break ties. Without such a threshold, the most precise one."""
    grid = sorted({round(x["score"], 2) for r in results for x in r["candidates"]} | {0.0})
    rows = [(t, gate_metrics(cases, results, labels, t, min_rows=min_rows)) for t in grid]
    enough = [(t, m) for t, m in rows if m["injections"] >= 5]
    ok = [(t, m) for t, m in enough if m["useful"] / m["injections"] >= GOAL]
    if ok:
        best_threshold = max(ok, key=lambda tm: (tm[1]["useful"], -tm[1]["false"], tm[0]))
    else:
        best_threshold = max(enough or rows, key=lambda tm: (tm[1]["useful"] / max(tm[1]["injections"], 1), tm[0]))
    return rows, best_threshold, bool(ok)


def line_idents(path):
    """The identifiers the injected line carries (tickets 19 and 21): the body's when it fits in 200 characters,
    else the description's plus the body's, in order, while the line stays under 200 characters."""
    with open(path, encoding="utf-8", errors="replace") as fh:
        text = fh.read()
    body = text[4:].partition("\n---")[2] if text.startswith("---\n") and "\n---" in text[4:] else text
    body = " ".join(body.split())
    if len(body) <= 200:
        return IDENT.findall(body)
    desc = front(path, "description")
    ids, room = IDENT.findall(desc), 200 - min(len(desc), 200) - 3
    for i in IDENT.findall(body):
        if i not in desc and i not in ids and len(i) + 2 <= room:
            ids.append(i)
            room -= len(i) + 2
    return ids


def lacked(idents, prompt):
    """The identifiers the prompt lacks: its text nowhere holds one, without its backticks and last dot, with no letter,
    digit, `_` or `-` right after it."""
    return [i for i in idents if not re.search(re.escape(i.strip("`").rstrip(".")) + r"(?![A-Za-z0-9_-])", prompt)]


def repeats(idents, after):
    """Whether `after` holds one of the identifiers without its last dots, the end of the line's sentence. One with no
    letter or digit left, such as `_/.`, counts in no answer."""
    return any(re.search(r"[^\W_]", i) and i in after for i in (i.rstrip(".") for i in idents))


def used_signal(case, s, path, address, idents=None):
    """Ticket 19 item 5 and issue 37: the next assistant turn names the memory's file name, the end of its address, as
    a whole word, or an identifier of the recall line (`idents`, else from `path`) the prompt lacks (`lacked`). None with
    no transcript, and when the prompt lacks no identifier of the line, also when the turn names the file."""
    t = next((t for t in s["turns"] if t["at"] == case["at"]), None) if s else None
    if not t:
        return None
    ids = lacked(line_idents(path) if idents is None else idents, case["prompt"])
    if not ids:
        return None
    after = "\n".join(x for g in t["groups"] for x in g["text"]) + "\n" + "\n".join(json.dumps(i, ensure_ascii=False) for _, i in t["tools"])
    stem = re.escape(address.rsplit("/", 1)[-1])
    named = bool(stem) and re.search(r"(?<![A-Za-z0-9_-])%s(?![A-Za-z0-9_-])" % stem, after)
    return bool(named) or repeats(ids, after)


def fnv(text):
    """FNV-1a 64, the hash the binary logs a prompt under."""
    h = 0xCBF29CE484222325
    for b in text.encode("utf-8"):
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return "%016x" % h


def blob_hash(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return fnv(fh.read())


def turn_of(e, turns, near_ms=15000, queued=()):
    """The turn a logged prompt came from: the turn with its hash nearest in time, else the turn nearest in time
    within `near_ms`. The transcript rewrites some prompts the hook saw: a skill typed by its short name gets its
    plugin name, and spaces after a command are trimmed. Its line is written up to about 10 s after the hook runs.
    A prompt queued while a turn ran (typed mid-turn, or a Code Mode script result in Claude Code 2.1.327 and 2.1.328)
    has no user line. So a hash miss gets no turn when a `queued` line (ms and hash, from `scan`) within `near_ms`
    has the prompt's hash, or lands within QUEUED_MS of the hook while no turn starts within OWN_TURN_MS of it."""
    at = e.get("started_at", e.get("at"))
    gap = lambda t: abs(t["start"].timestamp() * 1000 - at) if at is not None else 0
    same = [t for t in turns if fnv(t["ask"]) == e.get("prompt_hash")]
    if same or at is None:
        return min(same, key=gap, default=None)
    near = min(turns, key=gap, default=None)
    if not near or gap(near) > near_ms:
        return None
    if any(h == e.get("prompt_hash") and abs(q - at) <= near_ms for q, h in queued):
        return None
    if gap(near) > OWN_TURN_MS and any(-QUEUED_MS[0] <= q - at <= QUEUED_MS[1] for q, _ in queued):
        return None
    return near


def live_expansions(by_sid):
    """Ticket 19: over the live recall log, the prompts that got an injection, and how many of them saw the model
    call `recall` on an injected address in that turn. The frame's tool sentence goes if the first 100 show none."""
    prompts = expanded = 0
    for e in live_log(os.path.dirname(EVAL))[0]:
        if e.get("event") != "recall" or not e.get("injected"):
            continue
        s = by_sid.get(e.get("session"))
        t = turn_of(e, s["turns"], queued=s["queued"]) if s else None
        if not t:
            continue
        prompts += 1
        expanded += any(n == MCP_RECALL and (i or {}).get("query") in e["injected"] for n, i in t["tools"])
    return prompts, expanded


def live_pr_urls(by_sid, label_fn=None, version="0.4.0"):
    """Issue 13's live line: the real prompts with a PR URL in the recall log since the first `update` event of the
    binary step from or to `version`. An injection is an injected address that is also a candidate, so a pushed
    handoff record is not one. `label_fn` labels each injection once, in labels.jsonl."""
    orhome = os.path.dirname(EVAL)
    events = live_log(orhome)[0]
    start = min((e["at"] for e in events if e.get("event") == "update" and e.get("step") == "binary"
                 and version in (e.get("from"), e.get("to"))), default=None)
    if start is None:
        return "- Live PR URL prompts (issue 13): binary %s is not in the recall log yet, so nothing is counted." % version
    cases, results = [], []
    for e in events:
        s = by_sid.get(e.get("session")) if e.get("event") == "recall" and e.get("at", 0) >= start else None
        t = turn_of(e, s["real"], queued=s["queued"]) if s else None
        if not t or not PR_URL.search(t["ask"]):
            continue
        injected = [x for x in e.get("candidates", []) if x["address"] in e.get("injected", [])]
        paths = {x["address"]: address_path(x["address"], orhome) for x in injected}
        cases.append(dict(id="live:%s:%s" % (e["session"], e["prompt_hash"]), session=e["session"], at=t["at"],
                          prompt=t["ask"]))
        results.append(dict(candidates=injected, memories={a: p for a, p in paths.items() if os.path.exists(p)}))
    labels = label_candidates(cases, results, by_sid, label_fn)
    injections = [(c, x) for c, r in zip(cases, results) for x in r["candidates"]]
    got = Counter(labels.get((c["id"], x["address"], x["text_hash"])) for c, x in injections)
    changed = 0
    for c, x in injections:
        path = address_path(x["address"], orhome)
        changed += not os.path.exists(path) or os.path.getmtime(path) > ts_of(c["at"]).timestamp()
    return ("- Live PR URL prompts (issue 13), in the recall log since binary %s at %s: %d prompts, %d with an injection, "
            "%d injections, precision %s. Labels: useful %d, partly %d, noise %d, unlabeled %d. Injected memories whose "
            "file changed after the prompt: %d." % (
                version, when(start), len(cases), sum(bool(r["candidates"]) for r in results), len(injections),
                rate(got["useful"], len(injections)), got["useful"], got["partly"], got["noise"], got[None], changed))


def agreement(rows):
    """Jev against the hand labels of spec Appendix A (ticket 09): rows of {case, hand, jev}."""
    judged = [r for r in rows if r.get("jev")]
    exact = sum(r["hand"] == r["jev"] for r in judged)
    useful = sum((r["hand"] == "useful") == (r["jev"] == "useful") for r in judged)
    return ("Jev against the %d hand labels of spec Appendix A: exact %s, useful-or-not %s%s. Per case: %s."
            % (len(rows), rate(exact, len(judged)), rate(useful, len(judged)),
               "" if len(judged) == len(rows) else ", %d not judged" % (len(rows) - len(judged)),
               ", ".join("%s hand %s jev %s" % (r["case"], r["hand"], r.get("jev")) for r in rows)))


def binary_gate():
    """The gate the binary was built with, read from src/index.rs beside this file: (threshold, the index size below
    which it stays closed)."""
    src = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src", "index.rs")
    try:
        with open(src) as fh:
            text = fh.read()
        return (float(re.search(r"pub const GATE: f64 = ([\d.]+);", text).group(1)),
                int(re.search(r"pub const MIN_ROWS: i64 = (\d+);", text).group(1)))
    except (OSError, AttributeError):
        return None


def tool_ms(c, by_sid):
    """Milliseconds from a case's prompt to the first tool call of its turn, from the freeze or else the transcript;
    None when the turn calls no tool or the transcript is gone."""
    if "first_tool_ms" in c:
        return c["first_tool_ms"]
    s = by_sid.get(c["session"])
    t = next((t for t in s["turns"] if t["at"] == c["at"]), None) if s else None
    return round((t["tool_at"] - t["start"]).total_seconds() * 1000) if t and t.get("tool_at") else None


def pick_lines(cases, results, labels, by_sid=None):
    """Spec 5.2's lines for a `--picks` run: the binary's gate with and without the picks, and the pick jobs, with
    their mean cost against the 4.4-cent limit and whether a pick is ready before its turn's first tool call."""
    on, off = gate_metrics(cases, results, labels, picks=True), gate_metrics(cases, results, labels)
    picked = [(c, x) for c, r in zip(cases, results) for x in r.get("picked", [])]
    useful = sum(labels.get((c["id"], x["address"], x["text_hash"])) == "useful" for c, x in picked)
    waits = [(r["pick"].get("ms"), tool_ms(c, by_sid or {})) for c, r in zip(cases, results) if r.get("picked")]
    jobs = [r["pick"] for r in results if r.get("pick")]
    ms = [j["ms"] for j in jobs if "ms" in j]
    errors = [j for j in jobs if j.get("skip") == "error"]
    chosen = [j for j in jobs if j.get("memory") and j.get("skip") != "error"]
    dropped = Counter(filter(None, (j.get("skip") or j.get("reason") for j in chosen)))
    skips = Counter(j["skip"] for j in jobs if not j.get("memory") and j.get("skip") not in (None, "error"))
    listed = lambda counts: ", ".join("%s %d" % kv for kv in sorted(counts.items())) or "none"
    return [
        "At the binary's gate with the picks (spec 5.2): injections %d on %d cases (picks %d), useful %d (picks %d), "
        "precision %s, unlabeled %d. Goals: precision 0.67 or more, useful 13 or more. Without the picks: injections %d, "
        "useful %d, precision %s." % (
            on["injections"], on["cases"], len(picked), on["useful"], useful, rate(on["useful"], on["injections"]), on["unlabeled"], off["injections"], off["useful"],
            rate(off["useful"], off["injections"])),
        "",
        "- Pick jobs started: %d. Picks with a memory: %d; dropped: %s; injected: %d. No memory picked: %d. Skips: %s. "
        "Errors: %d%s. Cost of the pick lines: $%.2f." % (
            len(jobs), len(chosen), listed(dropped), len(picked),
            sum(1 for j in jobs if not j.get("memory") and not j.get("skip")), listed(skips), len(errors),
            " (%s)" % ", ".join("%d × %s" % (n, e) for e, n in Counter(j.get("error", "")[:60] for j in errors).items())
            if errors else "", sum(j.get("cost") or 0 for j in jobs)),
        "- Picks alone: precision %s. Mean cost per pick job: %.2f cents (limit 4.4). Job time: p50 %d ms, p95 %d ms. "
        "Injected picks ready before their turn's first tool call: %d of %d; turns with no tool call or no transcript: "
        "%d." % (
            rate(useful, len(picked)), 100 * sum(j.get("cost") or 0 for j in jobs) / max(len(jobs), 1), pct(ms, 0.5),
            pct(ms, 0.95), sum(1 for took, wait in waits if None not in (took, wait) and took < wait), len(waits),
            sum(1 for _, wait in waits if wait is None)),
    ]


def level2_lines(cases, results, labels, by_sid, gate, label_fn=None, picks=False):
    """The report's level-2 section. `label_fn` labels the live injections on PR URL prompts (live_pr_urls). `picks`
    adds the lines of a `--picks` run (pick_lines)."""
    searched = [(c, r) for c, r in zip(cases, results) if not r["skipped"]]
    skips = Counter(r["skipped"] for r in results if r["skipped"])
    dropped = Counter()
    for r in results:
        dropped.update(r["dropped"])
    cands = [(c, x) for c, r in zip(cases, results) for x in r["candidates"]]
    got = Counter(labels.get((c["id"], x["address"], x["text_hash"])) for c, x in cands)
    at_gate = gate_metrics(cases, results, labels)
    min_rows = gate[1] if gate else 0
    rows, (best_threshold, best), met = sweep(cases, results, labels, min_rows)
    calibration = os.path.join(EVAL, "calibration.jsonl")
    confirm, used = [], Counter()
    for c, r in zip(cases, results):
        for x in r["candidates"]:
            label = labels.get((c["id"], x["address"], x["text_hash"]))
            path = r["memories"].get(x["address"])
            fired = used_signal(c, by_sid.get(c["session"]), path, x["address"]) if path else None
            used[fired] += 1
            if x["address"] in r["injected"] or label == "partly" or (label == "noise" and fired):
                confirm.append("%s %s (%sjev %s, used signal %s)" % (c["id"], x["address"],
                                                                  "injected, " if x["address"] in r["injected"] else "", label, fired))
    live, expanded = live_expansions(by_sid)
    timings = sorted(r["ms"] for _, r in searched)
    step = max(1, len(rows) // 12)
    shown = sorted({rows[i][0] for i in range(0, len(rows), step)} | {best_threshold, rows[-1][0]})
    lines = [
        "", "## Level 2: recalled memories", "",
        "Each of the %d frozen cases replayed through `monot recall` in its own stand-in world (ticket 16): a "
        "folder with the case's origin and branch, the repo's main checkout linked in for the path check, and the "
        "built-in memory files born before the prompt, with today's text. Searched: %d. Skipped by the binary: %s. "
        "No repo, so global memories only: %d. Main checkout unknown: %d."
        % (len(cases), len(searched), ", ".join("%s %d" % kv for kv in sorted(skips.items())) or "none",
           sum(1 for c in cases if not c["repo"]), sum(r["blind"] for r in results)),
        "",
        "- Candidates: %d over %d cases, the top 5 after the drops (dropped before ranking: %s). Labels: useful %d, "
        "partly %d, noise %d, unlabeled %d." % (len(cands), sum(1 for _, r in searched if r["candidates"]),
                                                  ", ".join("%s %d" % kv for kv in sorted(dropped.items())) or "none",
                                                  got["useful"], got["partly"], got["noise"], got[None]),
        "- Jev calibration: %s" % (agreement(read(calibration)[-len(HAND):]) if os.path.exists(calibration)
                                   else "not run (`python3 eval/judge.py calibrate`)."),
        "- Used signal over the injected line's identifiers (ticket 19): fired %d, silent %d, not judged %d. To confirm by hand "
        "(injected, or Jev says partly, or noise while the signal fired): %d%s" % (used[True], used[False], used[None], len(confirm),
                                                                       ": " + "; ".join(confirm[:15]) + (" …" if len(confirm) > 15 else "") if confirm else "."),
        "- Live, from the recall log: %d prompts got an injection, and in %d of them the model then called `recall` on "
        "an injected address (ticket 19: the frame's tool sentence goes if the first 100 show none)." % (live, expanded),
        live_pr_urls(by_sid, label_fn),
        "",
        "At the binary's gate (%s), injections %d on %d cases: precision %s, misses %d, false injections %s, "
        "unlabeled %d. Goals: precision 0.67 or more, false injections 0."
        % ("%.2f and above, in an index of %d rows or more" % gate if gate else "?", at_gate["injections"], at_gate["cases"],
           rate(at_gate["useful"], at_gate["injections"]), at_gate["misses"], rate(at_gate["false"], at_gate["injections"]),
           at_gate["unlabeled"]),
        "",
    ] + (pick_lines(cases, results, labels, by_sid) + [""] if picks else []) + [
        "| Memory type | Injections | Useful | Precision |", "|---|---|---|---|",
    ]
    lines += ["| %s | %d | %d | %s |" % (k, n, at_gate["kinds_useful"][k], rate(at_gate["kinds_useful"][k], n))
              for k, n in sorted(at_gate["kinds"].items())]
    lines += [
        "",
        "Threshold sweep over the logged scores, the top 3 candidates at the threshold or above injected in an index of "
        "%d rows or more (the 1,040-character cap left out). Best threshold: %.2f, %s." % (
            min_rows, best_threshold, "precision %s with %d misses and %d false injections"
            % (rate(best["useful"], best["injections"]), best["misses"], best["false"])
            + ("" if met else "; no threshold reaches 0.67 over 5 or more injections")),
        "",
        "| Threshold | Injections | Cases | Precision | Misses | False injections |", "|---|---|---|---|---|---|",
    ]
    lines += ["| %.2f%s | %d | %d | %s | %d | %d |" % (t, " (best threshold)" if t == best_threshold else "", m["injections"], m["cases"],
                                                        rate(m["useful"], m["injections"]), m["misses"], m["false"])
              for t, m in rows if t in shown]
    variants = ["%s: injections %d, precision %s, misses %d, false injections %d" % (
        name, v["injections"], rate(v["useful"], v["injections"]), v["misses"], v["false"])
        for name, v in (("any cited path missing", gate_metrics(cases, results, labels, best_threshold, "any", min_rows)),
                        ("every cited path missing", gate_metrics(cases, results, labels, best_threshold, "all", min_rows)))]
    lines += [
        "",
        "Rot (ticket 09): the binary drops a pointer fact whose path or symbol is gone; dropped in this replay: %d. Candidates "
        "citing a path the main checkout lacks: %d of %d (every cited path missing: %d). Dropping them too, at the "
        "best threshold: %s." % (dropped["rot"], sum(1 for _, x in cands if x.get("rot")), len(cands),
                       sum(1 for _, x in cands if x.get("rot") == "all"), "; ".join(variants)),
        "",
        "Replay latency of `monot recall` over the %d searched cases, process start included%s: p50 %.1f ms, "
        "p95 %.1f ms. Binary errors: %s." % (len(timings), ", with picks on" if picks else "", pct(timings, 0.5), pct(timings, 0.95),
                                             ", ".join("%d × %s" % kv for kv in Counter(e for r in results for e in r["errors"]).items()) or "none"),
    ]
    return lines, best_threshold


def push_is_right(s, push):
    """Ticket 13: the session shares an alias with the pushed record, or does 2 or more real turns on its branch."""
    return bool(push["aliases"] & s["tickets"]) or sum(t["branch_end"] == push["branch"] for t in s["real"]) >= 2


def verdict(s, push):
    """Ticket 13's test can never pass a push to a session with one real prompt and no shared alias: it is unjudged."""
    return "right" if push_is_right(s, push) else "unjudged" if len(s["real"]) < 2 else "wrong"


def is_late(s, push):
    """A turn before the push ended on its branch and edited a file or ran `git commit` in Bash."""
    return any(t["branch_end"] == push["branch"] and (n in EDITS or n == "Bash" and GIT_COMMIT.search(inp.get("command", "")))
               for t in s["turns"][:push["turn"]] for n, inp in t["tools"])


def live_routes():
    """The live recall log's `pushed` events by route, and the time of its first event."""
    events = live_log(os.path.dirname(EVAL))[0]
    return Counter(e.get("how") for e in events if e.get("event") == "pushed"), min((e["at"] for e in events if "at" in e), default=None)


def found_in(text, roots, folders):
    """mine() over pushed text, with each repo-relative path also read from every worktree root it may belong to."""
    found = mine(text, *folders)
    for p in list(found["paths"]):
        if not p.startswith(("/", "~")):
            found["paths"].update(q for q in (norm_path(r + "/" + p, f) for r in roots for f in folders) if q)
    return found


def pct(values, q):
    v = sorted(values)
    return v[min(len(v) - 1, int(q * len(v)))] if v else 0


def case(cid, s, t, known):
    root, repo = identity(s["cwd"])
    return dict(id=cid, session=s["sid"], at=t["at"], prompt=t["ask"], repo=repo or known.get(repo_of(s["cwd"])),
                branch=t["branch_start"], folder=root or s["cwd"])


def seed_case(seed, known):
    paths = glob.glob(os.path.join(PROJECTS, "*", seed["session"] + ".jsonl"))
    s = scan(paths[0]) if paths else dict(turns=[])
    turns = [t for t in s["turns"] if t["at"] == seed["at"]]
    if not turns:
        sys.exit("appendix-a.jsonl: %s: no prompt at %s in session %s" % (seed["id"], seed["at"], seed["session"]))
    return case(seed["id"], s, turns[0], known)


def read(path):
    with open(path) as fh:
        return [json.loads(line) for line in fh if line.strip()]


SAID = set()


def live_log(home, others=None):
    """The live log of `home`, rotated copies included, oldest file first, without the lines of Codex and OpenCode
    sessions, which hold a `coding_agent`. Returns the lines and how many it left out; `others`, a list, gets those."""
    folder = os.path.join(home, "log")
    names = [n for n in os.listdir(folder) if n.startswith("monot.jsonl")] if os.path.isdir(folder) else []
    lines, left = [], []
    for name in sorted(names, key=lambda n: (n != "monot.jsonl", n), reverse=True):
        with open(os.path.join(folder, name), encoding="utf-8", errors="replace") as fh:
            for line in fh:
                try:
                    e = json.loads(line)
                except ValueError:
                    continue
                if isinstance(e, dict):
                    (left if e.get("coding_agent") else lines).append(e)
    if left and (home, len(left)) not in SAID:
        SAID.add((home, len(left)))
        print("%s: left out %d log lines of Codex and OpenCode sessions" % (home, len(left)), file=sys.stderr)
    if others is not None:
        others += left
    return lines, len(left)


def record_of(address, orhome):
    """A pushed handoff record's branch and aliases as its file stands: the live record, else its newest retired copy."""
    path = address_path(address, orhome)
    if not os.path.exists(path):
        d, stem = os.path.split(path[:-3])
        copies = sorted(glob.glob(os.path.join(d, "retired", stem + ".*.md")))
        path = copies[-1] if copies else None
    return path and dict(branch=front(path, "branch"), aliases=set(front(path, "aliases").split(", ")) - {""})


def daily(orhome):
    """Daily stats (spec sections 4 and 5): one row per local day of the recall log, without `written_at`. A line from
    before 0.10.0 lacks `identifiers` or `branch`, so its check reads the memory or record file as it stands now."""
    events = live_log(orhome)[0]
    paths = {os.path.basename(p)[:-6]: p for p in sorted(glob.glob(os.path.join(PROJECTS, "*", "*.jsonl")))}
    by_sid, recalls, days = {}, defaultdict(list), defaultdict(lambda: defaultdict(list))
    for sid in {e.get("session") for e in events} & set(paths):
        s = by_sid[sid] = scan(paths[sid])
        s["real"] = [t for t in s["turns"] if t["real"]]
        s["tickets"] = {tk for t in s["real"] for tk in tickets_in(t["ask"])}
    for e in events:
        if e.get("event") == "recall":
            recalls[e.get("session")].append(e)
        days[datetime.fromtimestamp(e["at"] / 1000).date().isoformat()][e.get("event")].append(e)
    picks = {(e.get("prompt_id"), e.get("memory")): e for e in events if e.get("event") == "pick"}
    cleared = defaultdict(list)
    for e in events:
        if e.get("event") == "ledger_cleared":
            cleared[e.get("session")].append(e["at"])

    def signal(s, t, idents, address):
        """The used signal of one memory given in turn t, or None when it is not judged."""
        path = address_path(address, orhome)
        if not (t and t["groups"]) or idents is None and not os.path.exists(path):
            return None
        return used_signal(dict(at=t["at"], prompt=t["ask"]), s, path, address, idents)

    def prompted(e):
        """The session and the turn that the line's prompt id opened, each None when there is none."""
        s = by_sid.get(e.get("session"))
        pid = e.get("prompt_id")
        return s, next((t for t in s["turns"] if t["prompt_id"] == pid), None) if s and pid else None

    count = lambda values: dict(sorted(Counter(values).items()))
    total = lambda lines, key: sum(e.get(key) or 0 for e in lines)
    model_of = lambda t: next((g["model"] for g in t["groups"] if g["model"] and g["model"] != "<synthetic>"), None)
    local = lambda t: datetime.fromtimestamp(t["start"].timestamp()).date().isoformat()
    # not sum(): from Python 3.12 it rounds floats unlike the binary's plain addition
    cost = lambda lines: reduce(add, (e.get("cost") or 0.0 for e in lines), 0.0)
    last = None
    for day, by in sorted(days.items()):
        seen = []
        for e in by["update"]:
            seen += [e.get("from")] if e.get("step") == "binary" else []
            seen += [e.get("to")] if e.get("step") == "plugin" or e.get("result") == "updated" else []
        versions = list(dict.fromkeys(seen)) or ([last] if last else [])
        last = seen[-1] if seen else last
        rec, ex = by["recall"], by["extract"] + by["import"] + by["waiting_rules"]
        used, picked, verdicts, late, cached = Counter(), Counter(), Counter(), Counter(), Counter()
        push_used = defaultdict(Counter)
        typed, typed_used, typed_picked, typed_push = Counter(), Counter(), Counter(), defaultdict(Counter)
        models = defaultdict(lambda: dict(sessions=set(), injections=0, used=Counter()))
        gate = [(e, a) for e in rec for a in e.get("injected") or [] if a in {c["address"] for c in e.get("candidates") or []}]
        for e, a in gate:
            s = by_sid.get(e.get("session"))
            t = turn_of(e, s["turns"], queued=s["queued"]) if s else None
            v = signal(s, t, e["identifiers"].get(a, []) if "identifiers" in e else None, a)
            used["judged"] += v is not None
            used["yes"] += bool(v)
            if t and typed_by_person(t):
                typed["injections"] += 1
                typed_used["judged"] += v is not None
                typed_used["yes"] += bool(v)
            if t and t["groups"] and model_of(t):
                m = models[model_of(t)]
                m["injections"] += 1
                m["used"]["judged"] += v is not None
                m["used"]["yes"] += bool(v)
        sids = {e["session"] for lines in by.values() for e in lines if e.get("session")}
        for t, sid in ((t, sid) for sid in sids & set(by_sid) for t in by_sid[sid]["turns"] if local(t) == day):
            for u in (g["usage"] for g in t["groups"]):
                hit = u.get("cache_read_input_tokens") or 0
                cached["read"] += hit
                cached["total"] += (u.get("input_tokens") or 0) + (u.get("cache_creation_input_tokens") or 0) + hit
            if model_of(t):
                models[model_of(t)]["sessions"].add(sid)
            typed["prompts"] += typed_by_person(t)
        for e in by["deliver"]:
            s, t = prompted(e)
            v = signal(s, t, picks.get((e.get("prompt_id"), e.get("memory")), {}).get("identifiers"), e.get("memory") or "")
            picked["judged"] += v is not None
            picked["yes"] += bool(v)
            if t and typed_by_person(t):
                typed["picks_delivered"] += 1
                typed_picked["judged"] += v is not None
                typed_picked["yes"] += bool(v)
        for e in by["pushed"]:
            s = by_sid.get(e.get("session"))
            r = next((r for r in recalls[e.get("session")] if r.get("started_at", 0) <= e["at"] <= r.get("ended_at", 0)), None)
            t = turn_of(r, s["turns"], queued=s["queued"]) if s and r else None
            push = dict(branch=e["branch"], aliases=set(e["aliases"])) if "branch" in e else record_of(e.get("address") or "", orhome)
            if not (t and push):
                continue
            if e.get("how") not in ("sibling", "file"):
                verdicts[verdict(s, push)] += 1
            push["turn"] = s["turns"].index(t)
            if e.get("how") != "compact":
                late["judged"] += 1
                late["late"] += is_late(s, push)
            v = signal(s, t, e["identifiers"], e.get("address") or "") if "identifiers" in e else None
            if v is not None:
                for routes in [push_used] + [typed_push] * typed_by_person(t):
                    routes[e.get("how") or ""].update(judged=1, yes=int(v))
        hot = Counter()
        for e in by["hot"]:
            s = by_sid.get(e.get("session"))
            end = min((c for c in cleared[e.get("session")] if c > e["at"]), default=None)
            start_ms = lambda t: t["start"].timestamp() * 1000
            turns = [t for t in (s["turns"] if s else []) if t["groups"] and e["at"] < start_ms(t) and (end is None or start_ms(t) < end)]
            hot_verdicts = [signal(s, t, e.get("identifiers"), e.get("memory") or "") for t in turns]
            hot["judged"] += any(v is not None for v in hot_verdicts)
            hot["yes"] += any(hot_verdicts)
        grep = Counter()
        for e in by["grep_match"]:
            s, t = prompted(e)
            for a in e.get("memories") or []:
                # only what the search did not hold; a line of an older version names no such list
                v = signal(s, t, (e.get("unsearched") or {}).get(a, []), a)
                grep.update(delivered=1, judged=v is not None, yes=bool(v))
        hooks = [e["ended_at"] - e["started_at"] for e in rec if "started_at" in e and "ended_at" in e]
        print(json.dumps(dict(
            day=day, versions=versions, sessions=len({e["session"] for lines in by.values() for e in lines if e.get("session") and e.get("event") != "hot"}),
            prompts=len(rec), searched=sum("candidates" in e for e in rec),
            prompt_skips=count(e.get("reason", "").replace("-", "_") for e in by["skipped"]), injections=len(gate),
            identifier_rule=sum(v == "identifier" for e in rec for v in (e.get("via") or {}).values()),
            echoes=sum(len(e.get("echoes") or []) for e in rec), used_signal=dict(yes=used["yes"], judged=used["judged"]),
            hook_ms=dict(median=pct(hooks, 0.5), p95=pct(hooks, 0.95)),
            index_size=next((e["index_size"] for e in reversed(rec) if "index_size" in e), 0),
            pick_jobs=len(by["pick"]), picks=sum(bool(e.get("memory")) for e in by["pick"]),
            pick_skips=count(e["skip"] for e in by["pick"] if e.get("skip")), picks_delivered=len(by["deliver"]),
            pick_drops=count(e.get("reason") for e in by["pick_drop"]), picks_used=dict(yes=picked["yes"], judged=picked["judged"]),
            pick_cost=cost(by["pick"]), pick_ms=pct([e["ms"] for e in by["pick"] if "ms" in e], 0.5),
            pushes=count(e.get("how") for e in by["pushed"]),
            right_pushes=dict(right=verdicts["right"], wrong=verdicts["wrong"], unjudged=verdicts["unjudged"]),
            late_pushes=dict(late=late["late"], judged=late["judged"]),
            push_used={how: dict(yes=c["yes"], judged=c["judged"]) for how, c in sorted(push_used.items())},
            extraction_runs=sum("to" in e for e in ex),
            facts=dict(new=total(ex, "new"), replaced=total(ex, "replaced"), reconciled=total(ex, "reconciled"),
                       skipped=total(ex, "skipped"),
                       dropped=sum(sum((e.get("dropped") or {}).values()) for e in ex)),
            suggestions=total(ex, "suggestions"), strikes=sum("strike" in e for e in ex),
            failed_sessions=sum(bool(e.get("failed")) for e in ex), stops=sum("stop" in e for e in ex),
            extraction_cost=cost(ex), extraction_ms=pct([e["ms"] for e in ex if "ms" in e], 0.5),
            redactions=len(by["redacted"]), own_tool_calls=count(e.get("tool") for e in by["mcp"]),
            update_check=count("%s_%s" % (e.get("step"), e.get("result")) for e in by["update"]), errors=len(by["error"]),
            added_tokens=dict(injections=total(rec, "chars") // 4, picks=total(by["deliver"], "chars") // 4,
                              pushes=total(by["pushed"], "chars") // 4, hot=total(by["hot"], "chars") // 4),
            cached_input=dict(read=cached["read"], total=cached["total"]),
            models={m: dict(sessions=len(c["sessions"]), injections=c["injections"],
                            used_signal=dict(yes=c["used"]["yes"], judged=c["used"]["judged"])) for m, c in sorted(models.items())},
            hot_delivered=len(by["hot"]), hot_used=dict(yes=hot["yes"], judged=hot["judged"]),
            grep_delivered=grep["delivered"], grep_used=dict(yes=grep["yes"], judged=grep["judged"]),
            # OpenCode does not say how many tokens a call used
            model_tokens={k: dict(runs=sum((e.get("tokens_in") or 0) + (e.get("tokens_out") or 0) > 0 or e.get("provider") == "opencode" for e in lines),
                                  input=total(lines, "tokens_in"), output=total(lines, "tokens_out"))
                          for k, lines in (("picks", by["pick"]), ("extraction", ex + by["habit_check"]))},
            typed=dict(prompts=typed["prompts"], injections=typed["injections"],
                       used_signal=dict(yes=typed_used["yes"], judged=typed_used["judged"]),
                       picks_delivered=typed["picks_delivered"],
                       picks_used=dict(yes=typed_picked["yes"], judged=typed_picked["judged"]),
                       push_used={how: dict(yes=c["yes"], judged=c["judged"]) for how, c in sorted(typed_push.items())})),
            separators=(",", ":")))


def freeze(now=None):
    now = now or datetime.now(timezone.utc)
    os.makedirs(EVAL, exist_ok=True)
    sessions, _ = load()
    cases_path, pairs_path = os.path.join(EVAL, "cases.jsonl"), os.path.join(EVAL, "pairs.jsonl")
    if os.path.exists(cases_path):
        print("cases.jsonl is frozen: %d cases" % len(read(cases_path)))
    else:
        known = {}
        for s in sessions:
            repo = identity(s["cwd"])[1]
            if repo:
                known.setdefault(s["repo"], repo)
        cases = [seed_case(x, known) for x in read(os.path.join(EVAL, "appendix-a.jsonl"))]
        taken = {(c["session"], c["at"]) for c in cases}
        pool = [(s["repo"], s, t) for s in sessions for t in s["real"]
                if t["groups"] and searchable(t["ask"]) and (s["sid"], t["at"]) not in taken]
        drawn = sorted(draw(pool, CASES - len(cases), random.Random()), key=lambda x: x[2]["start"])
        cases += [case("D%03d" % i, s, t, known) for i, (_, s, t) in enumerate(drawn, 1)]
        with open(cases_path, "w") as fh:
            fh.writelines(json.dumps(c) + "\n" for c in cases)
        print("cases.jsonl: %d cases, %d from appendix-a.jsonl and %d drawn from %d eligible prompts"
              % (len(cases), len(taken), len(drawn), len(pool)))
    old = read(pairs_path) if os.path.exists(pairs_path) else []
    by_sid = {s["sid"]: s for s in sessions}
    done = {p["new"] for p in old if still_a_pair(p, by_sid)}
    found = pairs(sessions)
    right = [p for p in found if right_push(*p)]
    fresh = [(S, E, rule) for S, E, rule in right if S["sid"] not in done and now - S["last"] >= QUIET]
    with open(pairs_path, "a") as fh:
        for i, (S, E, rule) in enumerate(fresh, len(old) + 1):
            fs = final_state(E, S["first"])
            fh.write(json.dumps(dict(id="P%03d" % i, earlier=E["sid"], new=S["sid"], rule=rule,
                                     final_state={c: sorted(v) for c, v in fs.items()})) + "\n")
    rules = Counter(rule for _, _, rule in found)
    active = sum(1 for S, _, _ in right if S["sid"] not in done and now - S["last"] < QUIET)
    print("pairs.jsonl: %d task-key pairs within 7 days (branch %d, alias %d, both %d), %d right pushes; "
          "%d added, %d wait for their new session to go quiet, %d in all"
          % (len(found), rules["branch"], rules["alias"], rules["both"], len(right), len(fresh), active,
             len(old) + len(fresh)))


def freeze_set(out, since, until):
    """Ticket 06: every searched real prompt of the live recall log from `since` to `until` (ISO times) as a case set
    in `out`. A case keeps one frozen copy of what its replay reads (replay_cases with `frozen`): its memories
    (memories_at) and the documents it names as files in `blobs/` by hash, a built-in's mtime beside it; its
    session's transcript up to the prompt; and the session's ledger and pick calls as they stood. It also keeps what
    live showed, and its turn's first tool call."""
    orhome = os.path.dirname(EVAL)
    if os.path.exists(os.path.join(out, "cases.jsonl")):
        sys.exit("%s is frozen" % out)
    lo, hi = ts_of(since).timestamp() * 1000, ts_of(until).timestamp() * 1000
    events = [e for e in live_log(orhome)[0] if e.get("at", 0) <= hi]
    by_session = defaultdict(list)
    for e in events:
        by_session[e.get("session")].append(e)
    paths = {os.path.basename(p)[:-6]: p for p in glob.glob(os.path.join(PROJECTS, "*", "*.jsonl"))}
    scanned, found, taken, unjoined = {}, [], set(), 0
    searched = [e for e in events if e.get("event") == "recall" and "terms" in e and e["at"] >= lo]
    for e in searched:
        sid = e["session"]
        if sid not in scanned:
            scanned[sid] = scan(paths[sid]) if sid in paths else None
        t = turn_of(e, scanned[sid]["turns"], queued=scanned[sid]["queued"]) if scanned[sid] else None
        if not (t and t["real"]):
            unjoined += 1
        elif (sid, t["line"]) not in taken:
            taken.add((sid, t["line"]))
            found.append((e, scanned[sid], t))
    known = {}
    for s in scanned.values():
        repo = s and identity(s["cwd"])[1]
        if repo:
            known.setdefault(repo_of(s["cwd"]), repo)
    cases = [case("C%03d" % i, s, t, known) for i, (_, s, t) in enumerate(found, 1)]
    mains = mains_of(cases)
    os.makedirs(os.path.join(out, "blobs"), exist_ok=True)
    os.makedirs(os.path.join(out, "transcripts"), exist_ok=True)

    def blob(path):
        h = blob_hash(path)
        if not os.path.exists(os.path.join(out, "blobs", h)):
            shutil.copyfile(path, os.path.join(out, "blobs", h))
        return h

    upto, missing = {}, 0
    for c, (e, s, t) in zip(cases, found):
        at, sid = ts_of(c["at"]), c["session"]
        c["main"] = mains.get(c["id"])
        c["memories"] = {a: [blob(f), os.stat(f).st_mtime] for a, f in memories_at(c, c["main"], at, orhome).items()}
        docs = named_docs(c["prompt"], c["folder"])
        c["docs"] = [[typed, kind, blob(path)] for typed, kind, path in docs
                     if os.path.isfile(path) and os.path.getsize(path) <= MAX_DOC_BYTES]
        missing += len(docs) - len(c["docs"])
        c["transcript"], c["lines"] = "transcripts/%s.jsonl" % sid, t["line"]
        upto[sid] = max(upto.get(sid, 0), t["line"])
        c["earlier"] = [x["ask"] for x in s["turns"] if x["real"] and x["at"] < c["at"]][-2:]
        c["first_tool_ms"] = tool_ms(c, {sid: s})
        cut = max((x.timestamp() * 1000 for x in s["compacts"] if x < t["start"]), default=0)
        mine = [x for x in by_session[sid] if x["at"] < e["started_at"]]
        ledger = []
        for x in mine:
            shown = x.get("injected") or [] if x["event"] == "recall" else [x.get("memory")] if x["event"] == "deliver" else []
            ledger += [a for a in shown if a and a not in ledger and x["at"] >= cut]
        calls = sum(1 for x in mine if x["event"] == "pick" and x["at"] - x.get("ms", 0) < e["started_at"]
                    and x.get("skip") not in ("too_big", "no_memories", "cap", "running"))
        c["state"] = dict(ledger=ledger, picks=calls)
        gap = lambda x: abs(x["at"] - x.get("ms", 0) - e["started_at"])
        pick = min((x for x in by_session[sid] if x["event"] == "pick" and gap(x) < 2000), key=gap, default=None)
        deliver = pick and next((x for x in by_session[sid] if x["event"] == "deliver" and x["prompt_id"] == pick["prompt_id"]
                                 and x.get("memory") == pick.get("memory")), None)
        c["live"] = dict(gate=[a for a in e["injected"] if a in (e.get("via") or {})], pick=pick and pick.get("memory"),
                         pick_skip=pick and pick.get("skip"), delivered=deliver and deliver.get("memory"))
    for sid, n in upto.items():
        copy_turns(dict(path=paths[sid]), dict(copy=os.path.join(out, "transcripts", sid + ".jsonl"), pos=0, done=0), n, [])
    with open(os.path.join(out, "cases.jsonl"), "w") as fh:
        fh.writelines(json.dumps(c) + "\n" for c in cases)
    print("%s: %d cases from %d searched prompts in the recall log (%d join no real turn, %d repeat a turn); %d blobs, "
          "%d transcripts; named documents not on disk: %d" % (
              out, len(cases), len(searched), unjoined, len(searched) - unjoined - len(found),
              len(os.listdir(os.path.join(out, "blobs"))), len(upto), missing))


def report_set(folder, binary=BINARY, label_fn=None, picks=False, now=None):
    """Ticket 06's reference run on a frozen case set (freeze_set): every case replayed from its copies, each
    candidate and pick labeled once by case, address and text hash in the set's labels.jsonl, and the run's report.md
    and results.jsonl under the set's runs/."""
    now = now or datetime.now(timezone.utc)
    cases = read(os.path.join(folder, "cases.jsonl"))
    results = replay_cases(binary, cases, {c["id"]: c["main"] for c in cases}, real_provider() if picks else None, folder)
    by_sid = {sid: scan(os.path.join(folder, "transcripts", sid + ".jsonl")) for sid in {c["session"] for c in cases}}
    labels = label_candidates(cases, results, by_sid, label_fn, os.path.join(folder, "labels.jsonl"))
    off = gate_metrics(cases, results, labels)
    skips = Counter(r["skipped"] for r in results if r["skipped"])
    jobs = [(c, r) for c, r in zip(cases, results) if r.get("pick")]
    named = [d for c in cases for d in c["docs"]]
    lines = [
        "# Case set report, %s" % now.strftime("%Y-%m-%d %H:%M UTC"),
        "",
        "`%s` (%d cases) replayed from its frozen copies through `%s`, picks %s." % (
            folder, len(cases), binary, "on" if picks else "off"),
        "",
        "- Skipped by the binary: %s." % (", ".join("%s %d" % kv for kv in sorted(skips.items())) or "none"),
        "- Against live: gate injections the same in %d of %d cases (live %d, replay %d); picked memory the same in %d "
        "of %d jobs. Named documents: %d frozen, %d read from today's file by an absolute path, %d of them changed." % (
            sum(sorted(r["injected"]) == sorted(c["live"]["gate"]) for c, r in zip(cases, results)), len(cases),
            sum(len(c["live"]["gate"]) for c in cases), off["injections"],
            sum(r["pick"].get("memory") == c["live"]["pick"] for c, r in jobs), len(jobs), len(named),
            sum(1 for d in named if d[1] == "abs"), sum(r.get("drift", 0) for r in results)),
        "",
        "At the binary's gate, injections %d on %d cases: useful %d, precision %s, unlabeled %d." % (
            off["injections"], off["cases"], off["useful"], rate(off["useful"], off["injections"]), off["unlabeled"]),
        "",
    ] + (pick_lines(cases, results, labels) if picks else [])
    out = os.path.join(folder, "runs", now.strftime("%Y-%m-%dT%H%M%SZ"))
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "report.md"), "w") as fh:
        fh.write("\n".join(lines) + "\n")
    with open(os.path.join(out, "results.jsonl"), "w") as fh:
        fh.writelines(json.dumps(r) + "\n" for r in results)
    print("\n".join(lines) + "\n\nwritten to %s/report.md" % out)


def wilson(k, n, z=1.96):
    if not n:
        return 0.0, 0.0
    p, d = k / n, 1 + z * z / n
    mid = (p + z * z / (2 * n)) / d
    half = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / d
    return mid - half, mid + half


def rate(k, n):
    lo, hi = wilson(k, n)
    return "%.0f%% (%d/%d, %.0f–%.0f%%)" % (100.0 * k / n, k, n, max(0.0, 100 * lo), 100 * hi) if n else "n/a"


def report(now=None, binary=BINARY, label_fn=None, gate=None, dedupe_fn=None, picks=False):
    """`label_fn(case, candidates, memories, earlier_prompts)` returns label rows (judge.label_case); None labels
    nothing new. `gate` is binary_gate()'s (threshold, minimum index size), printed beside the binary's results; the
    sweep keeps its minimum. `dedupe_fn` checks written facts (judge.dedupe_check); None checks nothing new. `picks`
    runs the pick job too."""
    now = now or datetime.now(timezone.utc)
    earlier = sorted(d for d in glob.glob(os.path.join(EVAL, "runs", "*")) if os.path.isdir(d))
    since = datetime.strptime(os.path.basename(earlier[-1]), "%Y-%m-%dT%H%M%SZ").replace(tzinfo=timezone.utc) if earlier else None
    cases = read(os.path.join(EVAL, "cases.jsonl"))
    rows = read(os.path.join(EVAL, "pairs.jsonl"))
    sessions, recalled = load()
    by_sid = {s["sid"]: s for s in sessions}
    ran = os.path.exists(binary)
    provider = real_provider() if picks and ran else None
    pushes, timings, events, snaps = replay(binary, sessions, [(p["earlier"], p["new"]) for p in rows], picks) if ran else ({}, [], [], {})
    results = replay_cases(binary, cases, mains_of(cases), provider) if ran else []
    hits = defaultdict(lambda: [0] * 6)
    measured, skipped, pushed_at = Counter(), Counter(), Counter()
    unknown = crossed = 0
    ident = {s["sid"]: identity(s["cwd"])[1] for s in sessions}
    across = {p["id"] for p in rows if ident.get(p["new"]) and ident.get(p["earlier"])
              and ident[p["new"]] != ident[p["earlier"]]}
    for p in rows:
        S, E = by_sid.get(p["new"]), by_sid.get(p["earlier"])
        n = sum(map(len, p["final_state"].values()))
        if not still_a_pair(p, by_sid):
            skipped["that fail the pair rule as corrected in build step 2"] += 1
        elif not n:
            skipped["with no final-state identifiers"] += 1
        elif S is None or S["instructions"] is None:
            skipped["whose new session's transcript is gone" if S is None else
                    "whose new session has no start `instructions` attachment"] += 1
            unknown += n
        else:
            measured[p["rule"]] += 1
            crossed += p["id"] in across
            folders = [S["cwd"]] + ([E["cwd"]] if E else [])
            roots = {git_dirs(f)[0] or f for f in folders}
            loaded = mine(S["instructions"], *folders)
            typed = mine("\n".join(t["ask"] for t in S["real"][:3]), *folders)
            got = [x for x in pushes.get(S["sid"], []) if x["prompt"] <= 3]
            pushed_at[got[0]["prompt"] if got else "never"] += 1
            carried = found_in("\n".join(x["text"] for x in got), roots, folders)
            left = found_in(snaps.get(S["sid"], ""), roots, folders)
            for cls, ids in p["final_state"].items():
                for i in ids:
                    c, b = present(cls, i, carried), present(cls, i, loaded)
                    for key in (cls, "all", p["rule"]) + (("across",) if p["id"] in across else ()):
                        for k, v in enumerate((b, present(cls, i, typed), 1, c, c or b, present(cls, i, left))):
                            hits[key][k] += v
    level1 = [(by_sid[sid], x) for sid, xs in pushes.items() for x in xs]
    judged = [(s, x) for s, x in level1 if x.get("how") not in ("sibling", "file")]
    right = sum(push_is_right(s, x) for s, x in judged)
    how = Counter(e.get("how") for e in events if e.get("event") == "pushed")
    verdicts = defaultdict(Counter)
    for s, x in level1:
        verdicts[x.get("how")][verdict(s, x)] += 1
    timed = [(s, x) for s, x in level1 if x.get("how") != "compact"]
    late = sum(is_late(s, x) for s, x in timed)
    live, since_ms = live_routes()
    errors = Counter(e.get("error", "")[:60] for e in events if e.get("event") == "error")
    drawn = [c for c in cases if c["id"].startswith("D")]
    named = sum(1 for c in drawn if any(mine(c["prompt"], c["folder"]).values()))
    slash = sum(1 for c in drawn if c["prompt"].startswith("/"))
    kept = Counter(p["rule"] for p in rows)
    locks = glob.glob(os.path.join(PROJECTS, "*", "memory", ".consolidate-lock"))
    indexes = []
    for path in glob.glob(os.path.join(PROJECTS, "*", "memory", "MEMORY.md")):
        with open(path, encoding="utf-8", errors="replace") as fh:
            indexes.append((os.path.getsize(path), sum(1 for _ in fh)))
    index_bytes, index_lines = max(indexes, default=(0, 0))
    labels = dict(tickets="tickets", prs="PR numbers", commits="commits", paths="paths", all="all")
    col = lambda k, i: rate(hits[k][i], hits[k][2]) if ran or i < 2 else "not replayed"
    lines = [
        "# Eval report, %s" % now.strftime("%Y-%m-%d %H:%M UTC"),
        "",
        "Monot %s, beside the baseline: Claude Code's built-in memory alone."
        % ("replayed from `%s`" % os.path.relpath(binary) if ran else "not replayed (no binary at `%s`; run `cargo build --release`)" % binary),
        "",
        "## Eval set",
        "",
        "- `cases.jsonl`: %d cases, %d from spec Appendix A and %d drawn. Of the drawn: %s name an identifier, "
        "%s are slash commands, from %d repos." % (len(cases), len(cases) - len(drawn), len(drawn), rate(named, len(drawn)),
                                                   rate(slash, len(drawn)), len({c["repo"] for c in drawn} - {None})),
        "- `pairs.jsonl`: %d handoff pairs, right pushes only: branch %d, alias %d, both %d."
        % (len(rows), kept["branch"], kept["alias"], kept["both"]),
        "",
        "## Carry-over",
        "",
        "Final-state identifiers that reach the new session by its third real prompt. Carried: in the handoff record "
        "Monot pushed. Built-in: already in the start `instructions` attachment (the `MEMORY.md` and CLAUDE.md "
        "files Claude Code loaded), the baseline. Retyped: in the user's own first 3 real prompts. Goal: carried 80%% "
        "or more. Measured over %d pairs. Not measured: %s. Each rate shows its count and a 95%% Wilson interval."
        % (sum(measured.values()), ", ".join("%d %s" % (n, why) for why, n in skipped.items()) or "none"),
        "",
        "Counting the pairs without a start attachment as 0%%, the baseline's lower bound is %s."
        % rate(hits["all"][0], hits["all"][2] + unknown),
        "",
        "| Class | Carried by the record | Built-in | Either one | Retyped |",
        "|---|---|---|---|---|",
    ]
    lines += ["| %s | %s | %s | %s | %s |" % (labels[k], col(k, 3), col(k, 0), col(k, 4), col(k, 1))
              for k in CLASSES + ("all",)]
    lines += ["", "| Pair rule | Pairs | Carried by the record | Built-in | Either one | Retyped |", "|---|---|---|---|---|---|"]
    lines += ["| %s | %d | %s | %s | %s | %s |" % (k, measured[k], col(k, 3), col(k, 0), col(k, 4), col(k, 1))
              for k in ("branch", "alias", "both")]
    if ran:
        m = sum(measured.values())
        lines += [
            "",
            "- The record the earlier session left, read when the new session started (the writer alone, before the "
            "push rule): %s." % col("all", 5),
            "- Pairs whose new session got a push by its third real prompt: %s; first push at prompt 1: %d, 2: %d, "
            "3: %d." % (rate(m - pushed_at["never"], m), pushed_at[1], pushed_at[2], pushed_at[3]),
            "- Handoff pairs whose two sessions have different repo identities: %d, %d of them measured. Carried by the "
            "record: %s." % (len(across), crossed, col("across", 3)),
            "",
            "## Level 1: the handoff push",
            "",
            "Every session replayed: %d pushes in %d sessions of %d. Right, by ticket 13's test (the session shares an "
            "alias with the record, or does 2 or more real turns on its branch): %s. The test cannot judge the %d sibling "
            "and file pushes, so it leaves them out. Prototype baseline: "
            "106 of 111."
            % (len(level1), len(pushes), len(sessions), rate(right, len(judged)), len(level1) - len(judged)),
            "",
            "- By route: %s." % (", ".join("%s %d" % kv for kv in sorted(how.items())) or "none"),
            "- Right by route: %s." % ("; ".join(
                "%s %d not judged" % (k, sum(v.values())) if k in ("sibling", "file") else
                "%s %d right, %d wrong, %d unjudged" % (k, v["right"], v["wrong"], v["unjudged"])
                for k, v in sorted(verdicts.items())) or "none"),
            "- Late pushes, after a turn on the push's branch edited a file or ran `git commit`: %s. Edits by a subagent "
            "or by other Bash commands are not seen, so this is a lower bound. Compact pushes are not counted." % rate(late, len(timed)),
            "- Live pushes by route, in the recall log%s: %s." % (
                " since " + when(since_ms) if since_ms else "", ", ".join("%s %d" % kv for kv in sorted(live.items())) or "none"),
            "- At real prompt 1: %d, 2: %d, 3: %d, later: %d." % tuple(
                sum(1 for _, x in level1 if (x["prompt"] == k if k < 4 else x["prompt"] >= 4)) for k in (1, 2, 3, 4)),
            "- Binary errors in the replay: %s." % (", ".join("%d × %s" % (n, e) for e, n in errors.items()) or "none"),
            "",
            "## Replay latency",
            "",
            "`monot recall` over %d real prompts, process start included%s: p50 %.1f ms, p95 %.1f ms. Replay timings "
            "only; live latency comes from the recall log." % (
                len(timings), ", with picks on: each prompt starts the pick job, against a made-up provider that cannot "
                "answer" if picks else "", pct(timings, 0.5), pct(timings, 0.95)),
        ]
        labels = label_candidates(cases, results, by_sid, label_fn)
        lines += level2_lines(cases, results, labels, by_sid, gate, label_fn, picks)[0]
    lines += extraction_lines(since, dedupe_fn)
    lines += [
        "",
        "## Flags",
        "",
        "- Transcripts with a `relevant_memories` attachment: %d%s. Any means Claude Code's per-turn memory recall ran; "
        "it changes this baseline and reopens ticket 11." % (len(recalled), ": " + ", ".join(recalled) if recalled else
                                                             ", so built-in memory injects nothing per prompt and the "
                                                             "level-2 baseline is 0 injections at 0 ms"),
        "- Memory directories with a `.consolidate-lock`: %d%s. Any means auto-dream rewrote memory files; it reopens "
        "ticket 11." % (len(locks), ": " + ", ".join(os.path.dirname(x) for x in locks) if locks else ""),
        "- Largest of %d `MEMORY.md` files: %d bytes, %d lines. Claude Code loads 25,000 bytes or 200 lines at session "
        "start; past either cap the rest is left out, and this baseline drops." % (len(indexes), index_bytes, index_lines),
    ]
    out = os.path.join(EVAL, "runs", now.strftime("%Y-%m-%dT%H%M%SZ"))
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "report.md"), "w") as fh:
        fh.write("\n".join(lines) + "\n")
    if ran:
        with open(os.path.join(out, "results.jsonl"), "w") as fh:
            fh.writelines(json.dumps(r) + "\n" for r in results)
    print("\n".join(lines) + "\n\nwritten to %s/report.md" % out)


def load_case(folder):
    """A frozen replay case's `case.json` (spec 3.12), checked before any run spends on the provider. `runs` defaults
    to spec 4.3's: 3 for a case that calls the provider, else 1."""
    with open(os.path.join(folder, "case.json")) as fh:
        c = json.load(fh)
    steps = dict(extract=(), capture=("session", "bytes", "branch"))
    kinds = dict(memories=(), log=("event", "field"), cursor=("session",), parity=("field",), record=("branch", "section"))
    for step in c["steps"]:
        if step.get("run") not in steps:
            sys.exit("%s: unknown step %r" % (folder, step.get("run")))
        if any(k not in step for k in steps[step["run"]]):
            sys.exit("%s: a %s step needs %s" % (folder, step["run"], ", ".join(steps[step["run"]])))
    for q in c["questions"]:
        for check in q["checks"]:
            kind = check.get("kind", "memories")
            if kind not in kinds:
                sys.exit("%s: question %r has an unknown check kind %r" % (folder, q["name"], kind))
            need = list(kinds[kind]) + ([] if kind in ("memories", "parity") or {"equals", "at_least", "starts"} & set(check)
                                        else ["equals, at_least or starts"])
            if any(k not in check for k in need):
                sys.exit("%s: question %r has a %s check that needs %s" % (folder, q["name"], kind, "; ".join(need)))
            if check.get("want", "some") not in ("some", "none", "all"):
                sys.exit("%s: question %r wants %r, not some, none or all" % (folder, q["name"], check.get("want")))
    c.setdefault("runs", 3 if c.get("provider") else 1)
    if type(c["runs"]) is not int or c["runs"] < 1:
        sys.exit("%s: runs must be a whole number of 1 or more, not %r" % (folder, c["runs"]))
    return c


def shares(names, outcomes):
    """One line per question: the runs it passed of the runs made. `outcomes` holds one list of booleans per run."""
    return ["%d. %s: %d/%d" % (i, name, sum(run[i - 1] for run in outcomes), len(outcomes))
            for i, name in enumerate(names, 1)]


def section(path, heading):
    """One section of a handoff record as `Record::parse` in src/record.rs reads it, or None."""
    try:
        with open(path) as fh:
            text = fh.read()
    except OSError:
        return None
    m = re.search(r"^## %s\n(.*?)(?=^## |\Z)" % re.escape(heading), text.partition("\n---\n")[2] or text, re.M | re.S)
    return m.group(1).strip() if m else None


def holds(value, check):
    if "starts" in check:
        return value is not None and value.startswith(check["starts"])
    if "at_least" in check:
        return value is not None and value >= check["at_least"]
    return value == check["equals"]


def live_memories(home, repo):
    """Spec 4.2's live memories of a scratch home: the files at the top of the repo's folder under `repos/`, of
    `global/` and of the built-in folder, with no `expires` or one after today, as `drop_reason` in src/main.rs."""
    orhome, today = os.path.join(home, ".monot"), datetime.now(timezone.utc).date().isoformat()
    files = (sorted(glob.glob(os.path.join(orhome, "repos", repo, "*.md"))) + sorted(glob.glob(os.path.join(orhome, "global", "*.md")))
             + sorted(glob.glob(os.path.join(home, ".claude", "projects", "*", "memory", "*.md"))))
    return [f for f in files if os.path.basename(f) not in ("MEMORY.md", "claude-md-suggestions.md")
            and (front(f, "expires") or "9999-12-31") > today]


def judge_check(check, c, home, binary, env, says, yes=0.7):
    """One check of a pass question on a run's scratch home: whether it holds, and what it saw. A memories check holds
    when `want` some, none or all files that match `grep` say yes: by `says` to `jev` at `yes` or more, else always."""
    orhome = env["MONOT_HOME"]
    kind = check.get("kind", "memories")
    if kind == "record":
        value = section(os.path.join(orhome, "repos", c["repo"], "handoffs", check["branch"].replace("/", "--") + ".md"),
                        check["section"])
        return holds(value, check), value
    if kind == "log":
        value = sum(e.get(check["field"]) or 0 for e in logged(orhome) if e.get("event") == check["event"])
        return holds(value, check), value
    if kind == "cursor":
        try:
            with open(os.path.join(orhome, "extract", check["session"] + ".json")) as fh:
                value = json.load(fh)["cursor"]
        except (OSError, ValueError, KeyError):
            value = None
        return holds(value, check), value
    if kind == "parity":
        shutil.rmtree(os.path.join(orhome, "stats"), ignore_errors=True)
        subprocess.run([binary, "stats", "--job"], env=env, capture_output=True)
        rows = os.path.join(orhome, "stats", "daily.jsonl")
        ours = subprocess.run([sys.executable, os.path.abspath(__file__), "daily", "--home", orhome], env=env,
                              capture_output=True, text=True).stdout
        total = lambda rows: sum((r.get("facts") or {}).get(check["field"], 0) for r in rows)
        saw = dict(binary=total(read(rows)) if os.path.exists(rows) else None,
                   harness=total(json.loads(l) for l in ours.splitlines() if l.strip()))
        return saw["binary"] == saw["harness"], saw
    if "glob" in check:
        files = sorted(glob.glob(os.path.join(home, check["glob"]), recursive=True))
    elif "recall" in check:
        files = [f for f in dict.fromkeys(scratch_path(a, home) for a in recalled(binary, env, check["recall"]))
                 if os.path.isfile(f)]
    else:
        files = live_memories(home, c["repo"])
    files = [f for f in files if re.search(check.get("grep", ""), read_text(f))]
    probs = says(check["jev"], [memory_text(f) for f in files]) if "jev" in check else [1.0] * len(files)
    hits = sum(p >= yes for p in probs)
    ok = dict(some=hits > 0, none=hits == 0, all=bool(files) and hits == len(files))[check.get("want", "some")]
    return ok, {os.path.relpath(f, home): p for f, p in zip(files, probs)}


def read_text(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return fh.read()


def logged(orhome):
    log = os.path.join(orhome, "log", "monot.jsonl")
    return read(log) if os.path.exists(log) else []


def scratch_path(address, home):
    parts = address.split("/")
    if parts[0] == "builtin" and len(parts) == 3:
        return os.path.join(home, ".claude", "projects", parts[1], "memory", parts[2] + ".md")
    return address_path(address, os.path.join(home, ".monot"))


def recalled(binary, env, queries):
    """Spec 3.12: the addresses `monot mcp` returns for each `{query, k}`, called over stdio as Claude Code calls
    it, read from the server's `mcp` log lines."""
    recalls = lambda: [e for e in logged(env["MONOT_HOME"]) if e.get("event") == "mcp" and e.get("tool") == "recall"]
    before = len(recalls())
    mcp = subprocess.Popen([binary, "mcp"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

    def send(**msg):
        mcp.stdin.write(json.dumps(dict(msg, jsonrpc="2.0")) + "\n")
        mcp.stdin.flush()

    def call(i, method, params):
        send(id=i, method=method, params=params)
        while json.loads(mcp.stdout.readline()).get("id") != i:
            pass

    try:
        call(1, "initialize", dict(protocolVersion="2025-06-18", capabilities={}, clientInfo=dict(name="harness", version="0")))
        send(method="notifications/initialized")
        for i, q in enumerate(queries, 2):
            call(i, "tools/call", dict(name="recall", arguments=q))
    finally:
        mcp.stdin.close()
        mcp.wait(timeout=10)
    lines = recalls()[before:]
    if len(lines) != len(queries):
        raise RuntimeError("%d of %d recall calls logged a result" % (len(lines), len(queries)))
    return [a for e in lines for a in e.get("addresses", [])]


def replay_case(folder, runs=None, binary=BINARY, says=None, dedupe_fn=None):
    """Spec 3.12: a replay case (load_case) `runs` times, each from a fresh copy in a scratch home, then its pass
    questions and rewrite_check rates; each run's home goes in `runs/<UTC time>/<n>/`. Returns the lines it prints."""
    c = load_case(folder)
    runs = runs or c["runs"]
    provider = real_provider() if c.get("provider") else None
    saved = os.path.join(folder, "runs", datetime.now(timezone.utc).strftime("%Y-%m-%dT%H%M%SZ"))
    outcomes, cost, rewrites = [], 0.0, []
    for n in range(1, runs + 1):
        tmp = scratch()
        try:
            home, work = os.path.join(tmp, "home"), os.path.join(tmp, "w")
            orhome = os.path.join(home, ".monot")
            shutil.copytree(os.path.join(folder, "home"), home, copy_function=shutil.copyfile)
            for rel, mtime in c.get("mtimes", {}).items():
                os.utime(os.path.join(home, rel), (mtime, mtime))
            project = os.path.join(home, ".claude", "projects", slug(work))
            os.rename(os.path.join(home, ".claude", "projects", "PROJECT"), project)
            os.makedirs(os.path.join(work, ".git", "refs", "heads"))
            with open(os.path.join(work, ".git", "config"), "w") as fh:
                fh.write('[remote "origin"]\n\turl = https://%s\n' % re.sub(r"^local/", "local.invalid/", c["repo"]))
            checkout(work, c["branch"])
            for path in glob.glob(os.path.join(orhome, "extract", "*.json")):
                with open(path) as fh:
                    entry = json.load(fh)
                entry.update(transcript=os.path.join(project, os.path.basename(entry["transcript"])), main=work)
                with open(path, "w") as fh:
                    json.dump(entry, fh)
            if provider is not None:
                pick_home(orhome, provider)
            env = plan_env(dict(HOME=home, MONOT_HOME=orhome, CLAUDE_CODE_ENTRYPOINT="cli", CLAUDE_PROJECT_DIR=work,
                                PATH="/usr/bin:/bin", MONOT_POLL="0"), provider)
            env["MONOT_REPLAY_TRANSCRIPT"] = "1"
            for step in c["steps"]:
                if step["run"] == "extract":
                    subprocess.run([binary, "extract", "--job"], env=env, capture_output=True)
                    continue
                copy = os.path.join(project, step["session"] + ".jsonl")
                with open(os.path.join(folder, "home", ".claude", "projects", "PROJECT", step["session"] + ".jsonl"),
                          "rb") as src, open(copy, "wb") as dst:
                    dst.write(src.read(step["bytes"]))
                checkout(work, step["branch"])
                subprocess.run([binary, "capture", "--job"], env=env, capture_output=True, input=json.dumps(dict(
                    session_id=step["session"], cwd=work, transcript_path=copy, transcript_len=step["bytes"],
                    hook_event_name="Stop", stop_hook_active=False, last_assistant_message="")).encode())
            seen = [[judge_check(check, c, home, binary, env, says) for check in q["checks"]] for q in c["questions"]]
            outcomes.append([all(ok for ok, _ in checks) for checks in seen])
            events = logged(orhome)
            cost += sum(e.get("cost") or 0 for e in events if e.get("event") == "extract")
            rows = []
            for e, fact in reconciles(events):
                got = dedupe_fn and rewrite_check(e, fact, lambda a: scratch_path(a, home), dedupe_fn)
                rows.append(dict(address=e["address"], copy=e["copy"], fact=fact, **(got or {})))
            rewrites += rows
            shutil.copytree(orhome, os.path.join(saved, str(n)), ignore=shutil.ignore_patterns("index.db*"))
            with open(os.path.join(saved, str(n), "rewrites.json"), "w") as fh:
                json.dump(rows, fh, indent=1)
            with open(os.path.join(saved, str(n), "checks.json"), "w") as fh:
                json.dump([dict(question=q["name"], checks=[dict(ok=ok, saw=saw) for ok, saw in checks])
                           for q, checks in zip(c["questions"], seen)], fh, indent=1)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    lines = ["%s: %d run%s with %s, kept in %s" % (os.path.basename(folder), runs, "" if runs == 1 else "s", binary, saved)]
    checked = [r for r in rewrites if "kept" in r]
    lines += shares([q["name"] for q in c["questions"]], outcomes) + ["Provider cost: $%.2f." % cost]
    lines.append("Reconciles: %d applied over %d run%s, %d checked; supersede 0.7 or more: %s; kept 0.5 or more: %s." % (
        len(rewrites), runs, "" if runs == 1 else "s", len(checked), rate(sum(r["supersede"] >= 0.7 for r in checked), len(checked)),
        rate(sum(r["kept"] >= 0.5 for r in checked), len(checked))))
    print("\n".join(lines))
    return lines


XR_RUNS = ("ref1", "chg1", "ref2", "chg2", "ref3", "chg3")
XR_TRIES = 8
XR_STOPS = 6
XR_STOP_WAIT = 30
XR_LIFE = timedelta(days=14)  # src/index.rs expires_from: a state fact the binary writes expires 14 days on
EXPIRES = re.compile(r"^expires: (\d{4}-\d{2}-\d{2})\n", re.M)


def xr_window(cases):
    """Extraction replay's window: from 7 days before the set's earliest case to its latest case. Refused at 14 days
    or more, because a state fact the binary writes expires 14 days after today and would stay live too long."""
    ats = [ts_of(c["at"]) for c in cases]
    start, end = min(ats) - timedelta(days=7), max(ats)
    if end - start >= XR_LIFE:
        sys.exit("the window from %s to %s is 14 days or more" % (start.isoformat(), end.isoformat()))
    return start, end


def last_turn(path, cut):
    """The last timestamp in the transcript's first `cut` bytes."""
    with open(path, "rb") as fh:
        data = fh.read(cut)
    last = None
    for line in data.split(b"\n"):
        try:
            last = json.loads(line).get("timestamp") or last
        except (ValueError, AttributeError):
            continue
    return ts_of(last)


def xr_plan(live, start, end):
    """Every session with a successful live `extract` run in the window, oldest last turn first: cut at its largest
    `to` there, resumed at its largest `to` before the window (0 without one)."""
    lo, hi = start.timestamp() * 1000, end.timestamp() * 1000
    runs, before = {}, {}
    for e in live_log(live)[0]:
        if e.get("event") == "extract" and e.get("to") and e["at"] <= hi:
            into = runs if e["at"] >= lo else before
            into[e["session"]] = max(into.get(e["session"], 0), e["to"])
    out = []
    for sid, cut in runs.items():
        with open(os.path.join(live, "extract", sid + ".json")) as fh:
            entry = json.load(fh)
        path = entry["transcript"] if os.path.exists(entry["transcript"]) else glob.glob(os.path.join(PROJECTS, "*", sid + ".jsonl"))[0]
        out.append(dict(session=sid, cut=cut, cursor=before.get(sid, 0), path=path, time=last_turn(path, cut),
                        identity=entry["identity"], main=entry["main"]))
    return sorted(out, key=lambda s: s["time"])


def xr_remembers(live, start, end, renamed):
    """The `remember` calls of the window, oldest first: (time, address, live file). An address of a `renamed` identity
    reads its live file under the identity the repo has now."""
    lo, hi = start.timestamp() * 1000, end.timestamp() * 1000
    out = []
    for e in live_log(live)[0]:
        if e.get("event") == "mcp" and e.get("tool") == "remember" and e.get("address") and lo <= e["at"] <= hi:
            ident, name = e["address"].rsplit("/", 1)
            path = address_path("%s/%s" % (renamed.get(ident, ident), name), live)
            if os.path.exists(path):
                out.append((datetime.fromtimestamp(e["at"] / 1000, timezone.utc), e["address"], path))
    return sorted(out)


def fact_time(path):
    """A fact's last change: the time in its `updated`, else in its `source`."""
    return ts_of((front(path, "updated") or front(path, "source")).split()[-1])


def or_facts(orhome):
    return glob.glob(os.path.join(orhome, "repos", "**", "*.md"), recursive=True) + glob.glob(os.path.join(orhome, "global", "*.md"))


def xr_renamed(live, repos):
    """A renamed repo's identities: each identity of `repos`, (identity, main checkout) pairs, with no folder under the
    live store's repos/, mapped to the identity its main checkout has now, when that identity has a folder there."""
    has = lambda i: os.path.isdir(os.path.join(live, "repos", i))
    out = {}
    for ident, main in repos:
        now = ident and main and ident not in out and not has(ident) and identity(main)[1]
        if now and now != ident and has(now):
            out[ident] = now
    return out


def xr_start_store(live, orhome, start, renamed):
    """The live facts as they stood at `start`, copied into `orhome` with their mtime set to their last change; the
    facts of a repo's identity now also go under each of its `renamed` identities, the ones the replay runs with.
    Returns each state fact's copy as (text with its expires line, text without it, the expires date)."""
    olds = defaultdict(list)
    for old, now in renamed.items():
        olds[now].append(old)
    tracked = {}
    for f in or_facts(live):
        rel = os.path.relpath(f, live)
        if {"replaced", "handoffs"} & set(rel.split(os.sep)):
            continue
        version = fact_at(f, start)
        d = fact_date(version)
        if not d or d >= start:
            continue
        repo = os.path.relpath(os.path.dirname(f), os.path.join(live, "repos"))
        for dst in [os.path.join(orhome, rel)] + [os.path.join(orhome, "repos", old, os.path.basename(f)) for old in olds[repo]]:
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copyfile(version, dst)
            at = fact_time(version).timestamp()
            os.utime(dst, (at, at))
            text = read_text(dst)
            m = EXPIRES.search(text)
            if m:
                tracked[dst] = (text, text.replace(m.group(0), "", 1), m.group(1))
    return tracked


def xr_expiry(tracked, at):
    """Dedupe drops a fact whose expires is on or before the binary's today, so a start-store state fact keeps its
    expires line only once the replayed session is at or past that date. A fact the replay rewrote leaves the list."""
    for dst, (full, bare, day) in list(tracked.items()):
        cur = read_text(dst) if os.path.exists(dst) else None
        if cur not in (full, bare):
            del tracked[dst]
            continue
        want = bare if day > at.date().isoformat() else full
        if cur != want:
            with open(dst, "w") as fh:
                fh.write(want)


def xr_branch(path, cut):
    """The `gitBranch` of the last line in the transcript's first `cut` bytes that has one, else ""."""
    with open(path, "rb") as fh:
        data = fh.read(cut)
    branch = ""
    for line in data.split(b"\n"):
        try:
            branch = json.loads(line).get("gitBranch") or branch
        except (ValueError, AttributeError):
            continue
    return branch


def xr_folder(run, main, branch, at):
    """The session's folder as it stood at `at` (issue 51): the last commit before `at` on `branch`, else on the HEAD
    of the main checkout `main`, checked out in a clone that shares `main`'s objects, under `run/folders/<commit>`.
    The caller deletes it after the session's `xr_session`. "" when `main` is gone or has no such commit: the binary
    then skips what needs the folder."""
    if not main or not os.path.isdir(main):
        return ""
    git = lambda *args: subprocess.run(("git",) + args, capture_output=True, text=True)
    refs = (["refs/heads/" + branch] if branch else []) + ["HEAD"]
    commit = next((r.stdout.strip() for r in (git("-C", main, "rev-list", "-1", "--before=" + at.isoformat(), ref, "--")
                                             for ref in refs) if r.returncode == 0 and r.stdout.strip()), "")
    if not commit:
        return ""
    folder = os.path.join(os.path.abspath(run), "folders", commit)
    if not os.path.isdir(folder):
        tmp = folder + ".tmp"
        shutil.rmtree(tmp, ignore_errors=True)
        if git("clone", "-q", "--shared", "--no-checkout", main, tmp).returncode or git("-C", tmp, "checkout", "-q", commit).returncode:
            shutil.rmtree(tmp, ignore_errors=True)
            return ""
        os.rename(tmp, folder)
    return folder


def xr_session(s, copy, orhome, folder, job):
    """Runs `job` (one `extract --job`) on the session's queue entry, with `folder` as its folder, until its cursor
    reaches the cut or the entry fails, at most 8 times. A failed entry is reset once and run again. Returns
    (tries, retried, entry)."""
    path, log = os.path.join(orhome, "extract", s["session"] + ".json"), os.path.join(orhome, "log", "monot.jsonl")
    tries = stops = 0
    for retried in (False, True):
        with open(path, "w") as fh:
            json.dump(dict(transcript=copy, identity=s["identity"], main=s["main"], folder=folder, cursor=s["cursor"],
                           ended=True, strikes=0, failed=False), fh)
        for _ in range(XR_TRIES):
            job()
            tries += 1
            with open(path) as fh:
                entry = json.load(fh)
            if entry["cursor"] >= s["cut"] or entry["failed"]:
                break
            last = read(log)[-1:] if os.path.exists(log) else []
            if last and "stop" in last[0]:
                stops += 1
                if stops >= XR_STOPS:
                    sys.exit("stopped: %s" % last[0]["stop"])
                time.sleep(XR_STOP_WAIT)
        if not entry["failed"]:
            break
    return tries, retried, entry


def xr_rename(orhome, s, renamed):
    """Names each `replaced/` copy not in `renamed` for the latest `updated` or `source` time the session wrote
    (its own time when it wrote none), so fact_at picks versions by session time; the binary names them by today."""
    own = [front(f, k) for f in glob.glob(os.path.join(orhome, "repos", s["identity"], "*.md")) for k in ("updated", "source")]
    own = [ts_of(v.split()[1]) for v in own if v.startswith(s["session"] + " ")]
    stem = max(own, default=s["time"]).strftime("%Y-%m-%dT%H%M%SZ")
    for f in sorted(set(glob.glob(os.path.join(orhome, "repos", "**", "replaced", "*.md"), recursive=True)) - renamed):
        new = "%s.%s.md" % (re.match(r"(.*)\.\d{4}-\d{2}-\d{2}T\d{6}Z\.md$", f).group(1), stem)
        os.rename(f, new)
        renamed.add(new)


def xr_after(orhome, tracked, today):
    """After the last session: each unchanged start-store state fact gets its expires line back, and every other fact
    that expires after `today` expires 14 days after its last change instead, as it would have then."""
    restored = set()
    for dst, (full, bare, _) in tracked.items():
        if os.path.exists(dst) and read_text(dst) in (full, bare):
            with open(dst, "w") as fh:
                fh.write(full)
            restored.add(dst)
    for f in set(or_facts(orhome)) - restored:
        text = read_text(f)
        m = EXPIRES.search(text)
        if m and m.group(1) > today:
            new = text.replace(m.group(0), "expires: %s\n" % (fact_time(f) + XR_LIFE).date().isoformat(), 1)
            with open(f, "w") as fh:
                fh.write(new)


def xr_freeze(run, orhome, folder, labels):
    """The set's cases with its frozen built-in memories and named documents, and Monot's memories as they stood
    at each case in the run's store, in `run/set/`. The set's transcripts and blobs are linked, not copied."""
    fz = os.path.join(run, "set")
    os.makedirs(os.path.join(fz, "blobs"), exist_ok=True)
    for name, src in (("transcripts", os.path.join(folder, "transcripts")), ("labels.jsonl", labels)):
        if not os.path.lexists(os.path.join(fz, name)):
            os.symlink(src, os.path.join(fz, name))

    def link(h):
        if not os.path.lexists(os.path.join(fz, "blobs", h)):
            os.symlink(os.path.join(folder, "blobs", h), os.path.join(fz, "blobs", h))

    cases = read(os.path.join(folder, "cases.jsonl"))
    for c in cases:
        mem = {a: v for a, v in c["memories"].items() if a.startswith("builtin/")}
        for h, _ in mem.values():
            link(h)
        for _, _, h in c["docs"]:
            link(h)
        for a, f in memories_at(c, None, ts_of(c["at"]), orhome).items():
            h = blob_hash(f)
            if not os.path.exists(os.path.join(fz, "blobs", h)):
                shutil.copyfile(f, os.path.join(fz, "blobs", h))
            mem[a] = [h, os.stat(f).st_mtime]
        c["memories"] = mem
    with open(os.path.join(fz, "cases.jsonl"), "w") as fh:
        fh.writelines(json.dumps(c) + "\n" for c in cases)
    return fz


def xr_summary(run, start, remembered):
    """One run's report row: what its replay showed and what its extraction cost and wrote."""
    fz = os.path.join(run, "set")
    cases = read(os.path.join(fz, "cases.jsonl"))
    results = read(os.path.join(sorted(glob.glob(os.path.join(fz, "runs", "*")))[-1], "results.jsonl"))
    labels = load_labels(os.path.join(fz, "labels.jsonl"))
    m, g = gate_metrics(cases, results, labels, picks=True), gate_metrics(cases, results, labels)
    origins = {o: [0, 0] for o in ("builtin", "remember", "start", "extract")}
    for c, r in zip(cases, results):
        for x in [x for x in r["candidates"] if x["address"] in r["injected"]] + r.get("picked", []):
            a = x["address"]
            blob = a in c["memories"] and os.path.join(fz, "blobs", c["memories"][a][0])
            origin = ("builtin" if a.startswith("builtin/") else "remember" if a in remembered
                      else "start" if blob and fact_time(blob) < start else "extract")
            origins[origin][0] += 1
            origins[origin][1] += labels.get((c["id"], a, x["text_hash"])) == "useful"
    log = read(os.path.join(run, "home", ".monot", "log", "monot.jsonl"))
    ex = [e for e in log if e.get("event") == "extract"]
    extract_cost = sum(e.get("cost") or 0 for e in ex)
    pick_cost = sum((r.get("pick") or {}).get("cost") or 0 for r in results)
    return dict(cases=len(cases), shown=m["injections"], useful=m["useful"], unlabeled=m["unlabeled"],
                precision=round(m["useful"] / m["injections"], 3) if m["injections"] else None,
                gate_shown=g["injections"], gate_useful=g["useful"], origins=origins,
                gotcha_shown=m["kinds"]["gotcha"], gotcha_useful=m["kinds_useful"]["gotcha"],
                facts=sum(1 for e in log if e.get("event") == "dedupe" and e.get("action") == "new"),
                strikes=sum(1 for e in ex if "strike" in e),
                failed=[x["session"] for x in read(os.path.join(run, "sessions.jsonl")) if x["failed"]],
                extract_cost=round(extract_cost, 2), pick_cost=round(pick_cost, 2), cost=round(extract_cost + pick_cost, 2))


def xr_lower(done):
    """The (changed run, reference run) pairs where the changed run has the same or fewer useful rows."""
    return [(c, r) for c in done if c.startswith("chg") for r in done if r.startswith("ref")
            if done[c]["useful"] <= done[r]["useful"]]


def xr_outcome(done):
    """The comparison's outcome from the finished runs' summaries by run name, with the numbers behind it."""
    mean = lambda xs: sum(xs) / len(xs)
    side = lambda p, k: [done[n][k] or 0 for n in XR_RUNS if n in done and n.startswith(p)]
    ref, chg = side("ref", "useful"), side("chg", "useful")
    o = dict(lower=xr_lower(done), pairs=len(ref) * len(chg), gap=mean(chg) - mean(ref), spread=max(ref) - min(ref),
             chg_precision=mean(side("chg", "precision")), ref_precision=mean(side("ref", "precision")),
             p_spread=max(side("ref", "precision")) - min(side("ref", "precision")))
    o["guard"] = o["chg_precision"] >= o["ref_precision"] - o["p_spread"]
    if not o["guard"] or o["gap"] < -o["spread"]:
        o["outcome"] = "Do-not-build, harm"
    elif len(done) == len(XR_RUNS) and len(o["lower"]) <= 1:
        o["outcome"] = "Build"
    else:
        o["outcome"] = "Do-not-build, gain not shown" + (", stopped early" if len(done) < len(XR_RUNS) else "")
    return o


def xr_report(name, folder, binaries, done, now):
    """report.md: one row per run, then the lower pairs, the guard, the gap and the outcome."""
    o = xr_outcome(done)
    pct = lambda p: "n/a" if p is None else "%.1f%%" % (100 * p)
    pair = lambda xs: "%d/%d" % tuple(xs)
    lines = ["# Extraction replay %s, %s" % (name, now.strftime("%Y-%m-%d %H:%M UTC")), "",
             "`%s` re-extracted with the reference binary `%s` and the changed binary `%s`; the cells from Gate to Gotcha "
             "are shown/useful." % (folder, binaries["ref"], binaries["chg"]), "",
             "| Run | Shown | Useful | Precision | Gate | Built-in | Remember | Start store | Re-extracted | Gotcha "
             "| Facts written | Strikes | Failed sessions | Cost |",
             "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for n in XR_RUNS:
        if n in done:
            s = done[n]
            lines.append("| %s | %d | %d | %s | %d/%d | %s | %s | %s | %s | %d/%d | %d | %d | %s | $%.2f |" % (
                n, s["shown"], s["useful"], pct(s["precision"]), s["gate_shown"], s["gate_useful"],
                *(pair(s["origins"][k]) for k in ("builtin", "remember", "start", "extract")),
                s["gotcha_shown"], s["gotcha_useful"], s["facts"], s["strikes"],
                ", ".join(f[:8] for f in s["failed"]) or "none", s["cost"]))
    lines += ["",
              "- Lower pairs (the changed run has the same or fewer useful rows than the reference run): %d of %d%s." % (
                  len(o["lower"]), o["pairs"], (": " + ", ".join("%s with %s" % p for p in o["lower"])) if o["lower"] else ""),
              "- Guard: the changed mean precision %s is %s the reference mean %s minus the reference spread %.1f points." % (
                  pct(o["chg_precision"]), "at or above" if o["guard"] else "below", pct(o["ref_precision"]),
                  100 * o["p_spread"]),
              "- Gap: the changed mean useful count minus the reference mean is %+.1f rows, against a reference spread "
              "of %d rows." % (o["gap"], o["spread"]),
              "- Outcome: **%s**." % o["outcome"]]
    return lines, o


def xr_run(run, binary, folder, labels, plan, remembered, renamed, start, label_fn, today):
    """One run of Extraction replay: the start store with the `renamed` identities, each planned session through
    `extract --job` in order, the clock fix-ups, the freeze and the replay with picks. Writes `run/summary.json` and
    returns it."""
    live = os.path.dirname(EVAL)
    home = os.path.join(run, "home")
    orhome = os.path.join(home, ".monot")
    tracked_path, done_path = os.path.join(run, "tracked.json"), os.path.join(run, "sessions.jsonl")
    if not os.path.exists(tracked_path):
        os.makedirs(os.path.join(orhome, "extract"), exist_ok=True)
        os.makedirs(os.path.join(run, "transcripts"), exist_ok=True)
        with open(tracked_path, "w") as fh:
            json.dump(xr_start_store(live, orhome, start, renamed), fh)
    with open(tracked_path) as fh:
        tracked = {k: tuple(v) for k, v in json.load(fh).items()}
    provider = real_provider()
    pick_home(orhome, provider)
    env = plan_env(dict(HOME=home, MONOT_HOME=orhome, MONOT_POLL="0", PATH="/usr/bin:/bin"), provider)
    job = lambda: subprocess.run([binary, "extract", "--job"], env=env, capture_output=True)
    mains = {s["main"] for s in plan if s["main"]}
    pending = list(remembered)
    done = {x["session"] for x in read(done_path)} if os.path.exists(done_path) else set()
    renamed = {f for f in glob.glob(os.path.join(orhome, "repos", "**", "replaced", "*.md"), recursive=True)
               if f[-21:-11] < today}
    for n, s in enumerate(plan, 1):
        while pending and pending[0][0] < s["time"]:
            at, address, path = pending.pop(0)
            if s["session"] not in done:
                dst = address_path(address, orhome)
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copyfile(fact_at(path, at), dst)
                unexpired(dst, at)
        if s["session"] in done:
            continue
        for main in mains:
            dst = os.path.join(home, ".claude", "projects", slug(main), "memory")
            for f in glob.glob(os.path.join(PROJECTS, slug(main), "memory", "*.md")):
                if os.path.basename(f) != "MEMORY.md" and born(f) < s["time"] and not os.path.exists(os.path.join(dst, os.path.basename(f))):
                    os.makedirs(dst, exist_ok=True)
                    shutil.copy2(f, dst)
        xr_expiry(tracked, s["time"])
        copy = os.path.join(run, "transcripts", s["session"] + ".jsonl")
        with open(s["path"], "rb") as src, open(copy, "wb") as dst:
            dst.write(src.read(s["cut"]))
        os.utime(copy, (s["time"].timestamp(), s["time"].timestamp()))
        folder_then = xr_folder(run, s["main"], xr_branch(s["path"], s["cut"]), s["time"])
        try:
            tries, retried, entry = xr_session(s, copy, orhome, folder_then, job)
        finally:
            # One checkout can take over a GB and a run needs about a hundred: keep only the current session's.
            if folder_then:
                shutil.rmtree(folder_then, ignore_errors=True)
        xr_rename(orhome, s, renamed)
        with open(done_path, "a") as fh:
            fh.write(json.dumps(dict(session=s["session"], time=s["time"].isoformat(), tries=tries, retried=retried,
                                     cursor=entry["cursor"], start=s["cursor"], cut=s["cut"], failed=entry["failed"])) + "\n")
        print("%s %d/%d %s tries=%d retried=%s failed=%s" % (os.path.basename(run), n, len(plan), s["session"][:8], tries,
                                                             retried, entry["failed"]), flush=True)
    xr_after(orhome, tracked, today)
    fz = xr_freeze(run, orhome, folder, labels)
    report_set(fz, binary, label_fn, picks=True)
    summary = xr_summary(run, start, {a for _, a, _ in remembered})
    with open(os.path.join(run, "summary.json"), "w") as fh:
        json.dump(summary, fh, indent=1)
    return summary


def extract_replay(name, set_name, ref, chg, label_fn, now=None):
    """Extraction replay of the case set `set_name` with two binaries: ref1, chg1, ref2, chg2, ref3, chg3 one at a
    time, stopped at 2 lower pairs; a run with a summary.json is not run again. Writes report.md, prints the outcome."""
    now = now or datetime.now(timezone.utc)
    live, folder, out = os.path.dirname(EVAL), os.path.join(EVAL, set_name), os.path.join(EVAL, "extract-replay", name)
    cases = read(os.path.join(folder, "cases.jsonl"))
    start, end = xr_window(cases)
    plan = xr_plan(live, start, end)
    renamed = xr_renamed(live, [(s["identity"], s["main"]) for s in plan] + [(c["repo"], c["main"]) for c in cases])
    remembered = xr_remembers(live, start, end, renamed)
    binaries = dict(ref=os.path.abspath(ref), chg=os.path.abspath(chg))
    labels = os.path.join(out, "labels.jsonl")
    os.makedirs(out, exist_ok=True)
    if not os.path.exists(labels):
        if os.path.exists(os.path.join(folder, "labels.jsonl")):
            shutil.copyfile(os.path.join(folder, "labels.jsonl"), labels)
        else:
            open(labels, "w").close()
    print("window %s to %s: %d sessions, %d remember calls" % (start.isoformat(), end.isoformat(), len(plan), len(remembered)),
          flush=True)
    done = {}
    for n in XR_RUNS:
        path = os.path.join(out, n, "summary.json")
        if os.path.exists(path):
            with open(path) as fh:
                done[n] = json.load(fh)
        else:
            done[n] = xr_run(os.path.join(out, n), binaries[n[:3]], folder, labels, plan, remembered, renamed, start,
                             label_fn, now.date().isoformat())
        s = done[n]
        print("%s: useful %d, precision %s, cost $%.2f (extraction $%.2f, picks $%.2f)" % (
            n, s["useful"], s["precision"], s["cost"], s["extract_cost"], s["pick_cost"]), flush=True)
        if len(xr_lower(done)) >= 2:
            break
    lines, _ = xr_report(name, folder, binaries, done, now)
    with open(os.path.join(out, "report.md"), "w") as fh:
        fh.write("\n".join(lines) + "\n")
    print("\n".join(lines) + "\n\nwritten to %s/report.md" % out)


def replay_args(args):
    """`replay-case CASE [--runs N] [--binary PATH]`: (case, runs or None, binary), or None for any other arguments."""
    if not args or args[0].startswith("-") or len(args) % 2 == 0:
        return None
    flags = dict(zip(args[1::2], args[2::2]))
    if set(flags) - {"--runs", "--binary"} or len(flags) * 2 != len(args) - 1:
        return None
    runs = flags.get("--runs")
    if runs is not None and not (runs.isdigit() and int(runs) > 0):
        return None
    return args[0], runs and int(runs), os.path.abspath(flags["--binary"]) if "--binary" in flags else BINARY


def report_args(args):
    """`report [--binary PATH] [--picks]`: (binary, picks), or None for any other arguments."""
    picks = args[-1:] == ["--picks"]
    rest = args[:-1] if picks else args
    if rest[:1] not in ([], ["--binary"]) or len(rest) not in (0, 2):
        return None
    return (os.path.abspath(rest[1]) if rest else BINARY), picks


if __name__ == "__main__":
    cmd, rest = (sys.argv[1] if len(sys.argv) > 1 else ""), sys.argv[2:]
    args = report_args(rest) if cmd == "report" else None
    set_args = report_args(rest[1:]) if cmd == "report-set" and rest else None
    case_args = replay_args(rest) if cmd == "replay-case" else None
    if cmd == "freeze" and not rest:
        freeze()
    elif cmd == "freeze-set" and len(rest) == 3:
        freeze_set(os.path.join(EVAL, rest[0]), rest[1], rest[2])
    elif cmd == "daily" and (not rest or len(rest) == 2 and rest[0] == "--home"):
        daily(rest[1] if rest else os.path.dirname(EVAL))
    elif args:
        import judge
        binary, picks = args
        report(binary=binary, label_fn=judge.label_case, gate=binary_gate(), dedupe_fn=judge.dedupe_check, picks=picks)
    elif set_args:
        import judge
        report_set(os.path.join(EVAL, rest[0]), set_args[0], judge.label_case, set_args[1])
    elif cmd == "extract-replay" and len(rest) == 4:
        import judge
        extract_replay(*rest, judge.label_case)
    elif case_args:
        import judge
        replay_case(os.path.join(EVAL, "replay", case_args[0]), case_args[1], case_args[2], judge.says, judge.dedupe_check)
    else:
        sys.exit(__doc__)

#!/usr/bin/env python3
"""The public eval set (eval/public/) replayed through the monot binary the way a default install behaves: the gate,
the picks and the habit list.

    python3 eval/public.py [--binary PATH] [--json OUT] [--no-picks] [--codex | --opencode] [--crowd N]
                          [--cases OUT]

Prints precision, false injections, carry-over and the recall hook's latency as a Markdown table, each with its count,
for the gate alone and for the default install; --json also writes them as one JSON object. A pick needs a model, so
the run calls the `claude` of this machine through the Plan provider. --no-picks replays the gate alone, with no model
call and no network. When a pick job fails, times out or is missing, the first line says how many, the exit code is 1
and --json writes no file. eval/public/README.md says what the set holds and gives each number's numerator and
denominator.

--codex writes each made-up session as a Codex transcript in a scratch CODEX_HOME and runs the hooks with --codex. A
pick then calls the `codex` of this machine, on the account that it is logged in to, and the numbers go to
RESULTS-codex.md and result-codex.json in eval/public/.

--opencode writes each made-up session as rows of a scratch OpenCode database and runs the hooks that opencode-plugin/
runs. It needs --no-picks, because only a running OpenCode server makes the model call of a pick. It writes no file in
eval/public/.

--crowd N adds the first N memories of eval/public/crowd/<repo>.json, which are useful for no case, to each repo's scope.
A run with a crowd changes no file in eval/public/. --cases OUT writes one JSON line per case with its labels and what
the gate and the pick delivered.
"""
import argparse
import glob
import json
import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from datetime import timedelta

import harness

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SET = os.path.join(REPO, "eval", "public")
HOME = "/made-up/home"
GATE_ALONE = "extract = false\npick = false\n"
NO_LOGIN = "picks need a `claude` that is logged in, and %s. Run with --no-picks to replay the gate alone, with no model call."
NO_CODEX = ("picks with --codex need a `codex` that is logged in, and %s. Run with --codex --no-picks to replay the gate "
            "alone, with no model call.")
ORIGINS = ("gate", "pick")
CROWD_MAX = 180
# A crowd memory as a file of the set's memory format.
CROWD_FILE = "---\nname: %s\ndescription: %s\nmetadata:\n  type: %s\nsource: %s-00 %s\n---\n\n%s\n"
# The reader of Codex transcripts needs "paginated", and the oldest Codex that Monot runs in is 0.157.0.
CODEX_VERSION = "0.174.0"


def load(root=SET):
    """The set, found by walking `root`: each memory file under memories/ by its address there, and each transcript
    of sessions/<repo>/ with the labels of the `.labels.json` beside it, oldest first."""
    top = os.path.join(root, "memories")
    memories = {os.path.relpath(os.path.join(d, f), top)[:-3]: os.path.join(d, f)
                for d, _, files in os.walk(top) for f in files if f.endswith(".md")}
    sessions = []
    for path in glob.glob(os.path.join(root, "sessions", "*", "*.jsonl")):
        s = harness.scan(path)
        s["repo"] = os.path.basename(os.path.dirname(path))
        s["real"] = [t for t in s["turns"] if t["real"]]
        with open(path[:-6] + ".labels.json") as fh:
            s["labels"] = json.load(fh)
        sessions.append(s)
    named = {a for s in sessions for label in s["labels"]["prompts"].values()
             for a in label["useful"] + label.get("near_miss", [])}
    if named - set(memories):
        sys.exit("labels name memories that the set does not hold: %s" % ", ".join(sorted(named - set(memories))))
    return memories, sorted(sessions, key=lambda s: s["first"])


def crowd_memories(root, n, before, folder):
    """The first `n` memories of each crowd/<repo>.json of `root`, each written into `folder` as a memory file and
    returned by its address, crowd/<repo>/<name>. Their `source` dates are the 30 days before the time `before`."""
    out = {}
    for path in glob.glob(os.path.join(root, "crowd", "*.json")):
        repo = os.path.basename(path)[:-5]
        with open(path, encoding="utf-8") as fh:
            crowd = json.load(fh)
        for i, m in enumerate(crowd[:n]):
            address = "crowd/%s/%s" % (repo, m["name"])
            out[address] = os.path.join(folder, address + ".md")
            os.makedirs(os.path.dirname(out[address]), exist_ok=True)
            with open(out[address], "w", encoding="utf-8") as fh:
                date = (before - timedelta(days=1 + i % 30)).strftime("%Y-%m-%dT%H:%M:%SZ")
                fh.write(CROWD_FILE % (m["name"], m["description"], m["type"], repo, date, m["body"]))
    return out


def codex_item(name, args, output, cwd, call):
    """The Codex item of one tool call of the set."""
    if name in ("Bash", "Read"):
        command = args["command"] if name == "Bash" else "sed -n '1,200p' " + args["file_path"]
        return "CommandExecution", dict(id=call, command=["/bin/zsh", "-lc", command], cwd="file://" + cwd,
                                        source="unified_exec_startup", status="completed", exit_code=0,
                                        aggregated_output=output if name == "Bash" else "")
    if name not in ("Edit", "Write"):
        sys.exit("--codex has no Codex form for the tool %s" % name)
    old, new = args.get("old_string", ""), args.get("new_string", args.get("content", ""))
    diff = "@@ -1 +1 @@\n-%s\n+%s\n" % (old, new)
    change = dict(type="update", unified_diff=diff, move_path=None)
    return "FileChange", dict(id=call, changes={args["file_path"]: change}, status="completed")


def codex_transcript(s, account):
    """The lines of session `s` as a Codex transcript, and its turns, each with the index of its first line. A task
    notification is left out, and what Claude did after it stays in the turn before."""
    with open(s["path"], encoding="utf-8") as fh:
        raw = [json.loads(line) for line in fh]
    outputs = {}
    for o in raw:
        content = o["message"]["content"]
        for b in content if isinstance(content, list) else []:
            if b.get("type") == "tool_result":
                r = o.get("toolUseResult")
                outputs[b["tool_use_id"]] = r.get("stdout", "") if isinstance(r, dict) else r if isinstance(r, str) else ""
    meta = dict(id=s["sid"], session_id=s["sid"], timestamp=raw[0]["timestamp"], cwd=s["cwd"], originator="codex-tui",
                cli_version=CODEX_VERSION, source="cli", thread_source="user", model_provider="openai",
                history_mode="paginated", git=dict(branch=s["turns"][0]["branch_start"]))
    if account:
        meta["creator_account_id"] = account
    lines, turns, starts = [], [], {t["line"]: t for t in s["turns"]}

    def add(at, kind, payload):
        lines.append(dict(timestamp=at, type=kind, payload=payload))

    def item(at, kind, fields):
        add(at, "event_msg", dict(type="item_completed", turn_id="t%d" % (len(turns) - 1), item=dict(type=kind, **fields)))

    add(raw[0]["timestamp"], "session_meta", meta)
    for n, o in enumerate(raw):
        at, t = o["timestamp"], starts.get(n)
        if t and not harness.is_notification(t["ask"]):
            turn_id = "t%d" % len(turns)
            turns.append(dict(t, line=len(lines)))
            add(at, "event_msg", dict(type="task_started", turn_id=turn_id,
                                      turn_attribution=dict(turn_id=turn_id, turn_trigger=None)))
            add(at, "turn_context", dict(turn_id=turn_id, cwd=s["cwd"],
                                         model=next((g["model"] for g in t["groups"] if g["model"]), "")))
            item(at, "UserMessage", dict(id="u%d" % n, content=[dict(type="text", text=t["ask"])]))
        elif t:
            before = turns[-1]
            turns[-1] = dict(before, end=t["end"], branch_end=t["branch_end"],
                             **{k: before[k] + t[k] for k in ("groups", "tools", "results")})
            if "tool_at" in t:
                turns[-1].setdefault("tool_at", t["tool_at"])
        elif o["type"] == "assistant":
            for i, b in enumerate(o["message"]["content"]):
                if b["type"] == "text":
                    item(at, "AgentMessage", dict(id="a%d-%d" % (n, i), content=[dict(type="Text", text=b["text"])],
                                                  phase="final_answer"))
                elif b["type"] == "tool_use":
                    item(at, *codex_item(b["name"], b["input"], outputs.get(b["id"], ""), s["cwd"], b["id"]))
    return lines, turns


def as_codex(sessions, folder, account=None):
    """The sessions of `load` with each transcript written into `folder` as a Codex one. `account` is the id of the
    login that a pick's call goes to; a pick waits for a session of another account."""
    out = []
    for s in sessions:
        lines, turns = codex_transcript(s, account)
        path = os.path.join(folder, s["sid"] + ".jsonl")
        with open(path, "w", encoding="utf-8") as fh:
            fh.writelines(json.dumps(line) + "\n" for line in lines)
        out.append(dict(s, path=path, turns=turns, end_line=len(lines), real=[t for t in turns if t["real"]]))
    return out


def opencode_part(name, args, output, call, at):
    """The part of one tool call of the set, in the names and fields of OpenCode's own tools."""
    path = args.get("file_path")
    if name == "Bash":
        tool, sent, done = "shell", dict(command=args["command"]), dict(exit=0)
    elif name == "Read":
        tool, sent, done = "read", dict(path=path), {}
    elif name in ("Edit", "Write"):
        old, new = args.get("old_string", ""), args.get("new_string", args.get("content", ""))
        tool = name.lower()
        sent = dict(path=path, oldString=old, newString=new) if name == "Edit" else dict(path=path, content=new)
        done = dict(files=[dict(file=path, patch="@@ -1 +1 @@\n-%s\n+%s\n" % (old, new), status="modified", additions=1, deletions=1)])
    else:
        sys.exit("--opencode has no OpenCode form for the tool %s" % name)
    state = dict(status="completed", input=sent, content=[dict(type="text", text=output)], metadata=done)
    return dict(type="tool", id=call, name=tool, executed=False, state=state, time=dict(created=at, ran=at, completed=at))


def opencode_rows(s):
    """The rows of session `s` in OpenCode's database, and its turns, each with the index of its first row. A task
    notification is the synthetic message that wakes a session when its background work ends."""
    raw = harness.read(s["path"])
    outputs = {}
    for o in raw:
        content = o["message"]["content"]
        for b in content if isinstance(content, list) else []:
            if b.get("type") == "tool_result":
                r = o.get("toolUseResult")
                outputs[b["tool_use_id"]] = r.get("stdout", "") if isinstance(r, dict) else r if isinstance(r, str) else ""
    rows, turns, starts = [], [], {t["line"]: t for t in s["turns"]}

    def add(kind, name, at, data, **extra):
        rows.append(dict(type=kind, id="%s-%s" % (s["sid"], name), at=at, data=dict(data, time=dict(created=at)), **extra))

    for n, o in enumerate(raw):
        at, t = int(harness.ts_of(o["timestamp"]).timestamp() * 1000), starts.get(n)
        if t:
            if turns:
                add("idle", "i%d" % n, at - 1, dict(outcome="succeeded"))
            turns.append(dict(t, line=len(rows)))
            add("user" if t["real"] else "synthetic", "t%d" % (len(turns) - 1), at, dict(text=t["ask"]))
        elif o["type"] == "assistant":
            parts = [dict(type="text", text=b["text"]) if b["type"] == "text"
                     else opencode_part(b["name"], b["input"], outputs.get(b["id"], ""), b["id"], at)
                     for b in o["message"]["content"] if b["type"] in ("text", "tool_use")]
            add("assistant", "a%d" % n, at, dict(agent="build", content=[], finish="stop", cost=0,
                                                 model=dict(id=o["message"].get("model") or "made-up", providerID="made-up")), parts=parts)
            rows[-1]["data"]["time"]["completed"] = at
    return rows, turns


def as_opencode(sessions, folder):
    """The sessions of `load`, each as a file in `folder` with one row of OpenCode's database on each line."""
    out = []
    for s in sessions:
        rows, turns = opencode_rows(s)
        path = os.path.join(folder, s["sid"] + ".jsonl")
        with open(path, "w", encoding="utf-8") as fh:
            fh.writelines(json.dumps(row) + "\n" for row in rows)
        out.append(dict(s, path=path, turns=turns, end_line=len(rows), real=[t for t in turns if t["real"]]))
    return out


def scope_of(address):
    """The repo whose sessions can recall the memory at a set address, None for a global memory."""
    parts = address.split("/")
    return None if parts[0] == "global" else parts[1] if parts[0] in ("builtin", "crowd") else parts[0]


def scratch_dir():
    """The folder for the scratch world: the first folder outside the home that the binary can work in, else target/
    of this checkout. A pick request holds the world's path, in the tool calls of the session, and a folder outside
    the home names nobody. The binary drops every path that holds /tmp/ as noise (turn::norm_path), so a world there
    would lose the absolute paths of its transcripts; the world also needs a folder where a script can run, for the
    `claude` of `plan_home`."""
    home = os.path.expanduser("~") + "/"
    fits = lambda tmp: (harness.norm_path(os.path.join(tmp, "a.py"), "") is not None and os.access(tmp, os.W_OK)
                        and not os.statvfs(tmp).f_flag & getattr(os, "ST_NOEXEC", 0))
    for tmp in (tempfile.gettempdir(), os.environ.get("XDG_RUNTIME_DIR"), "/dev/shm"):
        tmp = os.path.realpath(tmp) if tmp else ""
        if os.path.isdir(tmp) and not (tmp + "/").startswith(home) and fits(tmp):
            return tmp
    tmp = os.path.join(REPO, "target")
    os.makedirs(tmp, exist_ok=True)
    if fits(tmp):
        return tmp
    if sys.platform == "darwin":
        runtime = os.path.realpath(subprocess.check_output(["getconf", "DARWIN_USER_TEMP_DIR"], text=True).strip())
        if not (runtime + "/").startswith(home) and fits(runtime):
            return runtime
    sys.exit("the binary reads %s as noise, so the replay cannot run there: move the checkout" % tmp)


def lines_in(path):
    try:
        with open(path, "rb") as fh:
            return sum(1 for _ in fh)
    except OSError:
        return 0


def hook(binary, env, folder, sid, *args, check=False, **payload):
    """One hook of plugin/hooks/hooks.json through the binary, as the coding agent of `env` calls it for session `sid`
    in `folder`. Returns the text that the hook adds to the model's context."""
    out = harness.run_hook(binary, env, folder, args, dict(payload, session_id=sid), check=check)
    return json.loads(out).get("hookSpecificOutput", {}).get("additionalContext", "") if out.strip() else ""


def default_install(binary, env):
    """Gives the scratch home of `env` the extract.toml that the binary writes at a session start in a home without
    one, plus `extract = false`, because the set's memories stand in for extraction. Returns its text."""
    toml = os.path.join(env["MONOT_HOME"], "extract.toml")
    os.remove(toml)
    claude_code = {k: v for k, v in env.items() if k != "CODEX_HOME"}
    hook(binary, claude_code, env["HOME"], "settings", "handoff", hook_event_name="SessionStart", source="startup")
    with open(toml, "a") as fh:
        fh.write("extract = false\n")
    with open(toml) as fh:
        return fh.read()


def noting(env, program, flag):
    """A `program` first on the PATH of `env` that notes the model after `flag` of each call and then runs the real one.
    Returns it and the file of those notes."""
    name = os.path.basename(program)
    calls, shim = os.path.join(env["HOME"], name + "-models"), os.path.join(env["HOME"], "bin", name)
    os.makedirs(os.path.dirname(shim))
    with open(shim, "w") as fh:
        fh.write('#!/bin/sh\nprev=\nfor a in "$@"; do\n  [ "$prev" = %s ] && echo "$a" >> %s\n  prev=$a\ndone\n'
                 'exec %s "$@"\n' % (flag, shlex.quote(calls), shlex.quote(program)))
    os.chmod(shim, 0o755)
    env["PATH"] = os.path.dirname(shim) + ":" + env["PATH"]
    return shim, calls


def plan_home(binary, env, real_home):
    """Makes the scratch home of `env` a default install (`default_install`) that can reach the Plan provider: it gets
    the login of this machine's `claude` (`harness.plan_env`) and a `claude` that notes the models (`noting`). Returns
    the file of those notes. Stops the run when `claude` is missing or not logged in."""
    settings = default_install(binary, env)
    claude = shutil.which("claude")
    if not claude:
        sys.exit(NO_LOGIN % "PATH has no `claude`")
    made_up, harness.HOME = harness.HOME, real_home
    try:
        env.update(harness.plan_env(env, settings))
    finally:
        harness.HOME = made_up
    shim, calls = noting(env, claude, "--model")
    if subprocess.run([shim, "auth", "status"], env=env, stdin=subprocess.DEVNULL, capture_output=True).returncode:
        sys.exit(NO_LOGIN % "`claude auth status` says that this one is not")
    return calls


def codex_auth():
    """The login file of this machine's `codex`."""
    return os.path.join(os.environ.get("CODEX_HOME") or os.path.expanduser("~/.codex"), "auth.json")


def codex_account(auth):
    """The account id in the login file, the one field that the binary reads too; None without the file."""
    if not os.path.exists(auth):
        return None
    with open(auth) as fh:
        return (json.load(fh).get("tokens") or {}).get("account_id")


def codex_plan(binary, env, auth):
    """`plan_home` for --codex: the scratch CODEX_HOME gets the login file `auth`, and MONOT_CODEX names a `codex` that
    notes the models. Stops the run when `codex` is missing or not logged in."""
    default_install(binary, env)
    codex = shutil.which("codex")
    if not codex:
        sys.exit(NO_CODEX % "PATH has no `codex`")
    if os.path.exists(auth):
        os.makedirs(env["CODEX_HOME"], exist_ok=True)
        # A link, not a copy: a login that `codex` refreshed in a copy would end the user's own.
        os.symlink(auth, os.path.join(env["CODEX_HOME"], "auth.json"))
    env["PATH"] = os.path.dirname(codex) + ":" + env["PATH"]
    env["MONOT_CODEX"], calls = noting(env, codex, "-m")
    if subprocess.run([env["MONOT_CODEX"], "login", "status"], env=env, stdin=subprocess.DEVNULL,
                      capture_output=True).returncode:
        sys.exit(NO_CODEX % "`codex login status` says that this one is not")
    return calls


def replay(binary, memories, sessions, root=SET, picks=False, codex=False, prepare=None, check_delivery=False, opencode=False):
    """Every session through `harness.replay`, in time order, in one scratch home with no update check and no
    extraction. A memory is in the home from its `source` date on, and one without a date from the start, at the
    address the binary gives it there. Each stand-in folder holds the files of trees/<repo>/, so the rot check has a
    tree to read. When given, prepare(env, folder) runs after the memories are in place at each session start.
    With check_delivery, require a recall log line and check the addresses against the hook's actual context.

    Without `picks` the home has picks off, and the replay is the gate alone. With `picks` the home is a default
    install (`plan_home`), and the replay also runs the other hooks that put a memory into a session: `habits` at each
    session start, and `deliver` once in each turn that has a tool call, after the turn's pick job has ended. The
    prompt hook starts a pick job for every prompt that it searches for, a short one too (pick::start). A turn with no
    tool call gets no `deliver`, so its pick is dropped, as in a live session.

    With `codex` the sessions are those of `as_codex` and the hooks are Codex's; a default install then reaches a model
    through the user's own `codex` (`codex_plan`). With `opencode` the sessions are those of `as_opencode`, and there are
    no picks.

    Returns `got`, the set addresses that reached Claude on each prompt by (session, turn) and by origin (gate, pick);
    `habits`, the habit list of each session; the handoff record `pushes` that `harness.replay` read; `pushed`, the
    sessions with a push in the binary's log; the recall `timings` in ms; the binary's `errors`; how many Stops left a transcript `unread`; and `jobs`, what the
    pick jobs did (`pick_jobs`)."""
    dated = {a: harness.fact_date(p) for a, p in memories.items()}
    real_home = harness.HOME
    marks, back, planted, habits, notes, waits = {}, {}, set(), {}, [], {}

    def before(env, folder, at, kind, s, i):
        orhome, sid = env["MONOT_HOME"], s["sid"]
        log = os.path.join(orhome, "log", "monot.jsonl")
        if not planted:  # the first call
            os.makedirs(orhome, exist_ok=True)
            if codex or opencode:
                # The set holds Claude Code memory files, which another agent's session reads only with Monot in Claude Code too.
                plugins = os.path.join(env["HOME"], ".claude", "plugins", "installed_plugins.json")
                os.makedirs(os.path.dirname(plugins), exist_ok=True)
                with open(plugins, "w") as fh:
                    json.dump(dict(plugins={"monot@monot": []}), fh)
            if picks:
                notes.append(codex_plan(binary, env, codex_auth()) if codex else plan_home(binary, env, real_home))
            else:
                with open(os.path.join(orhome, "extract.toml"), "w") as fh:
                    fh.write(GATE_ALONE)
        tree = os.path.join(root, "trees", s["repo"])
        if folder not in planted and os.path.isdir(tree):
            shutil.copytree(tree, folder, dirs_exist_ok=True)
        planted.add(folder)
        for address, src in memories.items():
            if scope_of(address) not in (None, s["repo"]) or (dated[address] and dated[address] > at):
                continue
            scope, name = address.split("/")[0], address.rsplit("/", 1)[1]
            real = address if scope in ("builtin", "global") else "%s/%s" % (harness.identity(folder)[1], name)
            dst = os.path.join(env["HOME"], harness.home_path(real, folder))
            if not os.path.exists(dst):
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copyfile(src, dst)
            back["builtin/%s/%s" % (harness.slug(folder), name) if scope == "builtin" else real] = address
        if kind == 0 and prepare:
            prepare(env, folder)
        transcript = dict(transcript_path=harness.rollout(env, s)) if codex else {}
        if kind == 0 and picks:
            listed = hook(binary, env, folder, sid, "habits", hook_event_name="SessionStart", source="startup", **transcript)
            habits[sid] = [back[a] for a in re.findall(r"^- (\S+): ", listed, re.M)]
        if kind == 1:
            marks[sid, i] = lines_in(log)
        if kind == 2 and picks:
            said = [e for e in harness.read(log)[marks[sid, i]:] if e.get("session") == sid] if os.path.exists(log) else []
            if any(e.get("event") == "recall" for e in said) and not any(e.get("reason") == "empty-args" for e in said):
                waits[sid, "t%d" % i] = harness.wait_pick(log, sid, "t%d" % i)
                if s["turns"][i].get("tool_at"):
                    hook(binary, env, folder, sid, "deliver", hook_event_name="PostToolUse", prompt_id="t%d" % i,
                         **transcript)
            elif not said and s["turns"][i]["real"]:
                waits[sid, "t%d" % i] = None
        if notes and os.path.exists(notes[0]):
            with open(notes[0]) as fh:
                notes[1:] = fh.read().split()

    contexts = {} if check_delivery else None
    keep = harness.HOME, tempfile.tempdir
    harness.HOME, tempfile.tempdir = HOME, scratch_dir()
    try:
        pushes, timings, events, _ = harness.replay(binary, sessions, picks=picks, before=before, codex=codex,
                                                   contexts=contexts, opencode=opencode)
    finally:
        harness.HOME, tempfile.tempdir = keep
    got, order = {}, sorted(marks.items(), key=lambda mark: mark[1])
    builtin = {(s["sid"], i) for s in sessions for i, turn in enumerate(s["turns"]) if turn["builtin"]}
    for k, ((sid, i), start) in enumerate(order):
        end = order[k + 1][1] if k + 1 < len(order) else len(events)
        recall = next((e for e in events[start:end] if e.get("event") == "recall" and e.get("session") == sid), {})
        scored = {c["address"] for c in recall.get("candidates", [])}
        injected = [a for a in recall.get("injected", []) if a in scored]
        if check_delivery and (sid, i) not in builtin:
            text = contexts[sid, i]
            if not recall or any((a + ":" in text) != (a in injected) for a in back):
                raise RuntimeError("recall log and hook context disagree")
        got[sid, i] = dict(gate=[back[a] for a in injected], pick=[])
    for e in events:
        if e.get("event") == "deliver":
            got[e["session"], int(e["prompt_id"][1:])]["pick"].append(back[e["memory"]])
    return dict(got=got, habits=habits, pushes=pushes, pushed={e.get("session") for e in events if e.get("event") == "pushed"},
                timings=timings, errors=[e.get("error", "") for e in events if e.get("event") == "error"],
                unread=sum(e.get("event") == "unread" for e in events),
                jobs=pick_jobs(sessions, events, notes[1:], waits) if picks else None)


def pick_jobs(sessions, events, models, waits):
    """What the pick jobs of a replay did, from the binary's log: how many ran, the `models` that the Plan provider was
    asked for (one per call of `claude`), the tokens, and where each job ended. A job ends with no memory chosen, with
    its memory delivered, or with its memory dropped: by the job (`own`, `rot`, `echo` and the like), by the tool hook
    because the session ledger holds it (`ledger`), or because its turn has no tool call.

    `waits` holds what the replay got when it waited for the job of each case, and `errors` counts the jobs that did
    not end cleanly, by kind: `failed` when the job logged an error, `timed_out` when it logged nothing in
    `harness.PICK_WAIT` seconds, and `missing` when the prompt hook logged nothing, so no job began. A job's error
    text can hold a path, so it goes to stderr and not into the result. `ms` is the median and the 90th percentile of
    the time of a job that called the model, from its start to its result."""
    jobs = [e for e in events if e.get("event") == "pick"]
    with_tool = {(s["sid"], "t%d" % i) for s in sessions for i, t in enumerate(s["turns"]) if t.get("tool_at")}
    ready = [j for j in jobs if j.get("memory") and not j.get("skip")]
    dropped = Counter(j["skip"] for j in jobs if j.get("skip") not in (None, "error"))
    dropped.update(e.get("reason") for e in events if e.get("event") == "pick_drop")
    dropped["no_tool_call"] += sum((j["session"], j["prompt_id"]) not in with_tool for j in ready)
    errors = Counter()
    for (sid, prompt), line in sorted(waits.items()):
        kind = ("missing" if line is None else "timed_out" if "prompt_id" not in line
                else "failed" if line.get("skip") == "error" else None)
        if kind:
            errors[kind] += 1
            print("pick job %s %s %s: %s" % (sid, prompt, kind, (line or {}).get("error", "no log line")), file=sys.stderr)
    ms = [j["ms"] for j in jobs if j.get("tokens_in")]
    return dict(jobs=len(jobs), model_calls=len(models), model=", ".join(sorted(set(models))),
                tokens_in=sum(j.get("tokens_in", 0) for j in jobs), tokens_out=sum(j.get("tokens_out", 0) for j in jobs),
                delivered=sum(e.get("event") == "deliver" for e in events),
                chose_none=sum(not j.get("memory") and not j.get("skip") for j in jobs),
                ms=dict(p50=harness.pct(ms, 0.5), p90=harness.pct(ms, 0.9)),
                dropped={k: n for k, n in sorted(dropped.items()) if n}, errors=dict(sorted(errors.items())))


def measure(sessions, r):
    """The counts behind each number of the replay `r`. A case's label names the memories that are useful for it; every
    other memory that reaches Claude on it is not, and each one that reaches a case with no useful memory is a false
    injection, as in `harness.gate_metrics`. What reaches Claude on a case is counted by origin: the gate's injections
    and the delivered pick. A useful memory is delivered on a case when the habit list of the session, or the gate or
    a pick on that case or an earlier one, put it into the session. A handoff pair's label names the identifiers that
    the later session should receive, and a pair with none is a later session on another task. An identifier is
    carried when a handoff record pushed by the later session's third real prompt holds it, by `harness.present`."""
    m = Counter()
    by_sid = {s["sid"]: s for s in sessions}
    for s in sessions:
        held = set(r["habits"].get(s["sid"], ()))
        m["habit_lines"] += len(held)
        for i, t in enumerate(s["turns"]):
            if not t["real"]:
                continue
            label = s["labels"]["prompts"][t["prompt_id"]]
            useful, near, reached = set(label["useful"]), set(label.get("near_miss", [])), set()
            for origin in ORIGINS:
                from_origin = set(r["got"][s["sid"], i][origin])
                reached |= from_origin
                m[origin, "injections"] += len(from_origin)
                m[origin, "useful"] += len(from_origin & useful)
                m[origin, "false"] += 0 if useful else len(from_origin)
                m[origin, "near_miss"] += len(from_origin & near)
            held |= reached
            m["prompts"] += 1
            m["useful"] += len(useful)
            m["not_delivered"] += len(useful - held)
            m["nothing"] += not useful
            m["false_cases"] += bool(reached) and not useful
            m["near_miss_prompts"] += bool(near)
            m["near_misses"] += len(near)
        pair = s["labels"].get("handoff")
        if not pair:
            continue
        wanted = [(c, i) for c in harness.CLASSES for i in pair["receives"].get(c, [])]
        folders = [s["cwd"], by_sid[pair["earlier"]]["cwd"]]
        early = "\n".join(x["text"] for x in r["pushes"].get(s["sid"], []) if x["prompt"] <= 3)
        carried = harness.found_in(early, set(folders), folders)
        m["pairs"] += 1
        m["identifiers"] += len(wanted)
        m["carried"] += sum(harness.present(c, i, carried) for c, i in wanted)
        m["other_task"] += not wanted
        m["other_task_pushed"] += not wanted and s["sid"] in r["pushed"]
    return m


def view(m, r):
    """One replay's numbers, each with its numerator and denominator, and by origin where a pick can add to it."""
    part = lambda n, d: dict(numerator=n, denominator=d)
    total = lambda key: sum(m[o, key] for o in ORIGINS)
    return dict(
        precision=dict(part(total("useful"), total("injections")),
                       **{o: part(m[o, "useful"], m[o, "injections"]) for o in ORIGINS}),
        false_injections=dict(part(total("false"), total("injections")), **{o: m[o, "false"] for o in ORIGINS}),
        nothing_cases_injected=part(m["false_cases"], m["nothing"]),
        near_miss_injections=dict(part(total("near_miss"), m["near_misses"]), **{o: m[o, "near_miss"] for o in ORIGINS}),
        useful_not_delivered=part(m["not_delivered"], m["useful"]),
        deliveries=dict(gate=m["gate", "injections"], pick=m["pick", "injections"], habit_list=m["habit_lines"]),
        carry_over=part(m["carried"], m["identifiers"]),
        other_task_pushes=part(m["other_task_pushed"], m["other_task"]),
        latency=dict(p50_ms=round(harness.pct(r["timings"], 0.5), 1), p95_ms=round(harness.pct(r["timings"], 0.95), 1),
                     prompts=len(r["timings"])),
        binary_errors=len(r["errors"]))


def case_lines(sessions, r):
    """One object per case of the replay `r`: its session and prompt, its labels, and what each origin delivered."""
    return [dict(session=s["sid"], prompt_id=t["prompt_id"], useful=label["useful"],
                 near_miss=label.get("near_miss", []), **r["got"][s["sid"], i])
            for s in sessions for i, t in enumerate(s["turns"]) if t["real"]
            for label in [s["labels"]["prompts"][t["prompt_id"]]]]


def numbers(version, memories, sessions, gate, default=None, seconds=None, crowd=0):
    """The object that --json writes: the binary's version, the UTC date and the platform of the run, the set's counts,
    whether picks ran and with which model, and the numbers of the two replays: `gate` for the gate alone, `default`
    for the default install. `crowd` is the number of crowd memories that each repo got, on top of `memories`."""
    m = measure(sessions, gate)
    return dict(
        version=version, date=time.strftime("%Y-%m-%d", time.gmtime()),
        platform="%s %s" % (platform.system(), platform.machine()),
        set=dict(repos=len({s["repo"] for s in sessions}), sessions=len(sessions), memories=len(memories),
                 cases=m["prompts"], nothing_cases=m["nothing"], near_miss_cases=m["near_miss_prompts"],
                 handoff_pairs=m["pairs"], other_task_pairs=m["other_task"], **(dict(crowd=crowd) if crowd else {})),
        picks=dict(default["jobs"], ran=True, seconds=seconds) if default else dict(ran=False),
        gate_alone=view(m, gate),
        default_install=view(measure(sessions, default), default) if default else None)


def unclean(n):
    """How many pick jobs of the run did not end cleanly."""
    return sum(n["picks"].get("errors", {}).values())


def table(n):
    """The numbers as a Markdown table. When a pick job did not end cleanly, the first line says how many."""
    share = lambda x: "%.0f%%, " % (100.0 * x["numerator"] / x["denominator"]) if x["denominator"] else ""
    count = lambda x: "%s%d of %d" % (share(x), x["numerator"], x["denominator"])
    split = lambda x, routes: " (%s)" % ", ".join(
        "%s %s" % (o, "%d of %d" % (x[o]["numerator"], x[o]["denominator"]) if isinstance(x[o], dict) else x[o])
        for o in ORIGINS) if len(routes) > 1 else ""
    cells = lambda v, routes: {
        "Precision": count(v["precision"]) + split(v["precision"], routes),
        "False injections": "%s%s; %d of %d such cases" % (
            count(v["false_injections"]), split(v["false_injections"], routes),
            v["nothing_cases_injected"]["numerator"], v["nothing_cases_injected"]["denominator"]),
        "Near-miss injections": count(v["near_miss_injections"]) + split(v["near_miss_injections"], routes),
        "Useful memories not delivered": count(v["useful_not_delivered"]),
        "Deliveries by route": ", ".join("%s %d" % (k.replace("_", " "), v["deliveries"][k]) for k in routes),
        "Carry-over": count(v["carry_over"]),
        "Pushes to another task": count(v["other_task_pushes"]),
        "Recall hook latency": "p50 %.1f ms, p95 %.1f ms, %d prompts" % (
            v["latency"]["p50_ms"], v["latency"]["p95_ms"], v["latency"]["prompts"]),
        "Binary errors": str(v["binary_errors"]),
    }
    agent = {"codex": "Codex", "opencode": "OpenCode"}.get(n.get("coding_agent"))
    what = {
        "Precision": "memories that reached Claude at a prompt and are labeled useful for the case, of all that reached it",
        "False injections": "memories that reached a case labeled \"nothing should be injected\", of all that reached Claude",
        "Near-miss injections": "near-miss memories that reached their case, of all near-miss labels",
        "Useful memories not delivered": "useful labels whose memory no route put into the session at or before the case",
        "Deliveries by route": "gate injections, delivered picks and habit list lines",
        "Carry-over": "labeled identifiers in a handoff record pushed by the later session's third real prompt",
        "Pushes to another task": "later sessions on another task that got a handoff record",
        "Recall hook latency": "run time of `monot recall`, process start included",
        "Binary errors": "error lines in the binary's log",
    }
    gate, p = cells(n["gate_alone"], ("gate",)), n["picks"]
    default = cells(n["default_install"], ("gate", "pick", "habit_list")) if n["default_install"] else dict.fromkeys(gate, "not run")
    s = n["set"]
    listed = lambda counts: ", ".join("%s %d" % kv for kv in counts.items()) or "none"
    picks = "Picks did not run (--no-picks), so the default install has no numbers." if not p["ran"] else (
        "Picks ran through %s in %d s: %d jobs, %d model calls, tokens %d in and %d out; %d delivered, %d chose no memory, "
        "dropped: %s; errors: %s. A model chooses the picks, so the default install's counts can differ between two runs."
        % (p["model"] or "no model", p["seconds"], p["jobs"], p["model_calls"], p["tokens_in"], p["tokens_out"], p["delivered"],
           p["chose_none"], listed(p["dropped"]), listed(p["errors"])))
    bad = ["FAILED RUN: %d pick job%s did not end cleanly (%s), so the default install's numbers are not a result."
           % (unclean(n), "" if unclean(n) == 1 else "s", listed(p["errors"])), ""] if unclean(n) else []
    text = "\n".join(bad + [
        "Monot %s on the public eval set%s, run on %s (UTC) on %s, %s."
        % (n["version"], " as %s sessions" % agent if agent else "", n["date"], n["platform"],
           "picks by %s" % p["model"] if p["ran"] else "no picks"),
        "", "The set: %d repos, %d sessions, %d memories, %d cases, %d handoff pairs%s."
        % (s["repos"], s["sessions"], s["memories"], s["cases"], s["handoff_pairs"],
           ", and %d crowd memories in each repo" % s["crowd"] if s.get("crowd") else ""),
        "", "| Number | Gate alone | Default install: gate, picks and habit list | What is counted |", "|---|---|---|---|"]
        + ["| %s | %s | %s | %s |" % (k, gate[k], default[k], what[k]) for k in gate] + ["", picks])
    return text.replace("Claude", agent) if agent else text


def main(argv=None, root=SET):
    p = argparse.ArgumentParser(description="Replays the public eval set through the monot binary.")
    p.add_argument("--binary", default=harness.BINARY, help="the monot binary (default: target/release/monot)")
    p.add_argument("--json", metavar="OUT", help="also write the numbers to OUT as one JSON object")
    p.add_argument("--no-picks", action="store_true", help="replay the gate alone: no model call and no network")
    p.add_argument("--codex", action="store_true",
                   help="replay the set as Codex sessions; picks call your own `codex`, and the numbers go to "
                        "RESULTS-codex.md and result-codex.json in eval/public/")
    p.add_argument("--opencode", action="store_true", help="replay the set as OpenCode sessions; needs --no-picks")
    p.add_argument("--crowd", metavar="N", type=int, default=0,
                   help="add the first N crowd memories (0 to %d) to each repo" % CROWD_MAX)
    p.add_argument("--cases", metavar="OUT", help="also write one JSON line per case to OUT")
    args = p.parse_args(argv)
    if not 0 <= args.crowd <= CROWD_MAX:
        p.error("--crowd takes 0 to %d" % CROWD_MAX)
    if args.opencode and (args.codex or not args.no_picks):
        p.error("--opencode takes --no-picks and no --codex: only a running OpenCode server makes the model call of a pick")
    binary = os.path.abspath(args.binary)
    if not os.path.isfile(binary):
        sys.exit('no binary at %s; run cargo build --release --locked, or pass an installed one: --binary "$(command -v monot)"' % binary)
    version = subprocess.run([binary, "version"], capture_output=True, text=True).stdout.strip()
    memories, sessions = load(root)
    with tempfile.TemporaryDirectory() as folder:
        if args.codex:
            args.json = args.json or (None if args.crowd else os.path.join(root, "result-codex.json"))
            sessions = as_codex(sessions, folder, None if args.no_picks else codex_account(codex_auth()))
        elif args.opencode:
            sessions = as_opencode(sessions, folder)
        crowd = crowd_memories(root, args.crowd, sessions[0]["first"], os.path.join(folder, "crowd"))
        placed = {**memories, **crowd}
        default, began = None, time.time()
        if not args.no_picks:
            default = replay(binary, placed, sessions, root, picks=True, codex=args.codex)
        seconds = round(time.time() - began)
        gate = replay(binary, placed, sessions, root, codex=args.codex, opencode=args.opencode)
        n = numbers(version, memories, sessions, gate, default, seconds, args.crowd)
    if args.codex or args.opencode:
        n["coding_agent"] = "codex" if args.codex else "opencode"
    print(table(n))
    if unclean(n):
        sys.exit("%d pick job(s) did not end cleanly%s" % (unclean(n), "; wrote no file to %s" % args.json if args.json else ""))
    if args.json:
        with open(args.json, "w") as fh:
            json.dump(n, fh, indent=2)
            fh.write("\n")
    if args.cases:
        with open(args.cases, "w") as fh:
            fh.writelines(json.dumps(line) + "\n" for line in case_lines(sessions, default or gate))
    if args.codex and not args.crowd:
        with open(os.path.join(root, "RESULTS-codex.md"), "w") as fh:
            fh.write(table(n) + "\n")


if __name__ == "__main__":
    main()

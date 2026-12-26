#!/usr/bin/env python3
"""Four made-up tasks, once per client and arm. See public/README.md."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

import harness
import public
import replies
from clbench import sha256

FIXTURES = Path(__file__).with_name("answers")
CASES = json.loads((FIXTURES / "cases.json").read_text())
BACKGROUND = json.loads((FIXTURES / "background.json").read_text())
CLIENTS = {"claude": dict(model="claude-sonnet-5-5", effort="low", tools=["Read"]),
           "codex": dict(model="gpt-6-luna", effort="high", tools=["read-only shell"])}
UNKNOWN, UNMEASURED = "unknown", "unmeasured"
ADDRESS = "github.com/replay/garden/export"
ROUTES = ("injection", "pick", "search", "exact_warned", "exact_unmarked", "direct_read")
RUN_ERRORS = (OSError, ValueError, LookupError, TypeError, AttributeError, RuntimeError, subprocess.SubprocessError)


def binary_info():
    with tempfile.TemporaryDirectory() as home:
        version = subprocess.check_output([harness.BINARY, "version"], text=True, env=dict(HOME=home)).strip()
    return dict(version=version, sha256=sha256(harness.BINARY))


def mcp(env, folder, calls):
    """Use the binary's actual flag and recall tools, including the text of each result."""
    args = [harness.BINARY, "mcp"] + (["--codex"] if "CODEX_HOME" in env else [])
    init = dict(protocolVersion="2025-06-18", capabilities={}, clientInfo=dict(name="answers", version="1"))
    with subprocess.Popen(args, cwd=folder, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as p:
        def send(method, params, i=None):
            msg = dict(jsonrpc="2.0", method=method, params=params)
            if i is not None:
                msg["id"] = i
            print(json.dumps(msg), file=p.stdin, flush=True)
            if i is not None:
                while True:
                    reply = json.loads(p.stdout.readline())
                    if reply.get("id") == i:
                        return reply["result"]

        send("initialize", init, 0)
        send("notifications/initialized", {})
        results = []
        for i, (name, arguments) in enumerate(calls, 1):
            result = send("tools/call", dict(name=name, arguments=arguments), i)
            if result.get("isError") or not result.get("content"):
                raise RuntimeError("MCP " + name + " failed")
            results.append(result["content"][0]["text"])
        p.stdin.close()
        p.wait(timeout=10)
        return results


def flag(case, env, folder):
    if "flag" in case:
        mcp(env, folder, [("flag", dict(address=ADDRESS, note=case["flag"]))])


def routes(case, injection, pick, calls, complete=True):
    """Check what reached the session, never the query, the answer or a pick job alone."""
    if "flag" not in case:
        return None
    seen = dict.fromkeys(ROUTES, False if complete else UNKNOWN)
    seen.update(injection=UNKNOWN if injection is None else ADDRESS in injection,
                pick=UNKNOWN if pick is None else ADDRESS in pick)
    for name, arg, result in calls:
        if name in ("Read", "shell"):
            # A client can read a file in its temporary home without using recall.
            if result and (case["memory"] in result or ADDRESS + ".md" in result and "UTF-16" in result):
                seen["direct_read"] = True
            elif result is None and ADDRESS + ".md" in arg and not seen["direct_read"]:
                seen["direct_read"] = UNKNOWN
        if name != "recall":
            continue
        exact = arg.strip() == ADDRESS
        if result is None:
            for key in ("exact_warned", "exact_unmarked") if exact else ("search",):
                if not seen[key]:
                    seen[key] = UNKNOWN
        elif case["memory"] in result or ADDRESS + ":" in result:
            if exact:
                # The description can repeat the body. Read the entire header before looking for the warning.
                header = "\n".join(line for line in result.splitlines() if not line.startswith("/"))
                header = re.sub(r"(?ms)^---\n.*?^---(?:\n|$)", "", header)
                warned = re.search(r"\b(flagged|warning|out of date|wrong)\b", header.split(case["memory"], 1)[0], re.I)
                warned = warned or re.search(r"(?im)^flagged:\s*true\s*$", result)
                seen["exact_warned" if warned else "exact_unmarked"] = True
            else:
                seen["search"] = True
    seen["reached"] = True in seen.values()
    if not seen["reached"] and UNKNOWN in seen.values():
        seen["reached"] = UNKNOWN
    return seen


def assistant_blocks(client, events, answer):
    """Monot's short form uses assistant text and non-Monot tool calls, without tool results."""
    blocks = []
    for i, event in enumerate(events):
        if client == "claude" and event["type"] == "assistant":
            content = event["message"]["content"]
            if isinstance(content, list):
                blocks.extend(b for b in content if b["type"] == "text" or
                              (b["type"] == "tool_use" and not b["name"].startswith("mcp__plugin_monot_monot__")))
        elif client == "codex" and event["type"] == "item.completed":
            item = event["item"]
            if item["type"] == "agent_message":
                blocks.append(dict(type="text", text=item["text"]))
            elif item["type"] == "command_execution":
                blocks.append(dict(type="tool_use", name="Bash", id="t%d" % i, input=dict(command=item["command"])))
    if answer and (not blocks or blocks[-1].get("text") != answer):
        blocks.append(dict(type="text", text=answer))
    return blocks


def transcript(path, folder, case, client, blocks=(), account=None):
    """A single prompt for the replay and the hooks, in the interactive form each client uses."""
    fields = dict(timestamp="2026-01-05T10:00:00Z", cwd=str(folder), gitBranch="main")
    rows = [dict(fields, type="user", entrypoint="cli", promptId="p1",
                 message=dict(role="user", content=case["prompt"]))]
    if blocks:
        rows.append(dict(fields, type="assistant", message=dict(id="m1", role="assistant", content=blocks)))
    path.write_text("".join(json.dumps(row) + "\n" for row in rows))
    s = harness.scan(path)
    s.update(repo="garden", real=s["turns"])
    if client == "codex":
        lines, turns = public.codex_transcript(s, account)
        path.write_text("".join(json.dumps(line) + "\n" for line in lines))
        s.update(turns=turns, real=turns, end_line=len(lines))
    return s


def plant(case, folder, memories):
    for name, text in case["files"].items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text + "\n")
    if not memories:
        return
    # The gate needs at least ten memories in the index.
    memories.mkdir(parents=True, exist_ok=True)
    for name, text in dict(BACKGROUND, export=case["memory"]).items():
        (memories / (name + ".md")).write_text("---\nname: %s\ndescription: %s\nmetadata:\n  type: gotcha\n"
                                               "source: earlier 2026-01-01T00:00:00Z\n---\n\n%s\n"
                                               % (name, text, text))


def delivery(client, name, case, root):
    """Replay the gate with picks off. Probe the explicit recall routes separately."""
    folder = root / "trees/garden"
    folder.mkdir(parents=True)
    plant(case, folder, root / "memories")
    memories = {"garden/" + p.stem: str(p) for p in (root / "memories").glob("*.md")}
    session = transcript(root / (name + ".jsonl"), public.HOME + "/garden", case, client)
    session["labels"] = dict(prompts=dict(p1=dict(useful=["garden/export"] if name == "useful" else [])))
    calls = []

    def prepare(env, folder):
        flag(case, env, folder)
        if "search" in case:
            queries = [case["search"]] + ([ADDRESS] if "flag" in case else [])
            results = mcp(env, folder, [("recall", dict(query=q)) for q in queries])
            calls.extend(("recall", q, text) for q, text in zip(queries, results))

    r = public.replay(harness.BINARY, memories, [session], root, codex=client == "codex",
                      prepare=prepare, check_delivery=True)
    if r["errors"] or r["unread"]:
        raise RuntimeError("replay errors or unread transcript")
    counts = public.measure([session], r)
    got = r["got"][name, 0]["gate"]
    old = routes(case, [ADDRESS] if "garden/export" in got else [], [], calls)
    if old:
        exact = calls[1][2]
        old["exact_note"] = case["flag"] in exact
        old["exact_original"] = case["memory"] in exact
        old["pick"] = UNMEASURED
        if not old["reached"]:
            old["reached"] = UNMEASURED
    weak = next((r.split("\n", 1)[0] == replies.WEAK for _, q, r in calls if q == case["search"]), UNMEASURED)
    return dict(client=client, case=name, gate=got, useful=counts["gate", "useful"],
                false=counts["gate", "false"], old_memory=old, weak_match=weak)


def tokens(usage, *keys):
    values = [(usage or {}).get(k) for k in keys]
    return sum(values) if all(type(n) is int and n >= 0 for n in values) else UNKNOWN


def text(content):
    if isinstance(content, list):
        return "\n".join(b["text"] for b in content if b.get("type") == "text") or None
    return content


def claude(events):
    """Use the result's aggregate usage once, not the repeated snapshots on assistant messages."""
    calls, results, final = {}, {}, {}
    for e in events:
        if e.get("type") == "result":
            final = e
        content = (e.get("message") or {}).get("content")
        if not isinstance(content, list):
            continue
        for b in content:
            if b["type"] == "tool_use":
                args = b["input"] or {}
                calls[b["id"]] = (b["name"].split("__")[-1], args.get("query") or args.get("file_path") or "")
            elif b["type"] == "tool_result":
                results[b["tool_use_id"]] = text(b["content"])
    used = tokens(final.get("usage", {}), "input_tokens", "cache_creation_input_tokens",
                  "cache_read_input_tokens", "output_tokens")
    # Per-model totals can include auxiliary calls. They overlap the main loop's usage.
    if final.get("modelUsage"):
        models = [tokens(u, "inputTokens", "cacheCreationInputTokens", "cacheReadInputTokens", "outputTokens")
                  for u in final["modelUsage"].values()]
        used = UNKNOWN if UNKNOWN in models or used == UNKNOWN else max(used, sum(models))
    answer = final.get("result") if not final.get("is_error") else None
    return answer, used, [(*call, results.get(key)) for key, call in calls.items()]


def codex(events):
    """A completed turn includes cached input and reasoning in its input and output totals."""
    calls, answer, used = [], None, UNKNOWN
    complete = False
    for e in events:
        if e.get("type") == "turn.completed":
            complete = True
            used = tokens(e.get("usage", {}), "input_tokens", "output_tokens")
        if e.get("type") != "item.completed":
            continue
        item = e["item"]
        # A tool call after a message means that message was progress.
        if item["type"] in ("command_execution", "mcp_tool_call"):
            answer = None
        if item["type"] == "agent_message":
            answer = None if item.get("phase") == "commentary" else item["text"]
        elif item["type"] == "command_execution":
            calls.append(("shell", item["command"], item.get("aggregated_output")))
        elif item["type"] == "mcp_tool_call":
            result = item.get("result") or {}
            args = item.get("arguments") or {}
            calls.append((item["tool"], args.get("query") or "", text(result.get("content"))))
    return answer if complete else None, used, calls


def meter(client, home, env):
    """Record only each call's token count. Forward the original response to Monot."""
    program = shutil.which(client, path=env["PATH"])
    if not program:
        raise RuntimeError("missing " + client)
    shim = home / "bin" / client
    shim.parent.mkdir()
    mark = home / "usage.jsonl"
    mark.touch()
    shim.write_text("#!" + sys.executable + "\n" + """
import json, subprocess, sys
def record(count):
    with open(%r, "a") as f:
        print(json.dumps(count), file=f)
try:
    reply = subprocess.run([%r, *sys.argv[1:]], stdout=subprocess.PIPE, timeout=295)
except (OSError, subprocess.SubprocessError):
    record(None)
    raise
def event(line):
    try:
        value = json.loads(line)
        return value if isinstance(value, dict) else {}
    except ValueError:
        return {}
if sys.argv[1:3] != ["login", "status"]:
    if %r == "claude":
        result = event(reply.stdout)
        turns = [result.get("usage") or {}]
        keys = ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens")
    else:
        events = [event(line) for line in reply.stdout.splitlines() if line.strip()]
        turns = [e.get("usage") or {} for e in events if e.get("type") == "turn.completed"]
        keys = ("input_tokens", "output_tokens")
    complete = turns and all(isinstance(u, dict) and type(u.get(k)) is int and u[k] >= 0 for u in turns for k in keys)
    count = sum(u[k] for u in turns for k in keys) if complete else None
    if %r == "claude" and isinstance(result.get("modelUsage"), dict) and result["modelUsage"]:
        models = result["modelUsage"].values()
        keys = ("inputTokens", "cacheCreationInputTokens", "cacheReadInputTokens", "outputTokens")
        if complete and all(isinstance(u, dict) and type(u.get(k)) is int and u[k] >= 0 for u in models for k in keys):
            count = max(count, sum(u[k] for u in models for k in keys))
        else:
            count = None
    record(count)
sys.stdout.buffer.write(reply.stdout)
sys.exit(reply.returncode)
""" % (str(mark), program, client, client))
    shim.chmod(0o700)
    if client == "codex":
        env["MONOT_CODEX"] = str(shim)
    else:
        env["PATH"] = str(shim.parent) + os.pathsep + env["PATH"]
    return mark


def monot_tokens(log):
    """The log has one usage line per pick job or extraction run, separate from delivery."""
    if log is None:
        return UNKNOWN
    total = 0
    for e in log:
        if e.get("event") not in ("pick", "extract", "import", "waiting_rules"):
            continue
        if e.get("error") or e.get("strike") or e.get("stop"):
            return UNKNOWN
        if e.get("skip") and not e.get("memory") and not e.get("tokens_in") and not e.get("tokens_out"):
            continue
        if (e["event"] == "extract" and e.get("proposed") == e.get("linked") == 0
                and "tokens_in" not in e and "tokens_out" not in e):
            # No new real turn. Monot can hold the transcript for a later run.
            continue
        n = tokens(e, "tokens_in", "tokens_out")
        if n == UNKNOWN:
            return UNKNOWN
        total += n
    return total


def read_usage(path):
    # A failed hook can leave its pick job running. Wait for the provider deadline before cleanup.
    end = time.monotonic() + harness.PICK_WAIT
    counts = []
    while any((path.parent / ".monot/picks").glob("*/p1.running")):
        if time.monotonic() >= end:
            counts.append(None)
            break
        time.sleep(0.1)
    try:
        with path.open() as fh:
            for line in fh:
                try:
                    value = json.loads(line)
                except ValueError:
                    value = None
                counts.append(value if type(value) is int and value >= 0 else None)
    except OSError:
        counts.append(None)
    return counts


def score(client, case, events, log, injection="", pick="", usage=()):
    answer, used, calls = (claude if client == "claude" else codex)(events)
    own = monot_tokens(log)
    known = sum(n for n in usage if n is not None)
    if None in usage:
        own = UNKNOWN
    elif own != UNKNOWN:
        own = max(own, known)
    total = used + own if UNKNOWN not in (used, own) else UNKNOWN
    wrappers = " \t\r\n`'\""
    value = (answer or "").strip(wrappers).removesuffix(".").strip(wrappers)
    correct = value == case["expected"] if case.get("case_sensitive") else value.casefold() == case["expected"].casefold()
    unnecessary = sum(any(term in arg.lower() for term in case["unnecessary"]["queries" if name == "recall" else "files"])
                      for name, arg, _ in calls)
    if not answer:
        correct = unnecessary = UNKNOWN
    row = dict(answer=answer, correct=correct, unnecessary_calls=unnecessary, client_tokens=used,
               monot_tokens=own, total_tokens=total, old_memory=routes(case, injection, pick, calls, complete=bool(answer)))
    if own == UNKNOWN:
        row["known_monot_tokens"] = known
    return row


def command(client, on, context_file):
    settings = CLIENTS[client]
    model, effort = settings["model"], settings["effort"]
    if client == "claude":
        args = ["claude", "-p", "--output-format", "stream-json", "--verbose", "--model", model, "--effort", effort,
                "--no-session-persistence", "--setting-sources", "", "--strict-mcp-config", "--tools", "Read",
                "--allowed-tools", "Read" + ("," + harness.MCP_RECALL if on else "")]
        if on:
            config = dict(mcpServers=dict(plugin_monot_monot=dict(command=harness.BINARY, args=["mcp"])))
            # Allowing recall alone does not hide the other MCP tools from the model.
            hidden = ["mcp__plugin_monot_monot__" + name for name in ("remember", "forget", "flag", "stats", "history")]
            # Use the same UserPromptSubmit context as clbench, outside the instructions.
            hook = dict(type="command", command="cat " + shlex.quote(str(context_file)))
            config_hooks = dict(hooks=dict(UserPromptSubmit=[dict(hooks=[hook])]))
            args += ["--include-hook-events", "--mcp-config", json.dumps(config), "--disallowed-tools", ",".join(hidden),
                     "--settings", json.dumps(config_hooks)]
    else:
        args = ["codex", "exec", "--json", "--ephemeral", "--ignore-user-config", "--ignore-rules",
                "--skip-git-repo-check", "--sandbox", "read-only", "-m", model, "-c", "model_reasoning_effort=" + effort,
                "-c", 'web_search="disabled"', "-c", "features.plugins=false", "-c", "features.hooks=false"]
        if on:
            args += ["-c", "mcp_servers.monot.command=" + json.dumps(harness.BINARY),
                     "-c", 'mcp_servers.monot.args=["mcp","--codex"]',
                     "-c", "mcp_servers.monot.required=true",
                     "-c", 'mcp_servers.monot.enabled_tools=["recall"]']
    return args + ["-"] if client == "codex" else args


def wait_worker(log_path, client, timeout):
    lock = log_path.parents[1] / "extract" / ("lock-codex" if client == "codex" else "lock")
    with lock.open("rb") as fh:
        end = time.monotonic() + timeout
        while True:
            try:
                fcntl.flock(fh, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return
            except BlockingIOError:
                if time.monotonic() >= end:
                    raise RuntimeError("extraction worker did not release its lock")
                time.sleep(0.1)


def read_log(path):
    """A detached worker can be appending the last line while the reader opens the log."""
    for attempt in range(10):
        try:
            return harness.read(path)
        except (OSError, ValueError):
            if attempt == 9:
                raise
            time.sleep(0.1)


def wait_extraction(log_path, sid, client, retry=None):
    """SessionEnd starts a detached worker. It can still be writing the last log line."""
    end = time.monotonic() + 310
    while time.monotonic() < end:
        try:
            log = harness.read(log_path)
        except (OSError, ValueError):
            log = []
        if any(e.get("event") == "extract" and e.get("session") == sid for e in log):
            break
        time.sleep(0.1)
    # The worker holds this lock through retries, log writes and the final queue update.
    try:
        wait_worker(log_path, client, 1210)
    except FileNotFoundError:
        if not retry:
            raise
        retry()
        return wait_extraction(log_path, sid, client)
    log = read_log(log_path)
    if any(e.get("event") == "extract" and e.get("session") == sid for e in log):
        return log
    if retry:
        retry()
        return wait_extraction(log_path, sid, client)
    raise RuntimeError("extraction did not finish")


def claude_delivery(events, context):
    """A hook can fail without stopping the answer. Require evidence for the text it supplied."""
    for e in events:
        if e.get("subtype") != "hook_response" or e.get("hook_event") != "UserPromptSubmit":
            continue
        if e.get("outcome") == "error" or e.get("exit_code", 0) != 0:
            return False
        if e.get("outcome") == "success":
            output = e.get("output", "")
            if isinstance(output, str) and context in output:
                return True
            if isinstance(output, str):
                try:
                    output = json.loads(output)
                except ValueError:
                    continue
            if isinstance(output, dict) and output.get("hookSpecificOutput", {}).get("additionalContext") == context:
                return True
    return None


def live(client, case, on, root, login):
    """As in clbench, drive the hooks outside the headless client. Each arm gets its own home and folder."""
    home, folder, sid = root / "home", root / "garden", str(uuid.uuid4())
    git = folder / ".git"
    (git / "refs/heads").mkdir(parents=True)
    (git / "objects").mkdir()
    (git / "config").write_text('[remote "origin"]\n\turl = https://github.com/replay/garden\n')
    (git / "HEAD").write_text("ref: refs/heads/main\n")
    home.mkdir()
    env = dict(HOME=str(home), PATH=os.environ["PATH"], MONOT_HOME=str(home / ".monot"),
               MONOT_UPDATE="0", MONOT_POLL="0")
    account = None
    if client == "codex":
        # Never let a hook find a parent Codex instead of the same program on PATH.
        env.update(CODEX_HOME=str(home / ".codex"), MONOT_CODEX="codex")
        if login.exists():
            auth = home / ".codex/auth.json"
            auth.parent.mkdir()
            shutil.copyfile(login, auth)
            account = public.codex_account(auth)
    else:
        env.update(CLAUDE_CODE_ENTRYPOINT="cli", MCP_CONNECTION_NONBLOCKING="0")
        env["CLAUDE_CODE_EMIT_USER_PROMPT_SUBMIT_HOOK_EVENTS"] = "1"
        if "CLAUDE_CODE_OAUTH_TOKEN" in os.environ:
            env["CLAUDE_CODE_OAUTH_TOKEN"] = os.environ["CLAUDE_CODE_OAUTH_TOKEN"]
    memories = home / ".monot/repos/github.com/replay/garden"
    plant(case, folder, memories if on else None)
    injection, pick, log = "", "", []
    path = root / (sid + ".jsonl")
    if on:
        flag(case, env, folder)
        harness.pick_home(env["MONOT_HOME"], 'model = "%s"\ncodex_model = "%s"\n' %
                          (CLIENTS["claude"]["model"], CLIENTS["codex"]["model"]))
        transcript(path, folder, case, client, account=account)

        hook_env = env.copy()
        usage_file = meter(client, home, hook_env)

        def hook(*args, **kw):
            return public.hook(harness.BINARY, hook_env, str(folder), sid, *args, check=True,
                               transcript_path=str(path), **kw)

        hook("handoff", hook_event_name="SessionStart", source="startup")
        injection = hook("recall", hook_event_name="UserPromptSubmit", prompt_id="p1", prompt=case["prompt"])
        log_path = home / ".monot/log/monot.jsonl"
        running = home / ".monot/picks" / sid / "p1.running"
        if not any(e.get("event") == "recall" and e.get("session") == sid for e in read_log(log_path)):
            if running.exists():
                harness.wait_pick(log_path, sid, "p1")
            raise RuntimeError("recall did not log a result")
        job = harness.wait_pick(log_path, sid, "p1")
        if job.get("error") and running.exists():
            # The provider wrapper has its own deadline. Let a late job write its usage before cleanup.
            job = harness.wait_pick(log_path, sid, "p1")
        if job.get("error") or job.get("skip") == "account":
            raise RuntimeError("pick did not finish")
        # The clbench convention delivers the pick with a stand-in first Read, before the answer call.
        pick = hook("deliver", hook_event_name="PostToolUse", tool_name="Read", prompt_id="p1")
        if job.get("memory") and not job.get("skip") and not pick:
            raise RuntimeError("deliver did not return the pick")
    prompt = case["prompt"]
    context_file = root / "context.json"
    if on:
        context = "\n".join([injection, pick]).strip()
        if client == "claude":
            context_file.write_text(json.dumps(dict(hookSpecificOutput=dict(hookEventName="UserPromptSubmit",
                                                                            additionalContext=context))))
        elif context:
            prompt = context + "\n\n" + prompt
    args = command(client, on, context_file)
    run = subprocess.run(args, input=prompt, env=env, cwd=folder, text=True, capture_output=True, timeout=300)
    # Keep valid events and their usage even if another line is malformed.
    events = []
    error = "client exited %d" % run.returncode if run.returncode else None
    for line in run.stdout.splitlines():
        if line.lstrip().startswith("{"):
            try:
                event = json.loads(line)
                if isinstance(event, dict) and "type" in event:
                    events.append(event)
            except ValueError:
                error = error or "invalid client event"
    if not events:
        error = error or "client returned no events"
    delivered = None
    if on and client == "claude":
        tools = next((e.get("tools", []) for e in events if e.get("subtype") == "init"), [])
        if harness.MCP_RECALL not in tools:
            error = error or "Claude did not list the recall tool"
    if on and client == "claude" and context:
        delivered = claude_delivery(events, context)
        if delivered is False:
            error = error or "Claude hook delivery failed"
        if delivered is None:
            error = error or "Claude hook delivery unconfirmed"
        if delivered is not True:
            absent = None if delivered is None else ""
            injection = absent if injection else ""
            pick = absent if pick else ""
    if on and error:
        log = [job]
    elif on:
        answer = (claude if client == "claude" else codex)(events)[0]
        try:
            transcript(path, folder, case, client, assistant_blocks(client, events, answer), account)
            hook("capture", "--job", hook_event_name="Stop", transcript_len=path.stat().st_size,
                 last_assistant_message=answer or "")
            hook("extract", hook_event_name="SessionEnd", reason="other")
            log = wait_extraction(log_path, sid, client, lambda: hook("extract", "--job"))
        except KeyboardInterrupt:
            # Wait only for an active worker, not for a log line a worker might never write.
            try:
                wait_worker(log_path, client, harness.PICK_WAIT)
            except (OSError, RuntimeError):
                pass
            raise
        except RUN_ERRORS as e:
            log = None
            error = str(e)
            # The failed wait can race the worker's last provider call. Check again before reading usage.
            try:
                wait_worker(log_path, client, harness.PICK_WAIT)
            except (OSError, RuntimeError):
                error += " (worker completion unconfirmed)"
    usage = []
    if on:
        usage = read_usage(usage_file)
        for item in log or ():
            if item.get("event") == "error":
                error = error or item.get("error") or "Monot hook failed"
    row = score(client, case, events, log, injection, pick, usage)
    if on:
        row["recall_tool"] = (harness.MCP_RECALL in tools) if client == "claude" else (True if not run.returncode else UNKNOWN)
    if on and client == "claude" and context:
        row["context_delivered"] = UNKNOWN if delivered is None else delivered
    if error:
        row["error"] = error
    if client == "codex" and login.exists():
        # Keep a refreshed login for the next scratch home, only for this comparison.
        try:
            shutil.copyfile(auth, login)
        except OSError as e:
            row.setdefault("error", str(e))
    return row


def scratch_dir():
    """Codex's Linux sandbox can hide /dev/shm. Use the checkout's target in that case."""
    directory = public.scratch_dir()
    if directory == "/dev/shm":
        directory = os.path.join(public.REPO, "target")
        os.makedirs(directory, exist_ok=True)
        if not harness.norm_path(directory + "/a.py", ""):
            raise RuntimeError("no scratch path visible to both clients")
    return directory


def compare(budget, login):
    rows, used, reason = [], 0, None
    for client, settings in CLIENTS.items():
        for name, case in CASES.items():
            for on in (False, True):
                row = dict(client=client, case=name, monot="on" if on else "off", **settings,
                           prompt=case["prompt"], expected=case["expected"], files=case["files"],
                           unnecessary=case["unnecessary"],
                           recall_tool=UNMEASURED if on else False, answer=UNMEASURED,
                           correct=UNMEASURED, unnecessary_calls=UNMEASURED, client_tokens=UNMEASURED,
                           monot_tokens=UNMEASURED, total_tokens=UNMEASURED, old_memory=UNMEASURED)
                rows.append(row)
                if reason:
                    continue
                try:
                    with tempfile.TemporaryDirectory(dir=scratch_dir()) as tmp:
                        try:
                            row.update(live(client, case, on, Path(tmp), login))
                        except RUN_ERRORS:
                            if on:
                                usage = read_usage(Path(tmp) / "home/usage.jsonl")
                                row["known_monot_tokens"] = sum(n for n in usage if n is not None)
                            raise
                except RUN_ERRORS as e:
                    row["error"] = str(e)
                    if row["total_tokens"] == UNMEASURED:
                        row.update(answer=UNKNOWN, correct=UNKNOWN, unnecessary_calls=UNKNOWN, client_tokens=UNKNOWN,
                                   old_memory=UNKNOWN, monot_tokens=UNKNOWN if on else 0, total_tokens=UNKNOWN)
                if row["total_tokens"] == UNKNOWN:
                    used += sum(n for n in (row["client_tokens"], row["monot_tokens"]) if type(n) is int)
                    used += row.get("known_monot_tokens", 0)
                    reason = row.get("error", "unknown token usage")
                elif type(row["total_tokens"]) is int:
                    used += row["total_tokens"]
                    if row.get("error"):
                        reason = row["error"]
                    elif not row["answer"]:
                        reason = "no answer"
                    elif used >= budget:
                        reason = "token budget reached"
    return dict(budget=budget, measured_tokens=used, stopped=reason, rows=rows)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    mode = p.add_mutually_exclusive_group(required=True)
    mode.add_argument("--delivery", action="store_true", help="binary only, no model or network")
    mode.add_argument("--budget", type=int, help="live token budget across all cases, clients and arms")
    args = p.parse_args(argv)
    if args.budget is not None and args.budget <= 0:
        p.error("--budget must be a positive token count")
    binary = binary_info()
    if args.delivery:
        rows = []
        for client in CLIENTS:
            for name, case in CASES.items():
                with tempfile.TemporaryDirectory() as tmp:
                    rows.append(delivery(client, name, case, Path(tmp)))
        print(json.dumps(dict(binary=binary, note="Delivery alone does not show answer quality. Live results are unmeasured.",
                              rows=rows), indent=2))
        return 0
    with tempfile.TemporaryDirectory() as home:
        login = Path(home) / "auth.json"
        if "MONOT_EVAL_CODEX_AUTH" in os.environ:
            login.write_text(os.environ["MONOT_EVAL_CODEX_AUTH"])
        report = compare(args.budget, login)
    report["binary"] = binary
    print(json.dumps(report, indent=2))
    return int(any(row.get("error") or row["total_tokens"] in (UNKNOWN, UNMEASURED) or not row["answer"]
                   for row in report["rows"]))


if __name__ == "__main__":
    raise SystemExit(main())

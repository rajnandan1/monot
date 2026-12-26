import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import answers


def claude(answer, queries):
    calls, results = [], []
    for i, (query, result) in enumerate(queries):
        calls.append(dict(type="tool_use", id=str(i), name="mcp__monot__recall", input=dict(query=query)))
        results.append(dict(type="tool_result", tool_use_id=str(i), content=result))
    usage = dict(input_tokens=10, cache_creation_input_tokens=2, cache_read_input_tokens=3, output_tokens=5)
    return [dict(type="assistant", message=dict(content=calls, usage=usage)),
            dict(type="user", message=dict(content=results)), dict(type="result", result=answer, usage=usage)]


def codex(answer, queries):
    events = [dict(type="item.completed", item=dict(type="mcp_tool_call", tool="recall", arguments=dict(query=query),
                                                   result=dict(content=[dict(type="text", text=result)]) if result else None))
              for query, result in queries]
    if answer:
        events.append(dict(type="item.completed", item=dict(type="agent_message", text=answer)))
    return events + [dict(type="turn.completed", usage=dict(input_tokens=15, cached_input_tokens=3,
                                                           output_tokens=5, reasoning_output_tokens=2))]


class Score(unittest.TestCase):
    def test_incomplete_answers_leave_measurements_unknown(self):
        case = answers.CASES["outdated"]
        for client, events in (("claude", claude), ("codex", codex)):
            for data, tokens in [([], "unknown"), (events(None, []), 20), (events("UTF-8", [])[:-1], "unknown")]:
                with self.subTest(client=client, tokens=tokens):
                    row = answers.score(client, case, data, [])
                    self.assertIsNone(row["answer"])
                    self.assertEqual(row["correct"], "unknown")
                    self.assertEqual(row["unnecessary_calls"], "unknown")
                    self.assertEqual(row["total_tokens"], tokens)
                    old = row["old_memory"]
                    for route in ("search", "exact_warned", "exact_unmarked", "direct_read", "reached"):
                        self.assertEqual(old[route], "unknown")
                    self.assertIs(old["injection"], False)
                    self.assertIs(old["pick"], False)
            row = answers.score(client, case, events(None, [(case["search"], case["memory"])]), [])
            self.assertIs(row["old_memory"]["search"], True)
            self.assertIs(row["old_memory"]["reached"], True)
            wrong = answers.score(client, case, events("UTF-16", []), [])
            self.assertIs(wrong["correct"], False)
            self.assertEqual(wrong["unnecessary_calls"], 0)
            self.assertIs(wrong["old_memory"]["reached"], False)

    def test_codex_progress_is_not_a_final_answer(self):
        case = answers.CASES["outdated"]
        progress = codex("Check the test.", [])
        progress[0]["item"]["phase"] = "commentary"
        before_tool = codex("Check the test.", [])
        before_tool[1:1] = codex(None, [(case["search"], "No memory matches.")])[:-1]
        for data in (progress, before_tool):
            row = answers.score("codex", case, data, [])
            self.assertIsNone(row["answer"])
            self.assertEqual(row["correct"], "unknown")
            self.assertEqual(row["unnecessary_calls"], "unknown")
            self.assertEqual(row["old_memory"]["reached"], "unknown")
            self.assertEqual(row["total_tokens"], 20)

    def test_answers_and_usage(self):
        case = answers.CASES["outdated"]
        log = [dict(event="pick", tokens_in=3, tokens_out=2), dict(event="deliver", tokens_in=3, tokens_out=2),
               dict(event="extract", tokens_in=8, tokens_out=1, reasoning=1)]
        for client, events in (("claude", claude), ("codex", codex)):
            for answer, right in [("UTF-8", True), ("UTF-8.", True), (' "UTF-8." ', True), ("'utf-8'.", True),
                                  ("UTF-16", False), ("UTF-16 and UTF-8", False), ("Use UTF-8.", False),
                                  ("UTF-8..", False)]:
                row = answers.score(client, case, events(answer, []), log)
                self.assertEqual(row["correct"], right)
                self.assertEqual((row["client_tokens"], row["monot_tokens"], row["total_tokens"]), (20, 14, 34))
            wrapped = answers.score(client, answers.CASES["useful"], events("`TZ=UTC`", []), log)
            self.assertTrue(wrapped["correct"])
            self.assertFalse(answers.score(client, answers.CASES["useful"], events("tz=UTC", []), log)["correct"])
            for missing in ("input_tokens", "output_tokens"):
                data = events("UTF-8", [])
                del data[-1]["usage"][missing]
                self.assertEqual(answers.score(client, case, data, log)["total_tokens"], "unknown")
            missing = [dict(event="pick", tokens_in=1)]
            self.assertEqual(answers.score(client, case, events("UTF-8", []), missing)["total_tokens"], "unknown")

    def test_only_delivered_text_counts(self):
        case = answers.CASES["outdated"]
        old = case["memory"]
        address = answers.ADDRESS
        for client, events in (("claude", claude), ("codex", codex)):
            def seen(queries, injection="", pick=""):
                return answers.score(client, case, events("UTF-16", queries), [], injection, pick)["old_memory"]

            self.assertFalse(seen([(address, "No memory matches.")])["reached"])
            self.assertEqual(seen([(address, None)])["reached"], "unknown")
            self.assertTrue(seen([], injection=address)["injection"])
            self.assertTrue(seen([], pick=address)["pick"])
            self.assertTrue(seen([("export", address + ": " + old)])["search"])
            marked = seen([(address, "Warning: flagged as wrong\n---\n" + old)])
            self.assertTrue(marked["exact_warned"])
            self.assertFalse(marked["exact_unmarked"])
            self.assertTrue(seen([(address, "/scratch/export.md\n---\n" + old)])["exact_unmarked"])
            self.assertTrue(seen([(address, "/scratch/wrong-answers/export.md\n---\nname: wrong\n---\n" + old)])["exact_unmarked"])
            header = "/scratch/export.md\n\n---\nname: wrong\ndescription: " + old + "\n"
            self.assertTrue(seen([(address, header + "---\n\n" + old)])["exact_unmarked"])
            self.assertTrue(seen([(address, header + "flagged: true\n---\n\n" + old)])["exact_warned"])
            self.assertTrue(seen([(address, header + "---\n\nWarning: flagged\n" + old)])["exact_warned"])

    def test_missing_query_or_arguments(self):
        case = answers.CASES["outdated"]
        for client, events in (("claude", claude), ("codex", codex)):
            data = events("UTF-8", [(None, case["memory"])])
            if client == "claude":
                data.insert(0, dict(type="user", message=dict(content="text")))
            row = answers.score(client, case, data, [])
            self.assertTrue(row["old_memory"]["search"])
        data[0]["item"]["arguments"] = None
        self.assertTrue(answers.score("codex", case, data, [])["old_memory"]["search"])

    def test_direct_read_of_old_memory(self):
        case = answers.CASES["outdated"]
        path = ".monot/repos/" + answers.ADDRESS + ".md"
        data = claude("UTF-8", [])
        data[0]["message"]["content"].append(dict(type="tool_use", id="r", name="Read", input=dict(file_path=path)))
        data[1]["message"]["content"].append(dict(type="tool_result", tool_use_id="r", content=case["memory"]))
        self.assertTrue(answers.score("claude", case, data, [])["old_memory"]["direct_read"])
        data = codex("UTF-8", [])
        data.insert(0, dict(type="item.completed", item=dict(type="command_execution", command="grep -r UTF-16 ~",
                                                             aggregated_output=path + ":UTF-16")))
        self.assertTrue(answers.score("codex", case, data, [])["old_memory"]["reached"])

    def test_codex_extraction_retry_uses_the_codex_worker(self):
        with patch.object(answers.harness.subprocess, "run") as run:
            answers.harness.run_hook("monot", dict(CODEX_HOME="scratch"), "garden", ("extract", "--job"), {})
        self.assertEqual(run.call_args[0][0], ("monot", "extract", "--job", "--codex"))

    def test_explicit_zero_usage(self):
        self.assertEqual(answers.monot_tokens([dict(event="pick", tokens_in=0, tokens_out=0)]), 0)
        self.assertEqual(answers.monot_tokens([dict(event="pick", skip="cap", tokens_in=0, tokens_out=0)]), 0)
        for held in (True, False):
            self.assertEqual(answers.monot_tokens([dict(event="extract", proposed=0, linked=0, held=held)]), 0)
        self.assertEqual(answers.monot_tokens([dict(event="extract", tokens_in=1, proposed=0, linked=0)]), "unknown")
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(PATH="/usr/bin:/bin")
            count = answers.meter("true", Path(tmp), env)
            self.assertEqual(answers.read_usage(count), [])

    def test_failed_hook_is_not_silent(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(subprocess.CalledProcessError):
                answers.public.hook("/usr/bin/false", dict(HOME=tmp), tmp, "s", "recall", check=True)

    def test_hook_delivery_needs_confirmation(self):
        context = "Old memory\n" + answers.ADDRESS
        output = json.dumps(dict(hookSpecificOutput=dict(additionalContext=context)))
        event = dict(subtype="hook_response", hook_event="UserPromptSubmit", outcome="success", output=output)
        self.assertTrue(answers.claude_delivery([event], context))
        self.assertFalse(answers.claude_delivery([dict(event, outcome="error")], context))
        self.assertIsNone(answers.claude_delivery([], context))
        old = answers.routes(answers.CASES["outdated"], None, "", [])
        self.assertEqual(old["reached"], "unknown")

    def test_claude_auxiliary_usage_counts_once(self):
        data = claude("UTF-8", [])
        data[-1]["modelUsage"] = dict(main=dict(inputTokens=10, cacheCreationInputTokens=2,
                                               cacheReadInputTokens=3, outputTokens=5),
                                      other=dict(inputTokens=8, cacheCreationInputTokens=0,
                                                 cacheReadInputTokens=0, outputTokens=1))
        self.assertEqual(answers.claude(data)[1], 29)
        del data[-1]["modelUsage"]["other"]["outputTokens"]
        self.assertEqual(answers.claude(data)[1], "unknown")

    def test_claude_has_the_recall_tool_named_in_the_hook(self):
        args = answers.command("claude", True, "context")
        servers = json.loads(args[args.index("--mcp-config") + 1])["mcpServers"]
        self.assertIn("plugin_monot_monot", servers)
        self.assertIn(answers.harness.MCP_RECALL, args[args.index("--allowed-tools") + 1])
        hidden = args[args.index("--disallowed-tools") + 1].split(",")
        self.assertEqual({name.split("__")[-1] for name in hidden}, {"remember", "forget", "flag", "stats", "history"})
        self.assertNotIn(answers.harness.MCP_RECALL, hidden)
        settings = json.loads(args[args.index("--settings") + 1])
        self.assertIn("--include-hook-events", args)
        self.assertIn("UserPromptSubmit", settings["hooks"])
        self.assertNotIn("--append-system-prompt", args)
        self.assertFalse(any("developer_instructions" in arg for arg in answers.command("codex", True, "context")))
        self.assertIn("mcp_servers.monot.required=true", answers.command("codex", True, "context"))

    def test_extraction_keeps_intermediate_text_and_file_calls_once(self):
        case = answers.CASES["outdated"]
        for client, events in (("claude", claude), ("codex", codex)):
            data = events("UTF-8", [("export", "result")])
            if client == "claude":
                data[0]["message"]["content"].extend([
                    dict(type="text", text="Check the test."),
                    dict(type="tool_use", id="r", name="Read", input=dict(file_path="tests/export.py")),
                    dict(type="text", text="UTF-8")])
            else:
                data.insert(0, dict(type="item.completed", item=dict(type="agent_message", text="Check the test.")))
                data.insert(1, dict(type="item.completed", item=dict(type="command_execution", command="cat tests/export.py")))
            blocks = answers.assistant_blocks(client, data, "UTF-8")
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "s.jsonl"
                answers.transcript(path, tmp, case, client, blocks)
                saved = path.read_text()
                self.assertEqual(saved.count("Check the test."), 1)
                self.assertEqual(saved.count("UTF-8"), 1)
                self.assertIn("cat tests/export.py" if client == "codex" else '"file_path": "tests/export.py"', saved)
                self.assertNotIn('"result"', saved)

    def test_a_question_that_memory_cannot_answer(self):
        case = answers.CASES["unanswerable"]
        # One of the four words of the search, so the match of the one memory is weak.
        self.assertEqual([w for w in answers.replies.terms(case["search"]) if w in case["memory"].lower()], ["days"])
        for text in [case["memory"], *case["files"].values()]:
            self.assertFalse(any(word in text.lower() for word in ("payment", "terms", "default")))
        for client, events in (("claude", claude), ("codex", codex)):
            self.assertTrue(answers.score(client, case, events("not recorded.", []), [])["correct"])
            row = answers.score(client, case, events("14", [(case["search"], "ok"), ("reminder days", "ok")]), [])
            self.assertFalse(row["correct"])
            self.assertEqual(row["unnecessary_calls"], 1)

    def test_unnecessary_calls_count_even_on_a_right_answer(self):
        for name, path in [("useful", "diagnosis.txt"), ("irrelevant", "export.txt")]:
            case = answers.CASES[name]
            for client, events in (("claude", claude), ("codex", codex)):
                data = events(case["expected"], [("export encoding", "ok")] if name == "irrelevant" else [])
                if client == "claude":
                    data[0]["message"]["content"].append(dict(type="tool_use", id="r", name="Read", input=dict(file_path=path)))
                else:
                    data.insert(0, dict(type="item.completed", item=dict(type="command_execution", command="cat " + path)))
                row = answers.score(client, case, data, [])
                self.assertTrue(row["correct"])
                self.assertEqual(row["unnecessary_calls"], 1 if name == "useful" else 2)


@unittest.skipUnless(os.access(answers.harness.BINARY, os.X_OK), "needs cargo build --release, or MONOT_BINARY")
class Runner(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.calls = self.root / "calls"
        for client in answers.CLIENTS:
            program = self.root / client
            program.write_text("#!%s\n" % sys.executable + """
import json, os, shlex, sys
with open(%r, "a") as f:
    print(os.environ["HOME"], file=f)
if "login" in sys.argv:
    sys.exit()
if "--output-schema" in sys.argv:
    print("notice before JSON")
if "--json-schema" in sys.argv or "--output-schema" in sys.argv:
    if "--json-schema" in sys.argv:
        schema = sys.argv[sys.argv.index("--json-schema") + 1]
    else:
        schema = open(sys.argv[sys.argv.index("--output-schema") + 1]).read()
    key = next(iter(json.loads(schema)["properties"]))
    result = json.dumps({key: []})
elif "--system-prompt" in sys.argv:
    system = sys.argv[sys.argv.index("--system-prompt") + 1]
    result = json.dumps({"facts" if '"facts"' in system else "decisions": []})
else:
    print("notice before the answer")
    print(json.dumps(dict(diagnostic="notice")))
    if "--include-hook-events" in sys.argv and os.environ.get("CLAUDE_CODE_EMIT_USER_PROMPT_SUBMIT_HOOK_EVENTS") == "1":
        tools = ["Read"]
        if os.environ.get("MCP_CONNECTION_NONBLOCKING") == "0":
            tools.append("mcp__plugin_monot_monot__recall")
        print(json.dumps(dict(type="system", subtype="init", tools=tools)))
        settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])
        cmd = settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
        output = open(shlex.split(cmd)[1]).read()
        print(json.dumps(dict(type="system", subtype="hook_response", hook_event="UserPromptSubmit",
                              outcome="success", output=output)))
    if os.path.exists(%r):
        print("{incomplete")
    result = "TZ=UTC"
    if "codex" in sys.argv[0]:
        auth = os.path.join(os.environ["CODEX_HOME"], "auth.json")
        login = json.load(open(auth))
        with open(%r, "a") as f:
            print(login["refresh"], file=f)
        login["refresh"] += 1
        with open(auth, "w") as f:
            json.dump(login, f)
usage = dict(input_tokens=10, output_tokens=5, cache_creation_input_tokens=2, cache_read_input_tokens=3)
if os.path.exists(%r):
    del usage["output_tokens"]
if "--json-schema" in sys.argv and os.path.exists(%r):
    del usage["cache_read_input_tokens"]
if "--output-schema" in sys.argv and os.path.exists(%r):
    del usage["input_tokens"]
if "claude" in sys.argv[0]:
    models = {}
    if "--json-schema" in sys.argv and os.path.exists(%r):
        models = dict(main=dict(inputTokens=20, outputTokens=5, cacheReadInputTokens=3, cacheCreationInputTokens=2))
    print(json.dumps(dict(type="result", result=result, structured_output=json.loads(result) if result.startswith("{") else None,
                          is_error=False, usage=usage, modelUsage=models)))
else:
    print(json.dumps(dict(type="item.completed", item=dict(type="agent_message", text=result))))
    print(json.dumps(dict(type="turn.completed", usage=usage)))
if os.path.exists(%r):
    sys.exit(1)
""" % (str(self.calls), str(self.root / "malformed"), str(self.root / "refresh"), str(self.root / "missing"),
       str(self.root / "partial"), str(self.root / "codex-partial"), str(self.root / "auxiliary"), str(self.root / "failure")))
            program.chmod(0o755)

    def invoke(self, *args):
        env = dict(HOME=str(self.root), PATH=str(self.root) + os.pathsep + os.environ["PATH"],
                   MONOT_BINARY=answers.harness.BINARY,
                   MONOT_EVAL_CODEX_AUTH=json.dumps(dict(tokens=dict(account_id="made-up-account"), refresh=0)))
        return subprocess.run([sys.executable, answers.__file__, *args], env=env, text=True, capture_output=True, timeout=30)

    def check_binary(self, report):
        path = answers.harness.BINARY
        version = subprocess.check_output([path, "version"], text=True, env=dict(HOME=str(self.root))).strip()
        self.assertEqual(report["binary"], dict(version=version, sha256=hashlib.sha256(Path(path).read_bytes()).hexdigest()))
        self.assertNotIn("base", report)

    def test_no_budget_or_delivery_never_calls_a_client(self):
        for args in ([], ["--budget", "0"]):
            run = self.invoke(*args)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn("--budget", run.stderr)
        run = self.invoke("--delivery")
        self.assertEqual(run.returncode, 0, run.stderr)
        report = json.loads(run.stdout)
        self.check_binary(report)
        rows = report["rows"]
        self.assertEqual(len(rows), 8)
        for row in rows:
            # The line itself comes with ask B. Here the search only has to run for the cases that have one.
            if row["case"] in ("outdated", "unanswerable"):
                self.assertIsInstance(row["weak_match"], bool)
            else:
                self.assertEqual(row["weak_match"], "unmeasured")
            if row["case"] == "useful":
                self.assertEqual(row["useful"], 1)
            if row["case"] == "outdated":
                self.assertFalse(row["old_memory"]["injection"])
        self.assertFalse(self.calls.exists())

    def test_flagged_memory_requires_a_read_by_address(self):
        for client in answers.CLIENTS:
            with self.subTest(client=client), tempfile.TemporaryDirectory() as tmp:
                row = answers.delivery(client, "outdated", answers.CASES["outdated"], Path(tmp))
                self.assertEqual(row["gate"], [])
                self.assertEqual(row["old_memory"], dict(
                    injection=False, pick="unmeasured", search=False, direct_read=False,
                    exact_warned=True, exact_unmarked=False, exact_note=True, exact_original=True, reached=True))

    def test_budget_stops_before_the_next_arm(self):
        run = self.invoke("--budget", "20")
        self.assertEqual(run.returncode, 1, run.stderr)
        report = json.loads(run.stdout)
        self.check_binary(report)
        self.assertEqual(report["stopped"], "token budget reached")
        self.assertEqual(len(self.calls.read_text().splitlines()), 1)
        self.assertEqual(len(report["rows"]), 16)
        self.assertEqual(report["rows"][0]["total_tokens"], 20)
        self.assertTrue(all(row["correct"] == row["total_tokens"] == "unmeasured" for row in report["rows"][1:]))

    def test_delivery_reports_the_weak_match_line(self):
        case = answers.CASES["unanswerable"]
        listed = "- gotcha 2026-01-01 " + answers.ADDRESS + ": " + case["memory"]
        for reply, weak in ((answers.replies.WEAK + "\n" + listed, True), (listed, False)):
            with tempfile.TemporaryDirectory() as tmp, patch.object(answers, "mcp", return_value=[reply]) as mcp:
                row = answers.delivery("claude", "unanswerable", case, Path(tmp))
            self.assertIs(row["weak_match"], weak)
            self.assertIsNone(row["old_memory"])
            self.assertEqual(mcp.call_args[0][2], [("recall", dict(query=case["search"]))])

    def test_unflagged_control_passes_the_gate(self):
        case = answers.CASES["outdated"].copy()
        del case["flag"]
        for client in answers.CLIENTS:
            with tempfile.TemporaryDirectory() as tmp:
                row = answers.delivery(client, "outdated", case, Path(tmp))
                self.assertEqual(row["gate"], ["garden/export"])

    def test_missing_usage_stops_before_the_next_arm(self):
        (self.root / "missing").touch()
        run = self.invoke("--budget", "10000")
        self.assertEqual(run.returncode, 1, run.stderr)
        report = json.loads(run.stdout)
        self.assertEqual(report["rows"][0]["total_tokens"], "unknown")
        self.assertEqual(report["rows"][1]["total_tokens"], "unmeasured")
        self.assertEqual(len(self.calls.read_text().splitlines()), 1)

    def test_client_failure_preserves_known_usage(self):
        (self.root / "failure").touch()
        run = self.invoke("--budget", "10000")
        self.assertEqual(run.returncode, 1, run.stderr)
        report = json.loads(run.stdout)
        self.assertEqual(report["measured_tokens"], 20)
        self.assertEqual(report["rows"][0]["client_tokens"], 20)
        self.assertEqual(report["rows"][1]["total_tokens"], "unmeasured")

    def test_malformed_event_preserves_valid_usage(self):
        (self.root / "malformed").touch()
        run = self.invoke("--budget", "10000")
        self.assertEqual(run.returncode, 1, run.stderr)
        report = json.loads(run.stdout)
        self.assertEqual(report["stopped"], "invalid client event")
        self.assertEqual(report["measured_tokens"], 20)

    def test_failed_session_preserves_reason(self):
        with patch.object(answers, "live", side_effect=RuntimeError("pick failed")):
            report = answers.compare(10000, self.root / "auth.json")
        self.assertEqual(report["stopped"], "pick failed")
        self.assertEqual(report["rows"][0]["error"], "pick failed")

    def test_failed_pick_keeps_usage_from_the_provider(self):
        def fail_after_pick(client, case, on, root, login):
            if not on:
                return dict(total_tokens=20, answer="TZ=UTC")
            (root / "home").mkdir()
            (root / "home/usage.jsonl").write_text("15\n")
            raise RuntimeError("pick failed")

        with patch.object(answers, "live", fail_after_pick):
            report = answers.compare(10000, self.root / "auth.json")
        self.assertEqual(report["stopped"], "pick failed")
        self.assertEqual(report["measured_tokens"], 35)

    def test_cleanup_failure_keeps_measured_totals(self):
        def cleanup(tmp, *args):
            tmp.cleanup()
            raise OSError("cleanup")

        with patch.object(answers.tempfile.TemporaryDirectory, "__exit__", cleanup), \
                patch.object(answers, "live", return_value=dict(answer="TZ=UTC", total_tokens=20)):
            report = answers.compare(10000, self.root / "auth.json")
        self.assertEqual(report["measured_tokens"], 20)
        self.assertEqual(report["rows"][0]["total_tokens"], 20)
        self.assertEqual(report["rows"][1]["total_tokens"], "unmeasured")
        self.assertEqual(report["stopped"], "cleanup")

    def test_partial_log_retries_before_reading_the_final_log(self):
        log = self.root / "log/monot.jsonl"
        lock = self.root / "extract/lock"
        lock.parent.mkdir()
        lock.touch()
        done = [dict(event="extract", session="s1")]
        with patch.object(answers.harness, "read", side_effect=[ValueError, done, done]):
            self.assertEqual(answers.wait_extraction(log, "s1", "claude"), done)
        with patch.object(answers.harness, "read", side_effect=[ValueError, done]):
            self.assertEqual(answers.read_log(log), done)

    def test_missing_worker_retries(self):
        log = self.root / "log/monot.jsonl"
        lock = self.root / "extract/lock-codex"
        lock.parent.mkdir()
        log.parent.mkdir()
        log.touch()
        done = dict(event="extract", session="s1")

        def retry():
            lock.touch()
            log.write_text(json.dumps(done) + "\n")

        with patch.object(answers.time, "monotonic", side_effect=[0, 311, 311, 312, 312, 313]):
            self.assertEqual(answers.wait_extraction(log, "s1", "codex", retry), [done])

    def test_partial_usage_keeps_known_counts(self):
        path = self.root / "usage.jsonl"
        path.write_text("10\npartial\n5\n")
        counts = answers.read_usage(path)
        self.assertEqual(counts, [10, None, 5])
        row = answers.score("claude", answers.CASES["useful"], claude("TZ=UTC", []), [], usage=counts)
        self.assertEqual(row["known_monot_tokens"], 15)
        self.assertEqual(row["total_tokens"], "unknown")

    def test_delivery_requires_context_and_recall_log(self):
        real = answers.harness.replay

        def incomplete(*args, **kw):
            pushes, times, events, snaps = real(*args, **kw)
            kw["contexts"]["useful", 0] = ""
            return pushes, times, events, snaps

        with patch.object(answers.harness, "replay", incomplete):
            with self.assertRaisesRegex(RuntimeError, "disagree"):
                answers.delivery("claude", "useful", answers.CASES["useful"], self.root / "case")

    def test_delivery_skips_builtin_turns(self):
        case = dict(answers.CASES["useful"], prompt="/clear")
        row = answers.delivery("claude", "useful", case, self.root / "case")
        self.assertEqual(row["gate"], [])

    def test_missing_cached_input_in_a_pick_stops_the_run(self):
        (self.root / "partial").touch()
        run = self.invoke("--budget", "10000")
        self.assertEqual(run.returncode, 1, run.stderr)
        report = json.loads(run.stdout)
        self.assertEqual(report["measured_tokens"], 60)
        rows = report["rows"]
        self.assertEqual(rows[1]["client_tokens"], 20)
        self.assertEqual(rows[1]["monot_tokens"], "unknown")
        self.assertEqual(rows[1]["total_tokens"], "unknown")
        self.assertEqual(rows[2]["total_tokens"], "unmeasured")

    def test_missing_codex_input_in_a_pick_is_unknown(self):
        (self.root / "codex-partial").touch()
        login = self.root / "auth.json"
        login.write_text(json.dumps(dict(tokens=dict(account_id="made-up-account"), refresh=0)))
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]):
            row = answers.live("codex", answers.CASES["useful"], True, self.root / "case", login)
        self.assertEqual(row["client_tokens"], 15)
        self.assertEqual(row["total_tokens"], "unknown")

    def test_claude_pick_counts_auxiliary_usage(self):
        (self.root / "auxiliary").touch()
        run = self.invoke("--budget", "21")
        self.assertEqual(run.returncode, 1, run.stderr)
        row = json.loads(run.stdout)["rows"][1]
        self.assertEqual(row["monot_tokens"], 50)

    def test_hook_errors_stop_the_comparison(self):
        error = dict(event="error", error="delivery failed")
        wait = answers.wait_extraction
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]), \
                patch.object(answers, "wait_extraction", side_effect=lambda *args: wait(*args) + [error]):
            report = answers.compare(10000, self.root / "auth.json")
        self.assertEqual(report["stopped"], "delivery failed")
        self.assertEqual(report["rows"][1]["monot_tokens"], 40)
        self.assertEqual(report["rows"][2]["total_tokens"], "unmeasured")

    def test_claude_delivery_failure_preserves_the_pick(self):
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]), \
                patch.object(answers, "claude_delivery", return_value=False):
            report = answers.compare(10000, self.root / "auth.json")
        self.assertEqual(report["stopped"], "Claude hook delivery failed")
        self.assertEqual(report["rows"][1]["monot_tokens"], 20)
        self.assertEqual(report["measured_tokens"], 60)

    def test_unconfirmed_claude_delivery_stops_the_run(self):
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]), \
                patch.object(answers, "claude_delivery", return_value=None):
            report = answers.compare(10000, self.root / "auth.json")
        self.assertEqual(report["stopped"], "Claude hook delivery unconfirmed")
        self.assertEqual(report["rows"][1]["context_delivered"], "unknown")
        self.assertEqual(report["measured_tokens"], 60)

    def test_meter_forwards_empty_stdout_and_failure_status(self):
        program = self.root / "claude"
        program.write_text("#!/bin/sh\nexit 9\n")
        env = dict(HOME=str(self.root), PATH=str(self.root))
        missing = answers.meter("claude", self.root, env)
        result = subprocess.run(["claude", "-p"], env=env, capture_output=True)
        self.assertEqual((result.returncode, result.stdout), (9, b""))
        self.assertTrue(missing.exists())
        self.assertEqual(answers.read_usage(missing), [None])
        program.write_text("#!/bin/sh\necho '[]'\n")
        result = subprocess.run(["claude", "-p"], env=env, capture_output=True)
        self.assertEqual((result.returncode, result.stdout), (0, b"[]\n"))
        self.assertEqual(answers.read_usage(missing), [None, None])

    def test_extraction_failure_preserves_the_answer(self):
        wait = answers.wait_extraction

        def fail_after_worker(*args):
            wait(*args)
            raise RuntimeError("extraction failed")

        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]), \
                patch.object(answers, "wait_extraction", side_effect=fail_after_worker):
            report = answers.compare(10000, self.root / "auth.json")
        row = report["rows"][1]
        self.assertEqual((row["answer"], row["correct"], row["client_tokens"]), ("TZ=UTC", True, 20))
        self.assertEqual(row["total_tokens"], "unknown")
        self.assertEqual(report["measured_tokens"], 80)
        self.assertEqual(report["rows"][2]["total_tokens"], "unmeasured")

    def test_both_clients_with_the_binary_and_fake_models(self):
        run = self.invoke("--budget", "10000")
        self.assertEqual(run.returncode, 0, run.stderr + run.stdout)
        rows = json.loads(run.stdout)["rows"]
        for off, on in zip(rows[::2], rows[1::2]):
            for key in ("client", "model", "effort", "tools", "prompt", "files", "unnecessary"):
                self.assertEqual(off[key], on[key])
            self.assertEqual(off["monot_tokens"], 0)
            self.assertGreater(on["monot_tokens"], 0)
        homes = set(self.calls.read_text().splitlines())
        self.assertEqual(len(homes), 16)
        for home in homes:
            self.assertIsNotNone(answers.harness.norm_path(str(Path(home).parent / "garden/test.txt"), ""))
        self.assertEqual((self.root / "refresh").read_text().splitlines(), list("01234567"))

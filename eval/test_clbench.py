"""Unit tests for clbench.py on made-up templates, questions and databases, with a fake `claude` and `monot`."""
import contextlib
import glob
import io
import json
import math
import os
import random
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import clbench
import clbench_sql

T = dict(QUESTION_TEMPLATE="Q {question_num}/{total}: {question_text} ({queries_used}/{budget})",
         QUERY_RESULT_TEMPLATE="Result {queries_used}/{budget}, {remaining} left:\n\n{result_text}",
         FEEDBACK_CORRECT="{question_num} right: {answer} in {num_queries}",
         FEEDBACK_INCORRECT="{question_num} wrong: {answer}, was {ground_truth}",
         FEEDBACK_TIMEOUT="{question_num} timed out, was {ground_truth}",
         FEEDBACK_BUDGET_EXCEEDED="{question_num} over budget, was {ground_truth}",
         SCHEMA="\n\nmade-up schema", MEMORY="Keep notes in {memory_dir}.")


def row(qid, correct, queries):
    return dict(question_id=qid, correct=correct, num_queries=queries)


class Order(unittest.TestCase):
    def test_keeps_the_stage_boundary_and_is_repeatable(self):
        pre, post = list(range(1, 31)), list(range(101, 121))
        a = clbench.order(pre, post, 0, seed=7, pre_n=5, post_n=4)
        self.assertEqual(sorted(a[:5]), [1, 2, 3, 4, 5])
        self.assertEqual(sorted(a[5:]), [101, 102, 103, 104])
        self.assertEqual(a, clbench.order(pre, post, 0, seed=7, pre_n=5, post_n=4))

    def test_each_run_index_has_its_own_order(self):
        pre, post = list(range(20)), list(range(100, 120))
        self.assertNotEqual(clbench.order(pre, post, 0), clbench.order(pre, post, 1))

    def test_matches_python_random_with_cl_bench_offsets(self):
        import random
        pre = list(range(10))
        want = list(pre[:4])
        random.Random(3 + 410917 + 2 * 100003).shuffle(want)
        self.assertEqual(clbench.order(pre, [], 2, seed=3, pre_n=4, post_n=0), want)


class Evaluate(unittest.TestCase):
    def test_integer_takes_the_first_number(self):
        q = dict(answer=73, answer_type="integer")
        self.assertTrue(clbench.evaluate("73 reviews", q))
        self.assertFalse(clbench.evaluate("about 72 or 73", q))
        self.assertFalse(clbench.evaluate("none", q))

    def test_float_uses_tolerance_or_one_percent(self):
        self.assertTrue(clbench.evaluate("100.9", dict(answer=100.0, answer_type="float", tolerance=0)))
        self.assertFalse(clbench.evaluate("101.5", dict(answer=100.0, answer_type="float", tolerance=0)))
        self.assertTrue(clbench.evaluate("$103", dict(answer=100.0, answer_type="float", tolerance=5)))

    def test_text_ignores_case_and_outer_space_and_empty_is_wrong(self):
        self.assertTrue(clbench.evaluate("  made-up brand ", dict(answer="Made-Up Brand", answer_type="text")))
        self.assertFalse(clbench.evaluate("Made-Up", dict(answer="Made-Up Brand")))
        self.assertFalse(clbench.evaluate("   ", dict(answer="x")))


class Metrics(unittest.TestCase):
    def test_score_is_one_minus_regret_over_worst_case(self):
        m = clbench.metrics([row(1, True, 3), row(2, False, 5), row(3, True, 0), row(4, True, 6)], budget=15)
        self.assertEqual(m["cumulative_regret"], 3 + 15 + 0 + 6)
        self.assertAlmostEqual(m["score"], 1 - 24 / 60)
        self.assertEqual(m["accuracy"], 0.75)
        self.assertEqual(m["avg_queries"], 3.5)
        self.assertEqual((m["first_half_avg_queries"], m["second_half_avg_queries"]), (4.0, 3.0))
        self.assertEqual(m["rewards"], [0.8, 0.0, 1.0, 0.6])

    def test_gain_pairs_questions_by_id(self):
        stateless = [row(1, True, 10), row(2, False, 3)]
        self.assertAlmostEqual(clbench.gain([row(2, True, 0), row(1, True, 4), row(9, True, 0)], stateless, budget=10),
                               ((0.6 - 0.0) + (1.0 - 0.0)) / 2)
        self.assertIsNone(clbench.gain([row(5, True, 1)], stateless))


class Sql(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        path = os.path.join(self.dir, "made_up.db")
        db = sqlite3.connect(path)
        db.executescript("CREATE TABLE itm_x (id INTEGER, nm TEXT, prc INTEGER);"
                         "CREATE TABLE fdbk_x (id INTEGER, itm INTEGER, txt TEXT);"
                         "CREATE TABLE tax_x (id INTEGER, lvl INTEGER);")
        db.executemany("INSERT INTO itm_x VALUES (?, ?, ?)", [(i, "item\t%d\nnew" % i, i * 100) for i in range(60)])
        db.execute("INSERT INTO fdbk_x VALUES (1, 1, NULL)")
        db.commit()
        db.close()
        self.conn = sqlite3.connect("file:%s?immutable=1" % path, uri=True)

    def tearDown(self):
        self.conn.close()
        shutil.rmtree(self.dir)

    def test_tables_and_schema(self):
        self.assertEqual(clbench.run_sql(self.conn, ".tables"), "fdbk_x\nitm_x\ntax_x")
        self.assertEqual(clbench.run_sql(self.conn, ".schema tax_x;"), "CREATE TABLE tax_x (id INTEGER, lvl INTEGER)")

    def test_rows_are_padded_cleaned_and_capped(self):
        text = clbench.run_sql(self.conn, "SELECT id, nm FROM itm_x ORDER BY id")
        lines = text.split("\n")
        self.assertEqual(lines[:3], ["id | nm         ", "---+------------", "0  | item 0 new "])
        self.assertEqual(lines[-1], "... (showing first 50 rows)")
        self.assertEqual(len(lines), 2 + 50 + 1)
        self.assertEqual(clbench.run_sql(self.conn, "SELECT txt FROM fdbk_x"), "txt \n----\nNULL")
        self.assertEqual(clbench.run_sql(self.conn, "SELECT id FROM tax_x"), "(no results)")

    def test_pragma_errors_and_writes(self):
        self.assertTrue(clbench.run_sql(self.conn, "PRAGMA table_info(tax_x)").startswith("cid | name | type"))
        self.assertEqual(clbench.run_sql(self.conn, "DELETE FROM itm_x"),
                         "ERROR: Only SELECT / WITH / EXPLAIN / PRAGMA statements are allowed. Got: DELETE")
        self.assertEqual(clbench.run_sql(self.conn, "SELECT nope FROM itm_x"), "ERROR: no such column: nope")


class Parse(unittest.TestCase):
    def test_newest_json_with_both_fields_wins(self):
        text = 'Plan: {"action": "QUERY", "content": "SELECT 1"} then {"action": "ANSWER", "content": "42"}'
        self.assertEqual(clbench.parse_action(text), ("ANSWER", "42"))
        fenced = '{"action": "QUERY", "content": "SELECT 1"}\n```json\n{"action": "ANSWER", "content": "42"}\n```'
        self.assertEqual(clbench.parse_action(fenced), ("QUERY", "SELECT 1"), "a fenced block dedupes to its first place")

    def test_nested_object_and_failures(self):
        self.assertEqual(clbench.parse_action('{"result": {"action": "QUERY", "content": ".tables"}}'), ("QUERY", ".tables"))
        self.assertIsNone(clbench.parse_action('{"action": "ANSWER", "content": 42}'))
        self.assertIsNone(clbench.parse_action("I would query the table."))
        self.assertIsNone(clbench.parse_action(None))


class Prompt(unittest.TestCase):
    def test_feedback_first_then_question_schema_and_memory(self):
        text = clbench.prompt(T, "How many?", 2, 40, 1, "Result 1/15", "/made/up/memory")
        self.assertEqual(text, "FEEDBACK FROM PREVIOUS ACTION: Result 1/15\n\nQ 2/40: How many? (1/15)\n\n\nmade-up schema\n"
                               "\n\nKeep notes in /made/up/memory.")

    def test_without_a_memory_instruction_the_prompt_ends_at_the_schema(self):
        bare = {k: v for k, v in T.items() if k != "MEMORY"}
        text = clbench.prompt(bare, "How many?", 2, 40, 1, "Result 1/15", "/made/up/memory")
        self.assertEqual(text, "FEEDBACK FROM PREVIOUS ACTION: Result 1/15\n\nQ 2/40: How many? (1/15)\n\n\nmade-up schema")

    def test_notice_goes_before_the_question(self):
        text = clbench.prompt(T, "How many?", 21, 40, 0, None, "/m", notice="NOTICE: changed.")
        self.assertTrue(text.startswith("NOTICE: changed.\n\nQ 21/40"))

    def test_feedback_names_the_outcome(self):
        h = dict(submitted_answer="7", num_queries=3, correct=False, timed_out=False, budget_exceeded=False)
        q = dict(answer=8, sql="SELECT 8")
        self.assertEqual(clbench.feedback_of(T, h, 4, q), "4 wrong: 7, was 8")
        self.assertEqual(clbench.feedback_of(T, dict(h, correct=True), 4, q), "4 right: 7 in 3")
        self.assertEqual(clbench.feedback_of(T, dict(h, budget_exceeded=True), 4, q), "4 over budget, was 8")


class Flags(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.dir)

    def test_no_picks_turns_picks_off_and_keeps_the_gate_injection(self):
        arm = clbench.Arm("c", self.dir, "unused", picks=False)
        with open(os.path.join(arm.mhome, "extract.toml")) as fh:
            self.assertEqual(fh.read().splitlines(), ['provider = "claude-code"', "update = false", "pick = false"])
        gate = json.dumps({"hookSpecificOutput": {"additionalContext": "made-up memory"}})
        with mock.patch.object(arm, "hook", return_value=gate) as hook, mock.patch.object(clbench, "wait_pick") as wait:
            self.assertEqual(arm.before("s1", "How many?", "p1"), 1)
        self.assertEqual([c.args[0] for c in hook.call_args_list], [["recall"]])
        wait.assert_not_called()
        with open(arm.ctx) as fh:
            self.assertIn("made-up memory", fh.read())

    def test_full_system_prompt_leaves_the_exclude_flag_out(self):
        reply = mock.Mock(stdout='{"result": "ok"}', stderr="", returncode=0)
        for full in (False, True):
            arm = clbench.Arm("b", self.dir, "unused", full_system_prompt=full)
            arm.env, arm.projects = {}, self.dir
            with mock.patch.object(clbench.subprocess, "run", return_value=reply) as run:
                arm.claude("How many?", "s1", True)
            self.assertEqual("--exclude-dynamic-system-prompt-sections" in run.call_args.args[0], not full)


class Plugin(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.dir)

    def test_every_hook_runs_monot_with_the_cli_entrypoint(self):
        out = clbench.plugin_copy(clbench.PLUGIN, os.path.join(self.dir, "plugin"))
        with open(os.path.join(out, "hooks", "hooks.json")) as fh:
            new = json.load(fh)["hooks"]
        with open(os.path.join(clbench.PLUGIN, "hooks", "hooks.json")) as fh:
            old = json.load(fh)["hooks"]
        self.assertEqual(list(new), list(old))
        for event in new:
            a, b = old[event][0]["hooks"][0], new[event][0]["hooks"][0]
            self.assertEqual(a.get("timeout"), b.get("timeout"))
            self.assertEqual(b["command"].replace("env %s " % clbench.ENTRYPOINT, ""), a["command"])
            self.assertIn("exec env %s monot " % clbench.ENTRYPOINT, b["command"])

    def test_pick_at_prompt_adds_one_prompt_hook_after_recall(self):
        waits = os.path.join(self.dir, "waits.jsonl")
        hooks = []
        for name, path in (("plain", None), ("pap", waits)):
            out = clbench.plugin_copy(clbench.PLUGIN, os.path.join(self.dir, name), path)
            with open(os.path.join(out, "hooks", "hooks.json")) as fh:
                hooks.append(json.load(fh)["hooks"])
        plain, pap = hooks
        added = pap["UserPromptSubmit"][0]["hooks"].pop()
        self.assertEqual(plain, pap)
        self.assertEqual(added, dict(type="command", command="env", timeout=clbench.PICK_WAIT + 20,
                                     args=[clbench.ENTRYPOINT, sys.executable, clbench.PICK_HOOK, waits]))

    def test_the_pick_hook_sends_the_delivered_pick_with_the_prompt(self):
        stub = os.path.join(self.dir, "monot")
        with open(stub, "w") as fh:
            fh.write("#!%s\nimport json, sys\np = json.load(sys.stdin)\nassert sys.argv[1] == 'deliver'\n"
                     "print(json.dumps({'hookSpecificOutput': {'hookEventName': p['hook_event_name'], "
                     "'additionalContext': 'made-up pick for ' + p['prompt_id']}}))\n" % sys.executable)
        os.chmod(stub, 0o755)
        os.makedirs(os.path.join(self.dir, "log"))
        with open(os.path.join(self.dir, "log", "monot.jsonl"), "w") as fh:
            for pid, memory in (("p1", "made-up/memory"), ("p2", None)):
                fh.write(json.dumps(dict(event="pick", session="s1", prompt_id=pid, memory=memory, skip=None)) + "\n")
        waits = os.path.join(self.dir, "waits.jsonl")
        env = dict(os.environ, MONOT_HOME=self.dir, PATH=self.dir + ":" + os.environ["PATH"])
        out = [subprocess.run([sys.executable, clbench.PICK_HOOK, waits], env=env, capture_output=True, text=True,
                              check=True, input=json.dumps(dict(session_id="s1", prompt_id=pid))).stdout
               for pid in ("p1", "p2")]
        self.assertEqual(json.loads(out[0])["hookSpecificOutput"],
                         dict(hookEventName="UserPromptSubmit", additionalContext="made-up pick for p1"))
        self.assertEqual(out[1], "")
        self.assertEqual([(w["memory"], w["chars"]) for w in clbench.read(waits)],
                         [("made-up/memory", 19), (None, 0)])

    def test_the_project_folder_is_outside_home_and_account_sync_is_off(self):
        self.assertFalse(clbench.PROJ_ROOT.startswith((os.path.expanduser("~") + "/", "/private/tmp/claude-")))
        with mock.patch.object(clbench, "PROJ_ROOT", os.path.join(self.dir, "root")):
            arm = clbench.PluginArm("b", os.path.join(self.dir, "made-up-run"), "monot", "template")
            other = clbench.PluginArm("b", os.path.join(self.dir, "elsewhere", "made-up-run"), "monot", "template")
        self.assertTrue(arm.folder.startswith(os.path.join(self.dir, "root", "made-up-run-")))
        self.assertNotEqual(arm.folder, other.folder, "two run directories of one name never share a project folder")
        self.assertTrue(os.path.exists(os.path.join(arm.folder, ".git", "config")))
        arm.db_path = "made-up.db"
        args = arm.argv("s1")
        settings = json.loads(args[args.index("--settings") + 1])
        self.assertEqual(settings, dict(syncClaudeAiPlugins=False, syncClaudeAiSkills=False))

    def test_the_tool_protocol_replaces_the_action_turns(self):
        t = dict(T, QUESTION_TEMPLATE="Q {question_num}/{total}: {question_text}\n\nActions:\n  QUERY {queries_used}")
        text = clbench.tool_prompt(t, "How many?", 2, 40, "1 right", notice="Changed.")
        self.assertTrue(text.startswith("FEEDBACK FROM PREVIOUS ACTION: 1 right\n\nChanged.\n\nQ 2/40: How many?"))
        self.assertIn('{"action": "ANSWER", "content": "<answer>"}', text)
        self.assertIn("budget: 15", text)
        for gone in ("Actions:", "made-up schema", "Keep notes"):
            self.assertNotIn(gone, text)

    def test_the_query_after_the_budget_runs_nothing(self):
        count, conn = os.path.join(self.dir, "count"), sqlite3.connect(":memory:")
        run = lambda: clbench_sql.query(conn, count, "{queries_used}/{budget} {remaining}\n{result_text}", "SELECT 7")
        self.assertTrue(run().startswith("1/15 14\n"))
        for _ in range(14):
            run()
        with mock.patch.object(clbench_sql, "run_sql") as sql:
            self.assertEqual(run(), clbench_sql.OVER)
        sql.assert_not_called()
        self.assertEqual(clbench.calls_in(count), 16)
        with open(count) as fh:
            lines = [json.loads(line) for line in fh]
        self.assertEqual(lines[0], ["SELECT 7", "1/15 14\n7\n-\n7"])
        self.assertEqual(lines[-1], ["SELECT 7", clbench_sql.OVER])

    def test_the_server_lists_one_tool_and_answers_a_call(self):
        ask = lambda method, params=None: clbench_sql.reply(dict(id=1, method=method, params=params), lambda s: s)
        self.assertEqual([t["name"] for t in ask("tools/list")["result"]["tools"]], ["query"])
        called = ask("tools/call", dict(name="query", arguments=dict(sql="SELECT 1")))
        self.assertEqual(called["result"]["content"], [dict(type="text", text="SELECT 1")])
        self.assertIn("error", ask("tools/call", dict(name="other")))
        self.assertIsNone(clbench_sql.reply(dict(method="notifications/initialized"), None))

    def test_one_prompt_then_one_repair_on_the_same_session(self):
        t = {k: v for k, v in T.items() if k != "MEMORY"}
        t["QUESTION_TEMPLATE"] = "{question_text}\nActions:\n"
        for used, right in ((3, True), (16, False)):
            arm = mock.Mock(mhome=None)
            arm.transcript.return_value = os.path.join(self.dir, "no-transcript")
            arm.count.return_value = os.path.join(self.dir, "count%d" % used)
            arm.end.return_value = {}
            with open(arm.count.return_value, "w") as fh:
                fh.write("x\n" * used)
            replies = [dict(result="no json", total_cost_usd=0.5, modelUsage={"made-up-model": {}}),
                       dict(result='{"action": "ANSWER", "content": "7"}', total_cost_usd=0.25)]

            def claude(text, sid, first, seen):
                seen(replies[0], 1.0)
                return replies.pop(0)
            arm.claude.side_effect = claude
            q = dict(question_id="made-up", question="How many?", answer="7", answer_type="integer")
            h = clbench.ask_tool(arm, t, q, 1, 40, None, None, mock.Mock())
            first, second = arm.claude.call_args_list
            self.assertEqual((first.args[1], first.args[2], second.args[2]), (second.args[1], True, False))
            self.assertEqual((h["correct"], h["budget_exceeded"], h["num_queries"], h["turns"], h["cost_usd"]),
                             (right, not right, used, 2, 0.75))
            self.assertEqual((h["timed_out"], h["unparsed"], h["models"]), (False, False, ["made-up-model"]))

    def test_a_timeout_and_an_unreadable_reply_are_recorded_apart(self):
        t = dict(T, QUESTION_TEMPLATE="{question_text}\nActions:\n")
        del t["MEMORY"]
        q = dict(question_id="made-up", question="How many?", answer="7", answer_type="integer")
        for reply, want in ((dict(timed_out=True, result=""), (True, False)), (dict(result="no json"), (False, True))):
            arm = mock.Mock(mhome=None)
            arm.transcript.return_value = os.path.join(self.dir, "no-transcript")
            arm.count.return_value = os.path.join(self.dir, "none")
            arm.end.return_value = {}
            arm.claude.return_value = reply
            h = clbench.ask_tool(arm, t, q, 1, 40, None, None, mock.Mock())
            self.assertEqual((h["timed_out"], h["unparsed"], h["correct"]), want + (False,))
            self.assertEqual(clbench.feedback_of(T, h, 1, q), "1 timed out, was 7")

    def test_a_failed_call_is_retried_in_the_same_session_and_each_attempt_has_its_own_cost(self):
        arm = clbench.Arm("b", self.dir, "unused")
        arm.env, arm.projects = {}, self.dir
        reply = lambda code, **r: mock.Mock(stdout=json.dumps(r), stderr="", returncode=code)
        with open(arm.transcript("s1"), "w"):  # the session exists, so every attempt resumes it
            pass
        # A resumed call reports the whole session: 0.25, 0.25 again (nothing new), then 0.75.
        replies = [reply(1, is_error=True, total_cost_usd=0.25), reply(1, is_error=True, total_cost_usd=0.25),
                   reply(0, result="ok", total_cost_usd=0.75)]
        seen = []
        with mock.patch.object(clbench, "RETRY_WAITS", (30, 120, 600)), mock.patch.object(clbench.time, "sleep") as nap, \
                mock.patch.object(clbench.subprocess, "run", side_effect=replies) as run:
            r = arm.claude("How many?", "s1", False, lambda r, s: seen.append(r["total_cost_usd"]))
        self.assertEqual((r["result"], seen), ("ok", [0.25, 0.0, 0.5]))
        self.assertEqual([c.args[0] for c in nap.call_args_list], [0, 30, 120])
        self.assertEqual({c.kwargs["input"] for c in run.call_args_list}, {"How many?"})
        self.assertNotIn("How many?", run.call_args.args[0], "the prompt goes through standard input")
        replies = [reply(1, is_error=True, total_cost_usd=0.25), reply(1, is_error=True, total_cost_usd=0.25),
                   reply(0, result="ok", total_cost_usd=0.75)]
        fresh = []
        with mock.patch.object(clbench, "RETRY_WAITS", (0, 0, 0)), \
                mock.patch.object(clbench.subprocess, "run", side_effect=replies):
            arm.claude("How many?", "s3", True, lambda r, s: fresh.append((r["total_cost_usd"], r["resumed"])))
        self.assertEqual(fresh, [(0.25, False), (0.25, False), (0.75, False)],
                         "no transcript: each call is a new session, and its total counts whole")
        with mock.patch.object(clbench, "RETRY_WAITS", (0, 0, 0)), contextlib.redirect_stderr(io.StringIO()) as said, \
                mock.patch.object(clbench.subprocess, "run", return_value=reply(1, is_error=True)) as run, \
                self.assertRaises(SystemExit) as stop:
            arm.claude("How many?", "s2", True)
        self.assertEqual((run.call_count, stop.exception.code), (4, clbench.SERVICE_EXIT))
        self.assertIn("claude failed 4 times", said.getvalue())

    def test_the_hooks_call_the_pinned_monot_by_its_path(self):
        out = clbench.plugin_copy(clbench.PLUGIN, os.path.join(self.dir, "plugin"), monot="/made/up/monot-9")
        with open(os.path.join(out, "hooks", "hooks.json")) as fh:
            hooks = [h["command"] for groups in json.load(fh)["hooks"].values() for g in groups for h in g["hooks"]]
        for command in hooks:
            self.assertIn("command -v /made/up/monot-9 ", command)
            self.assertIn("exec env %s MONOT_UPDATE=0 /made/up/monot-9 " % clbench.ENTRYPOINT, command)

    def test_extraction_runs_are_counted_as_attempted_skipped_and_done(self):
        os.makedirs(os.path.join(self.dir, "attempt-1", "monot", "log"))
        with open(os.path.join(self.dir, "meta.json"), "w") as fh:
            json.dump(dict(arm="c", run=0), fh)
        with open(os.path.join(self.dir, "questions.jsonl"), "w") as fh:
            fh.write(json.dumps(dict(question_id=1, correct=True, num_queries=1, cost_usd=0.0, turns=1)) + "\n")
        with open(os.path.join(self.dir, "attempt-1", "monot", "log", "monot.jsonl"), "w") as fh:
            for e in (dict(session="s1", to=5), dict(session="s2", to=5, skip="model provider"),
                      dict(session="s3", strike="made up"), dict(skip="account"), dict(off="made up")):
                fh.write(json.dumps(dict(e, event="extract")) + "\n")
        got = clbench.summary(self.dir)
        self.assertEqual((got["extract_attempted"], got["extract_skipped"], got["extract_done"], got["strikes"]),
                         (3, 1, 1, 1))

    def test_counts_come_from_the_sessions_own_log_lines(self):
        lines = [dict(event="recall", session="s1", injected=["a", "b"]), dict(event="pick", session="s1", memory="a"),
                 dict(event="pick", session="s1", memory=None, skip="cap"), dict(event="deliver", session="s1"),
                 dict(event="pick_drop", session="s1", reason="no_tool_call"), dict(event="mcp", session="s1"),
                 dict(event="deliver", session="s2")]
        self.assertEqual(clbench.monot_counts(lines, "s1"), dict(
            gate_injections=2, picks_chosen=1, picks_delivered=1, picks_dropped=dict(no_tool_call=1),
            pick_skips=dict(cap=1), monot_mcp_calls=1, index_size=None))
        self.assertEqual(clbench.monot_counts([dict(event="recall", session="s1", index_size=10)], "s1")["index_size"], 10)


class Reading(unittest.TestCase):
    def test_constants_and_schema_text(self):
        d = tempfile.mkdtemp()
        try:
            path = os.path.join(d, "made_up.py")
            with open(path, "w") as fh:
                fh.write('A = (\n    "one "\n    "two"\n)\nB = 3\nC = f"{B}"\ndef f():\n    D = 1\n')
            self.assertEqual(clbench.constants(path), {"A": "one two", "B": 3})
        finally:
            shutil.rmtree(d)
        text = clbench.schema_text("Doc.", "Act — x", "Body")
        schema = json.loads(text.split("```json\n")[1].split("\n```")[0])
        self.assertEqual(list(schema), ["description", "properties", "required", "title", "type"])
        self.assertIn('"Act \\u2014 x"', text)
        self.assertTrue(text.endswith("Respond ONLY with the JSON object, no other text."))

    def test_monot_cost_prices_logged_tokens(self):
        lines = [dict(event="pick", session="s1", tokens_in=1000000, tokens_out=0),
                 dict(event="extract", session="s1", tokens_in=0, tokens_out=100000),
                 dict(event="recall", session="s1", tokens_in=5), dict(event="pick", session="s2", tokens_in=1000000)]
        self.assertAlmostEqual(clbench.monot_cost(lines, {"s1"}), 2.0 + 1.0)


FAKE_CLAUDE = r"""#!%s
import json, os, re, sqlite3, sys, time
args = sys.argv[1:]
if args == ["--version"]:
    print("9.9.9 (made-up)")
    sys.exit()
here = os.path.dirname(os.path.abspath(__file__))
prompt = sys.stdin.read()
def control(name):
    path = os.path.join(here, name)
    return open(path).read().split() if os.path.exists(path) else []
def spend_one(name):  # a control file that holds how many calls it still applies to
    left = int((control(name) or ["0"])[0])
    if left:
        with open(os.path.join(here, name), "w") as fh:
            fh.write(str(left - 1))
    return left
if prompt == "Reply with OK":
    down = spend_one("down")
    with open(os.path.join(here, "service.jsonl"), "a") as fh:
        fh.write(json.dumps(dict(argv=args, home=os.environ["HOME"], update=os.environ.get("MONOT_UPDATE"),
                                 updater=os.environ.get("DISABLE_AUTOUPDATER"), up=not down)) + "\n")
    price = float((control("price") or ["0"])[0])
    soft = down and control("soft")  # a normal result that only holds a message about a limit
    print(json.dumps(dict(is_error=bool(down and not soft), result="made-up limit" if down else " Ok\n",
                          total_cost_usd=price)))
    sys.exit(1 if down and not soft else 0)
server = json.loads(args[args.index("--mcp-config") + 1])["mcpServers"]["sql"]["env"]
count = server["CLBENCH_COUNT"]
out = os.path.dirname(os.path.dirname(count))
arm = out[-1]
sid = os.path.basename(count)
num = int(re.findall(r"Q (\d+)/", prompt)[-1])
with open(os.path.join(here, "asked.jsonl"), "a") as fh:
    fh.write(json.dumps(dict(prompt=prompt, argv=args, home=os.environ["HOME"], path=os.environ["PATH"], out=out,
                             updater=os.environ.get("DISABLE_AUTOUPDATER"), cwd=os.getcwd(),
                             found=sorted(os.listdir(".")), at=time.monotonic())) + "\n")
together = control("together")  # every arm's first call waits for the others: only parallel children get past
if together and num == 1:
    end = time.monotonic() + 20
    while True:
        with open(os.path.join(here, "asked.jsonl")) as fh:
            if len({json.loads(l)["out"] for l in fh if l.endswith("\n")}) >= int(together[0]):
                break
        if time.monotonic() > end:
            sys.exit("made-up: the arms did not run at the same time")
        time.sleep(0.02)
slow = control("slow-%%s%%d" %% (arm, num))
if slow:  # once: this call times out, and as many of the next service checks fail as the file says
    os.remove(os.path.join(here, "slow-%%s%%d" %% (arm, num)))
    with open(os.path.join(here, "down"), "w") as fh:
        fh.write(slow[0])
    time.sleep(60)
if "%%s%%d" %% (arm, num) in control("fail") or spend_one("flaky-%%s%%d" %% (arm, num)):
    print(json.dumps(dict(is_error=True, result="made-up outage", total_cost_usd=0)))
    sys.exit(1)
db = sqlite3.connect(server["CLBENCH_DB"])
value = db.execute("SELECT n FROM itm_x").fetchone()[0]
with open(count, "a") as fh:
    fh.write(json.dumps(["SELECT n FROM itm_x", "stage %%d" %% value]) + "\n")
project = os.path.join(os.environ["HOME"], ".claude", "projects", re.sub(r"[^A-Za-z0-9]", "-", os.getcwd()))
memory = os.path.join(project, "memory")
os.makedirs(memory, exist_ok=True)
with open(os.path.join(memory, "note.md"), "w") as fh:
    fh.write("note")
with open("stray.txt", "w") as fh:
    fh.write("left behind")
uses = [("Write", dict(file_path=os.path.join(memory, "note.md"))), ("Write", dict(file_path="stray.txt")),
        ("Read", dict(file_path="~/.claude/settings.json")), ("mcp__plugin_monot_monot__history", dict())]
if "%%s%%d" %% (arm, num) in control("outside"):
    uses.append(("Read", dict(file_path=os.path.join(here, "asked.jsonl"))))
if "%%s%%d" %% (arm, num) in control("null"):
    uses += [("Write", dict(file_path=os.devnull)), ("Read", dict(file_path="/dev/../dev/null"))]
def once(name):  # a control file for one question: its text, and the file goes
    given = control("%%s-%%s%%d" %% (name, arm, num))
    if given:
        os.remove(os.path.join(here, "%%s-%%s%%d" %% (name, arm, num)))
    return given
model = "made-up-other-model" if once("fallback") else args[args.index("--model") + 1]
if not once("unsaved"):  # else this call leaves no transcript
    with open(os.path.join(project, sid + ".jsonl"), "a") as fh:
        for k, (name, given) in enumerate(uses):
            block = dict(type="tool_use", id="%%d" %% k, name=name, input=given)
            fh.write(json.dumps(dict(type="assistant", message=dict(model=model, content=[block]))) + "\n")
        if once("synthetic"):  # as Claude Code writes a notice of its own
            fh.write(json.dumps(dict(type="assistant", message=dict(model="<synthetic>", content=[]))) + "\n")
mhome = os.environ.get("MONOT_HOME")
if arm in "cf":
    os.makedirs(os.path.join(mhome, "extract"), exist_ok=True)
    with open(os.path.join(mhome, "extract", sid + ".json"), "w") as fh:
        json.dump(dict(ended=True, cursor=10 ** 9, failed=False, strikes=0), fh)
def fail_checks(given):
    with open(os.path.join(here, "down"), "w") as fh:
        fh.write(given[0])
faulty = once("faulty")  # no line in Monot's log for this question
if faulty:
    fail_checks(faulty)
if arm in "cf" and not control("nolog") and not faulty:
    os.makedirs(os.path.join(mhome, "log"), exist_ok=True)
    with open(os.path.join(mhome, "log", "monot.jsonl"), "a") as fh:
        fh.write(json.dumps(dict(event="recall", session=sid, index_size=4 * num)) + "\n")
        fh.write(json.dumps(dict(event="pick", session=sid, tokens_in="bad" if control("badtokens") else 1000)) + "\n")
resumed = "--resume" in args
cost = 0.02 if resumed else 0.01  # a resumed call reports the session's whole spend
text = "no json" if not resumed and "%%s%%d" %% (arm, num) in control("repair") else \
    '{"action": "ANSWER", "content": "7"}'
garble = control("garble-%%s%%d" %% (arm, num))  # neither the reply nor the repair holds an answer
if garble:
    text = "no json"
    if resumed:
        fail_checks(once("garble"))
used = {model: {}}
if once("auxiliary"):  # a model that only the reply names
    used["made-up-small-model"] = {}
print(json.dumps(dict(result=text, total_cost_usd=cost, modelUsage=used)))
"""


class Study(unittest.TestCase):
    """`study` end to end, each arm-run in its own process: 2 questions before the schema change and 2 after it."""

    def setUp(self):
        self.dir = os.path.realpath(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)
        self.bin, self.root = os.path.join(self.dir, "bin"), os.path.join(self.dir, "root")
        self.clone, self.dirty = os.path.join(self.dir, "clone"), ""
        os.makedirs(self.bin)
        self.claude, self.monot = os.path.join(self.bin, "claude"), os.path.join(self.bin, "monot-9")
        for path, text in ((self.claude, FAKE_CLAUDE % sys.executable),
                           (self.monot, "#!/bin/sh\necho 'monot 0.0.0-made-up'\n")):
            with open(path, "w") as fh:
                fh.write(text)
            os.chmod(path, 0o755)
        for name in clbench.CLONE_FILES:
            os.makedirs(os.path.dirname(os.path.join(self.clone, name)), exist_ok=True)
            with open(os.path.join(self.clone, name), "w") as fh:
                fh.write("made up\n")
        for name, n in (("products.db", 1), ("products_drifted.db", 2)):
            db = sqlite3.connect(os.path.join(self.dir, name))
            db.executescript("CREATE TABLE itm_x (n INTEGER); INSERT INTO itm_x VALUES (%d);" % n)
            db.commit()
            db.close()
        template = dict(T, QUESTION_TEMPLATE="Q {question_num}/{total}: made-up {question_text}\n\nActions:\n {queries_used}",
                        NOTICE="NOTICE: changed.", ICL_FEEDBACK="FEEDBACK: {content}")
        ask = lambda i: dict(question_id=i, question="question %d?" % i, answer="7", answer_type="integer")
        path = self.bin + ":" + os.environ["PATH"]
        git = lambda repo, *args: (self.dirty if args[0] == "status" and repo == clbench.REPO else
                                   "" if args[0] == "status" else clbench.PIN if repo == self.clone else "a" * 40)
        for patch in (
                mock.patch.object(clbench, "verify"),
                mock.patch.object(clbench, "git", git),
                mock.patch.object(clbench, "CLONE", self.clone),
                mock.patch.object(clbench, "DATA", self.dir),
                mock.patch.object(clbench, "CLAUDE", self.claude),
                mock.patch.object(clbench, "RETRY_WAITS", (0, 0, 0)),
                mock.patch.object(clbench, "SERVICE_WAIT", 0),
                mock.patch.object(clbench, "templates", lambda: dict(template)),
                mock.patch.object(clbench, "questions", lambda: ([ask(1), ask(2)], [ask(3), ask(4)])),
                mock.patch.object(clbench, "plan_env", lambda env, provider: dict(env, PATH=path)),
                mock.patch.object(clbench, "PROJ_ROOT", os.path.join(self.dir, "proj-root")),
                mock.patch.object(clbench, "PRE", 2),
                mock.patch.dict(os.environ, PATH=path)):
            patch.start()
            self.addCleanup(patch.stop)

    def control(self, name, text=None):
        path = os.path.join(self.bin, name)
        if text is None:
            os.remove(path)
        else:
            with open(path, "w") as fh:
                fh.write(text)

    def study(self, *more, limit="100", arms="abcdef", runs="0", code=None):
        """What `study` and its child processes print. With `code`, the exit code it must end with."""
        path = os.path.join(self.dir, "printed")
        with open(path, "w"):
            pass
        with open(path, "a") as out, contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            argv = ["study", "--root", self.root, "--runs", runs, "--arms", arms, "--questions", "4",
                    "--monot", self.monot, "--claude", self.claude, "--max-usd-total", limit, *more]
            if code is None:
                clbench.main(argv)
            else:
                with self.assertRaises(SystemExit) as stop:
                    clbench.main(argv)
                self.assertEqual(stop.exception.code, code)
        with open(path) as fh:
            return fh.read()

    def asked(self, arm=None):
        path = os.path.join(self.bin, "asked.jsonl")
        calls = clbench.read(path) if os.path.exists(path) else []
        return [c for c in calls if arm is None or c["out"].endswith("-" + arm)]

    def path(self, *parts):
        return os.path.join(self.root, *parts)

    def rows(self, run_dir):
        return clbench.read(self.path(run_dir, "questions.jsonl"))

    def test_every_arm_gets_what_it_should_and_a_second_call_does_nothing(self):
        self.control("together", "6")
        out = self.study()
        self.assertEqual(len(out.splitlines()), 24, out)
        for word in ("right", "wrong", "score", "accuracy"):
            self.assertNotIn(word, out, "study prints no analysis")
        a, b, c, d, e, f = (self.asked(arm) for arm in "abcdef")
        self.assertEqual([len(x) for x in (a, b, c, d, e, f)], [4] * 6)
        for x in self.asked():
            self.assertEqual((x["updater"], x["path"]), ("1", self.bin + ":/usr/bin:/bin"))

        self.assertFalse(any("FEEDBACK" in x["prompt"] for x in a))
        self.assertEqual(len({x["home"] for x in a}), 4)
        self.assertEqual(len({x["cwd"] for x in a}), 4, "arm a has a project folder per question")
        self.assertEqual({tuple(x["found"]) for x in a}, {(".git",)})
        self.assertEqual(len({x["home"] for x in b}), 1)
        self.assertIn("FEEDBACK FROM PREVIOUS ACTION: 1 right", b[1]["prompt"])
        self.assertEqual((b[0]["found"], b[1]["found"]), ([".git"], [".git", "stray.txt"]))
        self.assertEqual(len({x["cwd"] for x in b + c + d + e + f}), 5, "one project folder per run directory")

        for n, (plain, noted) in enumerate(zip(b + c, e + f)):
            memory = os.path.join(noted["home"], ".claude", "projects", clbench.slug(noted["cwd"]), "memory")
            self.assertNotIn("Keep notes", plain["prompt"])
            self.assertTrue(noted["prompt"].endswith("\n\nKeep notes in %s." % memory), noted["prompt"])
            self.assertEqual(noted["prompt"].split("\n\n\n\nKeep notes")[0], plain["prompt"])
        self.assertEqual(["--plugin-dir" in x["argv"] for x in (b[0], c[0], e[0], f[0])], [False, True, False, True])

        self.assertEqual(d[0]["prompt"], b[0]["prompt"], "no history before the first question")
        for n in range(1, 4):
            self.assertTrue(d[n]["prompt"].endswith(b[n]["prompt"]), "arm d is arm b with history before it")
        history = d[3]["prompt"][:-len(b[3]["prompt"])]
        self.assertTrue(history.startswith("History of this run, oldest first.\n\nQ 1/4: made-up question"))
        self.assertTrue(history.endswith("\n\nEnd of the history.\n\n"))
        self.assertEqual(re.findall(r"FEEDBACK: stage (\d)", history), ["1", "1", "2"], "the stored result text")
        self.assertEqual(history.count("NOTICE: changed."), 1)
        self.assertEqual(history.count('{"action": "ANSWER", "content": "7"}'), 3)
        self.assertEqual([history.count("FEEDBACK: %d right" % n) for n in (1, 2, 3)], [1, 1, 0],
                         "the last question's feedback is already in arm b's prompt")

        with open(clbench.manifest_path(self.root)) as fh:
            manifest = json.load(fh)
        self.assertEqual(manifest["monot"], dict(path=self.monot, version="monot 0.0.0-made-up",
                                                 sha256=clbench.sha256(self.monot)))
        self.assertEqual((manifest["claude"]["version"], manifest["runs"], manifest["questions"], manifest["margin"]),
                         ("9.9.9 (made-up)", [0], 4, 0.03))
        self.assertEqual(manifest["clone_sha256"].keys(), set(clbench.CLONE_FILES))
        digest = clbench.sha256(clbench.manifest_path(self.root))
        for arm in "abcdef":
            rows = self.rows("run0-" + arm)
            self.assertEqual({h["manifest"] for h in rows}, {digest})
            self.assertEqual({(h["memory_files"], h["memory_chars"], h["project_files"], h["out_of_scope"],
                               h["no_transcript"]) for h in rows}, {(1, 4, 1, False, False)})
            self.assertEqual({(tuple(h["models"]), tuple(h["other_models"])) for h in rows}, {((clbench.MODEL,), ())})
            self.assertEqual("monot_mcp" in rows[0], arm in "cf")
        self.assertEqual(self.rows("run0-c")[0]["monot_mcp"], dict(history=1))
        self.assertEqual([h["index_size"] for h in self.rows("run0-f")], [4, 8, 12, 16])
        self.assertAlmostEqual(clbench.spent(self.path("run0-c")), 4 * 0.01 + 4 * 1000 * clbench.PRICE_IN / 1e6)
        self.assertFalse(glob.glob(os.path.join(self.root, "*", clbench.MARKER)))
        self.assertFalse(glob.glob(os.path.join(self.root, "**", "*.lock"), recursive=True))
        for arm in "abcdef":
            self.assertEqual({(h["study"], h["arm"], h["run"], h["plugin_fault"] if arm in "cf" else None,
                               h["memory_writes"], h["memory_reads"], h["unknown_paths"])
                              for h in self.rows("run0-" + arm)},
                             {(manifest["study_id"], arm, 0, None, 1, 0, 0)})
        self.assertEqual({h["named_memory_files"] for h in self.rows("run0-e")}, {1})

        self.assertEqual(self.study(), "")
        self.assertEqual(len(self.asked()), 24)
        s = clbench.stats(self.root)
        self.assertEqual((list(s["arms"]), list(s["contrasts"])),
                         (list("abcdef"), ["c-b", "f-e", "e-b", "d-b", "b-a", "f-c"]))
        self.assertEqual((s["exploratory"], s["verdict"]), (True, None), "one run index is not the protocol's plan")
        self.assertIn("# EXPLORATORY: not the protocol's plan\n", clbench.markdown(s))
        self.assertEqual(s["arms"]["a"]["memory_files"], {"0": 4})
        self.assertEqual(s["arms"]["b"]["memory_files"], {"0": 1})
        self.assertEqual(s["arms"]["f"]["monot"]["first_question_at_index_10"], [3])
        self.assertEqual(s["arms"]["c"]["monot"]["mcp_calls_by_tool"], dict(history=4))
        self.assertNotIn(self.dir, json.dumps(s), "the analysis holds no path")
        self.assertNotIn(self.dir, clbench.markdown(s))

    def test_run_indexes_run_one_after_the_other(self):
        self.study(arms="bc", runs="0-1")
        calls = self.asked()
        self.assertEqual([c["out"][-6:-2] for c in calls], ["run0"] * 8 + ["run1"] * 8)

    def test_arm_a_has_its_project_folders_under_its_own_arm_run(self):
        self.study(arms="a", runs="0-1")
        folders = [x["cwd"] for x in self.asked("a")]
        self.assertEqual(len(set(folders)), 8, "no two run indexes share a folder")

    def test_an_arm_d_that_runs_again_has_the_same_history(self):
        self.control("flaky-d3", "4")
        self.study(arms="d")
        self.root = os.path.join(self.dir, "straight")
        self.study(arms="d")
        calls = self.asked("d")
        again, straight = calls[-8:-4], calls[-4:]
        self.assertEqual([c["prompt"] for c in again], [c["prompt"] for c in straight])

    def test_the_spend_limit_stops_between_run_indexes_only(self):
        out = self.study(arms="a", runs="0-1", limit="0.02", code=3)
        self.assertEqual((len(self.rows("run0-a")), len(self.asked())), (4, 4), "a spend stop cuts no arm-run")
        self.assertEqual(out.splitlines()[-1], "stopped before run 1: $0.04 spent, at --max-usd-total 0.02")
        self.study(arms="a", runs="0-1")
        self.assertEqual(len(self.asked()), 8, "a higher limit goes on")
        self.assertFalse(glob.glob(os.path.join(self.root, "*.failed-*")))

    def test_a_limit_reached_by_the_last_join_exits_with_code_3(self):
        self.assertIn("$0.04 spent", self.study(arms="b", limit="0.04", code=3))
        self.assertEqual(len(self.rows("run0-b")), 4)
        log = clbench.read(self.path("study.log"))
        self.assertEqual([(e["arguments"]["max_usd_total"], e["harness_commit"]) for e in log], [(0.04, "a" * 40)])

    def test_every_run_directory_counts_in_the_spend_and_nothing_else_does(self):
        self.study(arms="b")
        for name, cost in (("run7-b.failed-1", 5), ("notes", 1000)):
            os.makedirs(self.path(name))
            with open(self.path(name, "calls.jsonl"), "w") as fh:
                fh.write('{"cost": %d}\n{"cost": 9' % cost)  # a line that another process is still writing
        with open(self.path("service.jsonl"), "a") as fh:
            fh.write('{"ok": true, "cost": 0.5}\n')
        self.assertAlmostEqual(clbench.total_spend(self.root), 5.54)

    def test_a_run_index_whose_children_exit_with_5_runs_again_and_completes(self):
        self.control("price", "0.001")
        self.control("flaky-b2", "4")  # the first attempt and its three retries
        out = self.study(arms="ab")
        self.assertIn("claude failed 4 times", out)
        self.assertIn("run 0: arm b exit 5", out)
        self.assertIn("set aside run 0 arm b: a question was interrupted", out)
        self.assertEqual((len(self.rows("run0-a")), len(self.rows("run0-b")), len(self.rows("run0-b.failed-1"))),
                         (4, 4, 1))
        first, again = self.asked("b")[0], self.asked("b")[5]  # q1, then four attempts of q2
        self.assertEqual(self.asked("b")[1]["argv"].count("--resume"), 0, "no transcript yet, so the same new session")
        self.assertEqual((again["found"], again["prompt"]), ([".git"], first["prompt"]))
        self.assertNotEqual(again["home"], first["home"], "each attempt has its own paths")
        self.assertNotEqual(again["cwd"], first["cwd"])
        s = clbench.stats(self.root)
        self.assertEqual(s["set_aside"], dict(a=0, b=1))
        self.assertAlmostEqual(s["spend"]["b"]["set_aside"], 0.01)
        self.assertAlmostEqual(s["spend"]["b"]["retained"], 0.04)
        self.assertEqual((s["arms"]["a"]["ran_without_peers"], s["arms"]["b"]["ran_without_peers"]), ([], [0]))
        self.assertAlmostEqual(clbench.total_spend(self.root), 9 * 0.01 + 2 * 0.001, msg="two service checks")

    def test_an_arm_run_set_aside_three_times_is_not_started_again(self):
        self.control("fail", "b2")
        out = self.study(arms="ab", code=1)
        self.assertIn("not started again, set aside 3 times or more: run0-b", out)
        self.assertEqual(len(glob.glob(self.path("run0-b.failed-*"))), 3)
        self.assertEqual(len(self.rows("run0-a")), 4, "the other arms of the run index finish")
        self.assertIn("not started again", self.study(arms="ab", code=1))
        self.assertEqual(len(self.asked("b")), 15, "no fourth start")
        with self.assertRaisesRegex(SystemExit, "run0-b: missing"):
            clbench.stats(self.root)

    def test_the_study_waits_until_the_service_answers(self):
        self.control("down", "2")
        out = self.study(arms="b")
        self.assertIn("the service does not answer", out)
        self.assertIn("the service answers again", out)
        self.assertEqual(len(self.rows("run0-b")), 4)
        checks = clbench.read(os.path.join(self.bin, "service.jsonl"))
        self.assertEqual([c["up"] for c in checks], [False, False, True])
        self.assertEqual({(c["update"], c["updater"]) for c in checks}, {("0", "1")})
        argv = checks[0]["argv"]
        self.assertEqual([argv[argv.index(x) + 1] for x in ("--model", "--effort", "--tools")],
                         [clbench.MODEL, clbench.EFFORT, ""])
        self.assertEqual([(c["ok"], c["reply"]) for c in clbench.read(self.path("service.jsonl"))],
                         [(False, "made-up limit"), (False, "made-up limit"), (True, " Ok\n")])

    def test_a_normal_reply_with_a_limit_message_fails_the_service_check(self):
        self.control("down", "2")
        self.control("soft", "1")
        self.assertIn("the service does not answer", self.study(arms="b"))
        self.assertEqual([c["ok"] for c in clbench.read(self.path("service.jsonl"))], [False, False, True])
        for said, ok in (("OK", True), ("ok\n", True), ("OK.", False), ("Not OK", False), ("", False)):
            reply = mock.Mock(stdout=json.dumps(dict(result=said)), stderr="", returncode=0)
            with mock.patch.object(clbench.subprocess, "run", return_value=reply):
                self.assertEqual(clbench.service_ok(self.root, self.claude), ok, said)

    def test_an_unreadable_reply_during_an_outage_writes_no_row(self):
        self.control("garble-b2", "1")
        out = self.study(arms="b")
        self.assertIn("q2 got no answer and the service does not answer", out)
        self.assertIn("run 0: arm b exit 5", out)
        self.assertEqual(len(self.rows("run0-b.failed-1")), 1)
        self.assertEqual([h["unparsed"] for h in self.rows("run0-b")], [False] * 4)

    def test_an_unreadable_reply_while_the_service_answers_stays_a_row(self):
        self.control("garble-b2", "0")
        self.study(arms="b")
        self.assertEqual([h["unparsed"] for h in self.rows("run0-b")], [False, True, False, False])
        self.assertFalse(glob.glob(self.path("*.failed-*")))

    def no_row_for_q2(self, named):
        out = self.study(arms="b")
        self.assertIn("q2: the session names %s, not only %s" % (named, clbench.MODEL), out)
        self.assertIn("run 0: arm b exit 5", out)
        self.assertEqual((len(self.rows("run0-b.failed-1")), len(self.rows("run0-b"))), (1, 4))

    def test_a_message_of_another_model_writes_no_row(self):
        self.control("fallback-b2", "1")
        self.no_row_for_q2("made-up-other-model")

    def test_a_synthetic_message_writes_no_row(self):
        self.control("synthetic-b2", "1")
        self.no_row_for_q2("<synthetic>")

    def test_with_no_transcript_the_reply_names_decide(self):
        self.control("unsaved-b2", "1")
        self.control("auxiliary-b2", "1")
        self.no_row_for_q2("made-up-small-model")

    def test_a_second_model_that_only_the_reply_names_keeps_the_row(self):
        self.control("auxiliary-b2", "1")
        self.study(arms="b")
        self.assertEqual(self.rows("run0-b")[1]["models"], sorted(["made-up-small-model", clbench.MODEL]))
        self.assertFalse(glob.glob(self.path("*.failed-*")))
        self.assertIn("made-up-small-model", clbench.stats(self.root)["arms"]["b"]["models"])

    def test_a_plugin_fault_during_an_outage_writes_no_row(self):
        self.control("faulty-c2", "1")
        out = self.study(arms="c")
        self.assertIn("q2 had a plugin fault and the service does not answer", out)
        self.assertEqual(len(self.rows("run0-c.failed-1")), 1)
        self.assertEqual([h["plugin_fault"] for h in self.rows("run0-c")], [None] * 4)

    def test_a_plugin_fault_while_the_service_answers_keeps_the_row(self):
        self.control("faulty-c2", "0")
        self.study(arms="c")
        self.assertEqual([h["plugin_fault"] for h in self.rows("run0-c")], [None, "no recall line", None, None])

    def test_the_study_pauses_before_a_second_try(self):
        self.control("flaky-b2", "4")
        with mock.patch.object(clbench, "SERVICE_WAIT", 600), mock.patch.object(clbench.time, "sleep") as nap:
            out = self.study(arms="b")
        self.assertIn("run 0 again in 600 s", out)
        self.assertEqual([c.args[0] for c in nap.call_args_list].count(600), 1)
        self.assertEqual(len(self.rows("run0-b")), 4)

    def test_only_a_higher_set_aside_limit_starts_a_worn_arm_run_again(self):
        self.control("fail", "b2")
        more = lambda n: ("--set-aside-limit", str(n))
        for n in (1, 2):
            self.assertIn("set aside %d times or more: run0-b" % n, self.study(*more(n), arms="b", code=1))
            self.assertEqual(len(glob.glob(self.path("run0-b.failed-*"))), n)
        self.control("fail")
        self.study(*more(3), arms="b")
        self.assertEqual((len(self.rows("run0-b")), len(glob.glob(self.path("run0-b.failed-*")))), (4, 2))
        self.assertEqual([e["arguments"]["set_aside_limit"] for e in clbench.read(self.path("study.log"))], [1, 2, 3])
        with self.assertRaisesRegex(SystemExit, "--set-aside-limit is 1 or more"):
            self.study(*more(0), arms="b")

    def test_a_service_that_stays_away_ends_the_study_with_code_4(self):
        self.control("down", "1000")
        with mock.patch.object(clbench, "SERVICE_LIMIT", 0):
            self.assertIn("no answer from the service", self.study(arms="b", code=4))
        self.assertEqual(self.asked(), [])

    def test_a_timeout_during_an_outage_writes_no_row(self):
        self.control("slow-b2", "1")
        with mock.patch.object(clbench.PluginArm, "timeout", 3):
            out = self.study(arms="b")
        self.assertIn("q2 timed out and the service does not answer", out)
        self.assertIn("run 0: arm b exit 5", out)
        self.assertEqual([h["timed_out"] for h in self.rows("run0-b.failed-1")], [False])
        self.assertEqual([h["timed_out"] for h in self.rows("run0-b")], [False] * 4)

    def test_a_timeout_while_the_service_answers_stays_a_timed_out_question(self):
        self.control("slow-b2", "0")
        with mock.patch.object(clbench.PluginArm, "timeout", 3):
            self.study(arms="b")
        self.assertEqual([h["timed_out"] for h in self.rows("run0-b")], [False, True, False, False])
        self.assertFalse(glob.glob(self.path("*.failed-*")))

    def cut(self, run_dir, name, keep):
        with open(self.path(run_dir, name)) as fh:
            lines = fh.readlines()
        with open(self.path(run_dir, name), "w") as fh:
            fh.writelines(lines[:keep])

    def test_a_partial_arm_run_without_a_marker_runs_again_from_question_1(self):
        self.study(arms="b")
        # As after two questions: rows, call log and count files all agree.
        for row in self.rows("run0-b")[2:]:
            os.remove(self.path("run0-b", "queries", row["session"]))
        self.cut("run0-b", "questions.jsonl", 2)
        self.cut("run0-b", "calls.jsonl", 2)
        self.assertIn("set aside run 0 arm b: 2 of 4 rows", self.study(arms="b"))
        self.assertEqual((len(self.rows("run0-b")), len(self.rows("run0-b.failed-1"))), (4, 2))
        self.assertEqual([re.search(r"Q (\d)/4", c["prompt"]).group(1) for c in self.asked("b")[4:]], list("1234"))
        self.assertEqual(self.asked("b")[4]["found"], [".git"], "and in a new project folder")

    def test_an_unterminated_count_file_line_is_an_interruption(self):
        self.study(arms="b")
        count = glob.glob(self.path("run0-b", "queries", "*"))[0]
        with open(count, "a") as fh:
            fh.write('["SELECT 2", ')
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as stop:
            clbench.calls_in(count)
        self.assertEqual(stop.exception.code, clbench.SERVICE_EXIT)
        self.assertRegex(self.study(arms="b"), "set aside run 0 arm b: queries/.* ends in a broken line")

    def test_a_blank_last_row_does_not_count(self):
        self.study(arms="b")
        self.cut("run0-b", "questions.jsonl", 3)
        with open(self.path("run0-b", "questions.jsonl"), "a") as fh:
            fh.write("\n")
        with self.assertRaisesRegex(SystemExit, "(?s)not complete.*run0-b: questions.jsonl.* cannot be read"):
            clbench.stats(self.root)
        self.assertIn("data fault in run0-b: questions.jsonl", self.study(arms="b", code=1))

    def child(self, attempt, most=3):
        """The exit code of one child of the study, run here."""
        digest = clbench.sha256(clbench.manifest_path(self.root))
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as stop:
                clbench.arm_run(self.root, "b", 0, digest, ["b"], attempt, most)
        return stop.exception.code

    def test_a_child_checks_the_marker_under_its_lock(self):
        self.study(arms="b")
        with open(self.path("run0-b", clbench.MARKER), "w"):
            pass
        self.assertEqual((self.child(1), len(self.asked())), (clbench.SERVICE_EXIT, 4))
        self.assertEqual(len(glob.glob(self.path("run0-b.failed-*"))), 1)
        for arm, k, given in (("c", 0, None), ("b", 1, None), ("b", 0, "another")):
            with self.assertRaisesRegex(SystemExit, "not part of the plan"):
                clbench.arm_run(self.root, arm, k, given or clbench.sha256(clbench.manifest_path(self.root)),
                                ["b"], 1, 3)

    def test_a_child_with_a_wrong_attempt_number_does_no_work(self):
        self.study(arms="b")
        os.rename(self.path("run0-b"), self.path("run0-b.failed-1"))
        for attempt, most in ((1, 3), (3, 3), (2, 1)):  # late, early, past the limit
            self.assertEqual(self.child(attempt, most), clbench.SERVICE_EXIT)
        self.assertEqual(len(self.asked()), 4)
        self.assertEqual(os.listdir(self.path("run0-b")), [])

    def test_the_outage_check_comes_before_any_wait_for_monot(self):
        order, check, end = os.path.join(self.dir, "order"), clbench.service_ok, clbench.PluginArm.end

        def noted(word, fn):
            def call(*args):
                with open(order, "a") as fh:
                    fh.write(word + "\n")
                return fn(*args)
            return call

        self.control("slow-c2", "0")
        with mock.patch.object(clbench.PluginArm, "timeout", 3), mock.patch.object(clbench.PluginArm, "end",
                                                                                  noted("monot", end)), \
                mock.patch.object(clbench, "service_ok", noted("check", check)):
            self.study(arms="c")
        with open(order) as fh:  # before the run index; q1; q2: the time-out's check, Monot, then the plugin fault's
            self.assertEqual(fh.read().split()[:5], ["check", "monot", "check", "monot", "check"])

    def test_tokens_that_are_not_a_number_keep_the_row_and_leave_the_cost_unknown(self):
        self.control("badtokens", "1")
        self.study(arms="c")
        self.assertEqual([h["plugin_fault"] for h in self.rows("run0-c")], [None] * 4)
        s = clbench.stats(self.root)
        self.assertEqual((s["arms"]["c"]["monot_usd"], s["arms"]["c"]["accounting_faults"]), (None, 4))
        self.assertAlmostEqual(s["spend"]["c"]["retained"], 0.04, msg="the known part")
        self.assertIn("| c |", clbench.markdown(s))
        with contextlib.redirect_stdout(io.StringIO()) as out:
            clbench.report([self.path("run0-c")])
        self.assertIn("| - |", out.getvalue())

    def test_each_set_aside_keeps_the_reason_that_the_stopped_process_gave(self):
        self.control("flaky-b2", "4")
        self.study(arms="b")
        os.remove(self.path("run0-b", "queries", self.rows("run0-b")[3]["session"]))  # as after a crash at question 4
        self.cut("run0-b", "questions.jsonl", 3)
        self.cut("run0-b", "calls.jsonl", 3)
        self.study(arms="b")
        s = clbench.stats(self.root)
        first, second = s["set_aside_reasons"]["b"]
        self.assertEqual((first["run"], first["directory"]), (0, "run0-b.failed-1"))
        self.assertIn("claude failed 4 times", first["reason"])
        self.assertEqual(second["reason"], "3 of 4 rows")  # the parent's finding: the process wrote none
        self.assertIn("| b | 0 | claude failed 4 times", clbench.markdown(s))
        self.assertNotIn(self.dir, json.dumps(s))

    def test_a_set_aside_that_the_parent_finds_keeps_its_finding_as_the_reason(self):
        self.study(arms="b")
        found = "made up: %s/x for a@made-up.example.org" % self.root
        with mock.patch.object(clbench, "not_done", lambda *a: found):
            with mock.patch.object(clbench, "interrupted", lambda out: found):
                with contextlib.redirect_stdout(io.StringIO()) as printed:
                    clbench.clear(self.path("run0-b"), 0, "b", 4, "id", "digest")
        self.assertIn("set aside run 0 arm b: " + found, printed.getvalue())
        with open(self.path("run0-b.failed-1", clbench.STOPPED)) as fh:
            self.assertEqual(fh.read(), "made up: ROOT/x for <email>\n")

    def test_a_reason_holds_no_home_path_root_or_address(self):
        os.makedirs(self.root)
        home = os.path.expanduser("~")
        clbench.note_stop(self.root, "failed: %s/x %s/.claude\nfor a.b+c@made-up.example.org" % (self.root, home), self.root)
        with open(self.path(clbench.STOPPED)) as fh:
            self.assertEqual(fh.read(), "failed: ROOT/x ~/.claude for <email>\n")

    def test_a_second_study_on_the_root_exits(self):
        with clbench.lock(os.path.join(self.root, "study.lock")):
            with self.assertRaisesRegex(SystemExit, "study.lock is held by process %d" % os.getpid()):
                self.study(arms="b")
        self.assertEqual(self.asked(), [])

    def test_rows_of_another_arm_are_a_data_fault(self):
        self.study(arms="bc")
        shutil.copy(self.path("run0-b", "questions.jsonl"), self.path("run0-c", "questions.jsonl"))
        with self.assertRaisesRegex(SystemExit, "one session is in run0-b and in run0-c"):
            clbench.stats(self.root)
        self.assertIn("data fault in run0-c: row 1 is not this study's row", self.study(arms="bc", code=1))
        self.assertFalse(glob.glob(self.path("*.failed-*")), "a complete arm-run is never set aside for its data")

    def test_only_runs_a_part_of_the_plan(self):
        with self.assertRaisesRegex(SystemExit, "outside the plan: 3"):
            self.study("--only", "2-3", arms="b", runs="0-2")
        self.assertFalse(os.path.exists(self.root))
        self.study("--only", "0-1", arms="ab", runs="0-2")
        self.assertEqual(sorted(os.path.basename(d[0]) for d in clbench.run_dirs(self.root)),
                         ["run0-a", "run0-b", "run1-a", "run1-b"])
        with open(clbench.manifest_path(self.root)) as fh:
            self.assertEqual(json.load(fh)["runs"], [0, 1, 2])
        self.assertEqual(len({x["cwd"] for x in self.asked("a")}), 8, "arm a: a folder per arm-run and question")
        self.study("--only", "2", arms="ab", runs="0-2")
        self.assertEqual(len(clbench.run_dirs(self.root)), 6)

    def test_a_plugin_failure_after_the_answer_keeps_the_row(self):
        self.control("nolog", "1")
        self.study(arms="c")
        rows = self.rows("run0-c")
        self.assertEqual([(h["plugin_fault"], h["index_size"], h["correct"]) for h in rows],
                         [("no Monot log", None, True)] * 4)
        self.assertFalse(glob.glob(self.path("run0-c", clbench.MARKER)))
        self.assertEqual(clbench.stats(self.root)["arms"]["c"]["plugin_faults"], 4)
        self.root = os.path.join(self.dir, "late")
        with mock.patch.object(clbench.PluginArm, "end", side_effect=subprocess.TimeoutExpired("monot", 1)):
            self.study(arms="c")
        self.assertEqual([(h["plugin_fault"], h["extract"]) for h in self.rows("run0-c")],
                         [("TimeoutExpired", "error")] * 4)

    def test_a_broken_last_line_sets_the_arm_run_aside(self):
        self.study(arms="b")
        with open(self.path("run0-b", "questions.jsonl"), "a") as fh:
            fh.write('{"question_num": 5')
        self.assertIn("ends in a broken line", self.study(arms="b"))
        self.assertEqual((len(self.rows("run0-b")), os.path.isdir(self.path("run0-b.failed-1"))), (4, True))

    def test_a_file_call_outside_the_arms_folders_takes_the_reward(self):
        self.control("outside", "c2")
        self.study(arms="bc")
        self.assertEqual([h["out_of_scope"] for h in self.rows("run0-c")], [False, True, False, False])
        audit = clbench.read(self.path("run0-c", "audit.jsonl"))
        self.assertEqual([x["path"] for x in audit if not x["inside"]], [os.path.join(self.bin, "asked.jsonl")])
        self.assertEqual({x["tool"] for x in audit}, {"Read", "Write"})
        s = clbench.stats(self.root)
        self.assertEqual((s["arms"]["c"]["out_of_scope"], s["arms"]["c"]["accuracy"]), (1, 1.0))
        self.assertAlmostEqual(s["contrasts"]["c-b"]["difference"], (0 - 14 / 15) / 4)

    def test_a_call_on_the_null_device_is_marked_and_costs_nothing(self):
        self.control("null", "b2")
        self.study(arms="b")
        self.assertEqual([(h["out_of_scope"], h["reward"] > 0) for h in self.rows("run0-b")], [(False, True)] * 4)
        audit = clbench.read(self.path("run0-b", "audit.jsonl"))
        self.assertEqual([(x["tool"], x["inside"]) for x in audit if x.get("null_device")],
                         [("Write", False), ("Read", False)])
        s = clbench.stats(self.root)
        self.assertEqual((s["arms"]["b"]["null_device_calls"], s["arms"]["b"]["out_of_scope"]), (2, 0))
        self.assertIn("| Calls on the null device |", clbench.markdown(s))

    def test_a_repair_turn_is_not_paid_twice(self):
        self.control("repair", "b1")
        self.study(arms="b")
        first = self.rows("run0-b")[0]
        self.assertEqual((first["turns"], first["cost_usd"]), (2, 0.02))
        self.assertAlmostEqual(clbench.spent(self.path("run0-b")), 0.05)

    def test_another_setup_is_refused(self):
        self.study(arms="b")
        for kw, key in ((dict(arms="bc"), "arms"), (dict(arms="b", runs="0-1"), "runs")):
            with self.assertRaisesRegex(SystemExit, "differs from this call in: %s" % key):
                self.study(**kw)
        with self.assertRaisesRegex(SystemExit, "differs from this call in: questions"):
            self.study("--questions", "2", arms="b")
        with open(os.path.join(self.clone, clbench.CLONE_FILES[2]), "a") as fh:
            fh.write("edited\n")
        with self.assertRaisesRegex(SystemExit, "differs from this call in: clone_sha256"):
            self.study(arms="b")
        with open(self.monot, "a") as fh:
            fh.write("# another build\n")
        with self.assertRaisesRegex(SystemExit, "clone_sha256, monot"):
            self.study(arms="b")
        self.dirty = " M eval/clbench.py"
        with self.assertRaisesRegex(SystemExit, "commit first"):
            self.study(arms="b")

    def test_a_relative_executable_or_a_claude_of_another_name_is_refused(self):
        for more, want in ((("--monot", "monot-9"), "--monot takes"), (("--claude", self.monot), "--claude takes")):
            with self.assertRaisesRegex(SystemExit, want):
                self.study(*more, arms="b")

    def test_a_lock_of_a_gone_process_is_taken_over(self):
        out = os.path.join(self.dir, "run0-b")
        path = clbench.lock_file(out)
        self.assertEqual(path, os.path.join(self.dir, "locks", "run0-b.lock"), "a rename of the run cannot move it")
        with clbench.lock(path):
            with self.assertRaisesRegex(SystemExit, "held by process %d" % os.getpid()):
                with clbench.lock(path):
                    pass
        gone = subprocess.Popen(["true"])
        gone.wait()
        with open(path, "w") as fh:
            fh.write(str(gone.pid))
        with clbench.lock(path):
            with open(path) as fh:
                self.assertEqual(fh.read(), str(os.getpid()))
        self.assertFalse(os.path.exists(path))

    def test_a_path_is_inside_by_file_identity(self):
        home = os.path.join(self.dir, "home")
        os.makedirs(os.path.join(home, "notes"))
        self.assertTrue(clbench.inside(os.path.join(home, "notes", "new.md"), [home]))
        self.assertFalse(clbench.inside(os.path.join(home, "..", "other.md"), [home]))
        self.assertFalse(clbench.inside(home + "-sibling", [home]))
        os.symlink(self.bin, os.path.join(home, "out"))
        self.assertFalse(clbench.inside(os.path.join(home, "out", "claude"), [home]))
        upper = os.path.join(self.dir, "HOME", "notes", "new.md")
        if os.path.exists(os.path.join(self.dir, "HOME")):  # a file system that ignores letter case
            self.assertTrue(clbench.inside(upper, [home]))

    def test_every_call_of_a_transcript_is_read(self):
        path = os.path.join(self.dir, "s.jsonl")
        block = lambda given: json.dumps(dict(type="assistant", message=dict(content=[dict(
            type="tool_use", id="1", name="Read", input=given)])))
        with open(path, "w") as fh:
            fh.write(block(dict(file_path="a")) + "\n" + block(dict(file_path="b")) + "\n" + block(dict()))
        self.assertEqual(clbench.tool_uses(path), [("Read", dict(file_path="a")), ("Read", dict(file_path="b")),
                                                   ("Read", dict())])

    def test_arms_d_e_and_f_need_the_plugin_path(self):
        for arm in "def":
            with self.assertRaisesRegex(SystemExit, "arm %s runs with --plugin only" % arm):
                clbench.main(["run", "--arm", arm])

    def test_a_spend_limit_is_positive_and_finite_and_a_range_goes_up(self):
        for bad in ("0", "-1", "nan", "inf"):
            with self.assertRaises(clbench.argparse.ArgumentTypeError):
                clbench.money(bad)
        self.assertEqual(clbench.run_range("0-2,9"), [0, 1, 2, 9])
        for bad in ("0-4,14-5", "3-1", "0,0"):
            with self.assertRaises(clbench.argparse.ArgumentTypeError):
                clbench.run_range(bad)


class History(unittest.TestCase):
    def test_the_history_holds_the_stored_text_and_ends_at_the_first_statement_past_the_budget(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        with open(os.path.join(d, "s1"), "w") as fh:
            for n in range(1, 18):
                fh.write(json.dumps(["SELECT %d" % n, "made-up result %d" % n]) + "\n")
        t = dict(T, QUESTION_TEMPLATE="{question_text}\nActions:\n", ICL_FEEDBACK="FEEDBACK: {content}")
        h = dict(session="s1", query_tool_calls=17, submitted_answer="41")
        with mock.patch.object(clbench, "run_sql") as sql:
            text = clbench.icl_entry(t, dict(question="How many?"), h, 0, 40, d)
        sql.assert_not_called()
        self.assertEqual(re.findall(r"FEEDBACK: made-up result (\d+)", text), [str(n) for n in range(1, 16)])
        self.assertTrue(text.endswith("query tool: SELECT 16"), "nothing after it, and no answer")
        with self.assertRaisesRegex(SystemExit, "17 statements, the question row says 3"):
            clbench.icl_entry(t, dict(question="How many?"), dict(h, query_tool_calls=3), 0, 40, d)

    def test_the_observation_format_is_read_from_the_system_file(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        path = os.path.join(d, "system.py")
        with open(path, "w") as fh:
            fh.write('class S:\n    def observe(self, o):\n        content = o.text\n'
                     '        self.add("user", f"SEEN> {content}")\n')
        self.assertEqual(clbench.observation_format(path), "SEEN> {content}")


def made_up_study(root, clone, regrets):
    """A study root from {arm: {run index: [regret of each question]}}; a regret of 15 is a wrong answer. Questions 1
    and 2 come before the schema change, 3 and 4 after it."""
    runs = sorted({k for by_run in regrets.values() for k in by_run})
    os.makedirs(root)
    with open(clbench.manifest_path(root), "w") as fh:
        json.dump(dict(study_id="made-up-study", runs=runs, arms={arm: clbench.ARMS[arm] for arm in regrets},
                       questions=4, margin=0.03, model=clbench.MODEL, effort=clbench.EFFORT, tools=clbench.TOOLS,
                       pin=clbench.PIN, harness_commit="a" * 40, plugin_sha256="b" * 64,
                       monot=dict(path="/made/up/monot", version="monot 0", sha256="f" * 64),
                       claude=dict(path="/made/up/claude", version="1.0", sha256="e" * 64),
                       clone_sha256={n: clbench.sha256(os.path.join(clone, n)) for n in clbench.CLONE_FILES}), fh)
    for arm, by_run in regrets.items():
        for k, values in by_run.items():
            out = os.path.join(root, "run%d-%s" % (k, arm))
            os.makedirs(os.path.join(out, "queries"))
            digest = clbench.sha256(clbench.manifest_path(root))
            with open(os.path.join(out, "meta.json"), "w") as fh:
                json.dump(dict(arm=arm, run=k, manifest=digest), fh)
            sequence = clbench.order(*clbench.questions(), k)
            with open(os.path.join(out, "questions.jsonl"), "w") as fh:
                for num, (q, value) in enumerate(zip(sequence, values), 1):
                    session, right = "%d-%s-%d" % (k, arm, num), value < 15
                    count = os.path.join(out, "queries", session)
                    with open(count, "w") as record:
                        record.write('["SELECT 1", "made up"]\n' * value)
                    with open(os.path.join(out, "calls.jsonl"), "a") as calls:
                        calls.write(json.dumps(dict(session=session, question_id=q["question_id"], cost=0.5)) + "\n")
                    fh.write(json.dumps(dict(
                        study="made-up-study", manifest=digest, arm=arm, run=k, question_id=q["question_id"],
                        question_num=num, session=session, correct=right,
                        submitted_answer="7" if right else "/made/up/path", num_queries=value, query_tool_calls=value,
                        cost_usd=0.5, turns=1, timed_out=False, unparsed=False, budget_exceeded=False, other_models=[],
                        out_of_scope=False, reward=1 - (value if right else 15) / 15, extract="done",
                        count_sha256=clbench.sha256(count))) + "\n")


def power(runs, sd, difference, studies=100000, seed=20261228):
    """Studies of `runs` run indexes whose c-b differences are normal with mean `difference` and SD `sd`: the share
    with "c above b", the share with "no difference at 0.03", and the mean half-width. A study's mean and variance are
    drawn from their own distributions, which are independent for normal values."""
    rng, above, same, width = random.Random(seed), 0, 0, 0.0
    for _ in range(studies):
        mean = rng.gauss(difference, sd / runs ** 0.5)
        spread = sd * (rng.gammavariate((runs - 1) / 2, 2) / (runs - 1)) ** 0.5
        half = clbench.T975[runs - 2] * spread / runs ** 0.5
        said = clbench.verdict((mean - half, mean + half))
        above += said.startswith("c above b")
        same += said.startswith("no difference")
        width += half
    return above / studies, same / studies, width / studies


class Protocol(unittest.TestCase):
    def test_the_power_table_is_what_the_simulation_gives(self):
        with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "CLBENCH.md")) as fh:
            text = fh.read()
        rows = re.findall(r"^\| (\d+) \| (0\.\d+) \| (\+?0(?:\.\d+)?) \| ([\d.]+)% \| ([\d.]+)% \| (0\.\d+) \|$", text, re.M)
        self.assertEqual([(int(r), float(sd), float(d)) for r, sd, d, *_ in rows],
                         [(r, sd, d) for r in (15, 30, 50) for sd in (0.06, 0.108) for d in (0, 0.03, 0.05, 0.10)])
        for runs, sd, difference, above, same, width in rows:
            got = power(int(runs), float(sd), float(difference))
            self.assertAlmostEqual(100 * got[0], float(above), delta=0.5)
            self.assertAlmostEqual(100 * got[1], float(same), delta=0.5)
            self.assertAlmostEqual(got[2], float(width), delta=0.0005)

    def test_the_protocol_names_the_fixed_settings(self):
        with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "CLBENCH.md")) as fh:
            text = fh.read()
        for want in ("Run indexes: RUNS = 50", "--max-usd-total 990", clbench.PIN, clbench.MODEL, "v0.41.0"):
            self.assertIn(want, text)
        self.assertNotIn("TBD", text)


class Stats(unittest.TestCase):
    """c beats b by 6 queries on one question of run index 0, two of index 1 and three of index 2. Over 4 questions and
    a budget of 15 that is a difference in score of 0.1, 0.2 and 0.3 per run index: mean 0.2, standard deviation 0.1,
    t-interval 0.2 +- 4.3027 * 0.1 / sqrt(3) = 0.2 +- 0.24841."""

    B = {k: [9, 9, 9, 9] for k in range(3)}
    C = {0: [3, 9, 9, 9], 1: [3, 3, 9, 9], 2: [3, 3, 3, 9]}
    D = {k: [3, 3, 3, 3] for k in range(3)}

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.dir)
        self.clone = os.path.join(self.dir, "clone")
        for name in clbench.CLONE_FILES:
            os.makedirs(os.path.dirname(os.path.join(self.clone, name)), exist_ok=True)
            with open(os.path.join(self.clone, name), "w") as fh:
                fh.write("made up\n")
        ask = lambda i: dict(question_id=i, answer="7", answer_type="integer")
        plan = dict(arms="bc", runs=[0, 1, 2], questions=4, monot="f" * 64, claude="e" * 64)
        for patch in (mock.patch.object(clbench, "CLONE", self.clone), mock.patch.object(clbench, "PRE", 2),
                      mock.patch.object(clbench, "PLAN", plan),
                      mock.patch.object(clbench, "questions", lambda: ([ask(1), ask(2)], [ask(3), ask(4)]))):
            patch.start()
            self.addCleanup(patch.stop)

    def root(self, name="root", **arms):
        root = os.path.join(self.dir, name)
        made_up_study(root, self.clone, {k: dict(v) for k, v in (arms or dict(b=self.B, c=self.C)).items()})
        return root

    def edit_rows(self, path, change):
        with open(path) as fh:
            rows = [json.loads(line) for line in fh]
        with open(path, "w") as fh:
            fh.writelines(json.dumps(h) + "\n" for h in change(rows))

    def test_the_primary_contrast_matches_the_numbers_worked_out_by_hand(self):
        s = clbench.stats(self.root())
        c = s["contrasts"]["c-b"]
        self.assertEqual((c["runs"], c["pairs"]), ([0, 1, 2], 12))
        for got, want in zip(c["run_differences"] + [c["difference"]], [0.1, 0.2, 0.3, 0.2]):
            self.assertAlmostEqual(got, want)
        for got, want in zip(c["t_interval"], [0.2 - 0.24841, 0.2 + 0.24841]):
            self.assertAlmostEqual(got, want, places=4)
        self.assertAlmostEqual(c["first_half"], 30 / (15 * 6))
        self.assertAlmostEqual(c["second_half"], 6 / (15 * 6))
        self.assertEqual((c["accuracy_difference"], c["only_first_right"], c["only_second_right"]), (0, 0, 0))
        self.assertEqual(s["verdict"], "inconclusive at this sample size")
        self.assertEqual(s["arms"]["c"]["run_scores"].keys(), {"0", "1", "2"})
        self.assertAlmostEqual(s["arms"]["b"]["score"], 1 - 9 / 15)
        self.assertEqual((s["arms"]["c"]["agent_usd"], s["arms"]["c"]["mean_queries"]), (6.0, 6.0))
        self.assertEqual(s["arms"]["c"]["monot"]["extraction_ends"], dict(done=12))
        self.assertEqual((list(s["contrasts"]), s["history_share"]), (["c-b"], {}))
        self.assertIn("**Verdict (c-b, margin 0.03): inconclusive", clbench.markdown(s))

    def test_the_history_share_is_a_ratio_of_mean_differences(self):
        with mock.patch.dict(clbench.PLAN, arms="bcd"):
            s = clbench.stats(self.root(b=self.B, c=self.C, d=self.D))
        # c-b is 0.2 and d-b is (9 - 3) / 15 = 0.4.
        self.assertAlmostEqual(s["history_share"]["(c-b)/(d-b)"], 0.5)
        self.assertEqual(s["verdict"], "inconclusive at this sample size", "d-b does not change how c-b is read")
        self.assertIn("Share of the history gain (c-b)/(d-b): 0.50.", clbench.markdown(s))

    def test_stats_prints_markdown_and_writes_the_same_numbers(self):
        out, path = io.StringIO(), os.path.join(self.dir, "out.json")
        with contextlib.redirect_stdout(out):
            clbench.main(["stats", self.root(), "--json", path])
        with open(path) as fh:
            self.assertEqual(json.load(fh)["verdict"], "inconclusive at this sample size")
        self.assertIn("| c-b | 3 | +0.2000 |", out.getvalue())

    def test_accuracy_counts_the_pairs_where_one_arm_is_right(self):
        row = lambda qid, value: dict(question_id=qid, question_num=qid, correct=value < 15, num_queries=value)
        with mock.patch.object(clbench, "PRE", 20):
            c = clbench.contrast({0: [row(1, 2), row(2, 15), row(3, 2)]}, {0: [row(3, 15), row(2, 2), row(1, 2)]})
        self.assertEqual((c["accuracy_difference"], c["only_first_right"], c["only_second_right"]), (0, 1, 1))
        self.assertEqual((c["difference"], c["t_interval"], c["second_half"]), (0, None, None))

    def test_each_verdict(self):
        for interval, want in (((0.04, 0.09), "c above b"),
                               ((-0.09, -0.04), "c below b"),
                               ((-0.02, 0.02), "no difference at 0.03"),
                               ((-0.01, 0.05), "inconclusive at this sample size"),
                               ((-0.03, 0.03), "inconclusive at this sample size"),
                               ((0.0, 0.02), "no difference at 0.03"),
                               ((0.01, 0.02), "c above b (the whole interval also lies inside the margin of 0.03)"),
                               ((-0.02, -0.01), "c below b (the whole interval also lies inside the margin of 0.03)"),
                               (None, "inconclusive at this sample size")):
            self.assertEqual(clbench.verdict(interval), want, interval)

    def test_the_history_share_is_undefined_when_history_gains_nothing(self):
        s = clbench.stats(self.root(b=self.B, c=self.C, d=self.B))
        self.assertEqual(s["history_share"], {"(c-b)/(d-b)": "undefined"})
        self.assertIn("(c-b)/(d-b): undefined.", clbench.markdown(s))

    def test_a_plan_that_is_not_the_protocols_gets_no_verdict(self):
        root = self.root()
        for key, value in (("runs", [0, 1]), ("questions", 40), ("monot", "0" * 64), ("claude", "0" * 64)):
            with mock.patch.dict(clbench.PLAN, {key: value}):
                s = clbench.stats(root)
            self.assertEqual((s["exploratory"], s["verdict"]), (True, None), key)
            self.assertNotIn("Verdict", clbench.markdown(s))

    def test_an_unfinished_study_gets_no_verdict(self):
        short = lambda rows: rows[:3]
        for name, change, want in (
                ("rows", lambda d: self.edit_rows(d, short), "run1-c: 3 of 4 rows"),
                ("order", lambda d: self.edit_rows(d, lambda r: r[::-1]), "run1-c: row 1 is not this study's row"),
                ("field", lambda d: self.edit_rows(d, lambda r: [dict(r[0], correct="yes")] + r[1:]),
                 "run1-c: row 1 has a missing or invalid field"),
                ("study", lambda d: self.edit_rows(d, lambda r: r[:3] + [dict(r[3], study="other")]),
                 "run1-c: row 4 is not this study's row"),
                ("session", lambda d: self.edit_rows(d, lambda r: r[:3] + [dict(r[3], session=r[0]["session"])]),
                 "run1-c: row 4 has no session of its own"),
                ("right", lambda d: self.edit_rows(d, lambda r: [dict(r[0], submitted_answer="8")] + r[1:]),
                 "run1-c: row 1: right does not agree"),
                ("reward", lambda d: self.edit_rows(d, lambda r: [dict(r[0], reward=1.0)] + r[1:]),
                 "run1-c: row 1: the reward does not agree"),
                ("count", lambda d: self.edit_rows(d, lambda r: [dict(r[0], query_tool_calls=2)] + r[1:]),
                 "run1-c: row 1 does not agree with the count file"),
                ("flags", lambda d: self.edit_rows(d, lambda r: [dict(r[0], timed_out=True)] + r[1:]),
                 "run1-c: row 1: its flags do not agree"),
                ("blank", lambda d: self.edit_file(d, lambda lines: lines[:-1] + ["\n"]),
                 "run1-c: questions.jsonl, calls.jsonl or meta.json cannot be read"),
                ("calls", lambda d: shutil.copy(d.replace("run1-c", "run1-b").replace("questions", "calls"),
                                                d.replace("questions", "calls")),
                 "run1-c: calls.jsonl and the rows name different sessions"),
                ("record", lambda d: self.edit_file(self.count_file(d), lambda lines: ["800\n"] + lines[1:]),
                 "run1-c: row .*not a query record"),
                ("changed", lambda d: self.edit_file(
                    self.count_file(d), lambda lines: [lines[0].replace("made up", "other")] + lines[1:]),
                 "run1-c: row .*changed after the row was written"),
                ("gone", lambda d: shutil.rmtree(os.path.dirname(d)), "run1-c: missing"),
                ("name", lambda d: shutil.copytree(os.path.dirname(d), os.path.join(os.path.dirname(d), "..", "empty"))
                 and os.makedirs(os.path.join(os.path.dirname(d), "..", "run01-c")), "run01-c: not planned or not the"),
                ("extra", lambda d: os.makedirs(os.path.join(os.path.dirname(os.path.dirname(d)), "run9-c")),
                 "run9-c: not planned")):
            with self.subTest(name):
                root = self.root(name)
                change(os.path.join(root, "run1-c", "questions.jsonl"))
                with self.assertRaisesRegex(SystemExit, "(?s)not complete.*" + want):
                    clbench.stats(root)
                s = clbench.stats(root, incomplete=True)
                self.assertIsNone(s["verdict"])
                self.assertEqual(s["complete_runs"], [0, 1, 2] if name in ("name", "extra") else [0, 2], name)
                self.assertEqual(s["contrasts"]["c-b"]["runs"], s["complete_runs"])
                text = clbench.markdown(s)
                self.assertTrue(text.startswith("# INCOMPLETE - exploratory\n"))
                self.assertNotIn("Verdict", text)

    def edit_file(self, path, change):
        with open(path) as fh:
            lines = fh.readlines()
        with open(path, "w") as fh:
            fh.writelines(change(lines))

    def count_file(self, rows_path):
        """The count file of the first row that made a query."""
        session = next(h["session"] for h in clbench.read(rows_path) if h["query_tool_calls"])
        return os.path.join(os.path.dirname(rows_path), "queries", session)

    def test_a_manifest_changed_after_the_run_gets_no_verdict(self):
        root = self.root("hashes")
        with open(clbench.manifest_path(root)) as fh:
            manifest = json.load(fh)
        manifest["claude"]["sha256"] = "0" * 64
        with open(clbench.manifest_path(root), "w") as fh:
            json.dump(manifest, fh)
        with self.assertRaisesRegex(SystemExit, "run0-b: meta.json names another arm, run index or manifest"):
            clbench.stats(root)

    def test_monot_log_values_of_a_wrong_shape_raise_in_no_reader(self):
        path = os.path.join(tempfile.mkdtemp(), "monot.jsonl")
        self.addCleanup(shutil.rmtree, os.path.dirname(path))
        with open(path, "w") as fh:
            for line in (dict(event="recall", session="s", index_size="ten", injected=3, dropped="rot"),
                         dict(event="recall", session="s", index_size=4, dropped=dict(rot="x")),
                         dict(event="pick_drop", session=["s"], reason={}),
                         dict(event="extract", session="s", tokens_out=float("nan"))):
                fh.write(json.dumps(line) + "\n")
        lines = clbench.monot_lines(path)
        self.assertEqual(clbench.monot_counts(lines, "s")["index_size"], 4)
        self.assertIsNone(clbench.monot_cost(lines))
        self.assertEqual([bool(e.get("bad")) for e in lines], [True, True, False, True])

    def test_the_share_of_arm_runs_with_a_memory_file_and_their_mean_characters(self):
        root = self.root("memory")
        for k, files in ((0, 0), (1, 1), (2, 2)):
            path = os.path.join(root, "run%d-c" % k, "questions.jsonl")
            self.edit_rows(path, lambda rows: [dict(h, memory_files=files, memory_chars=30 * files) for h in rows])
        s = clbench.stats(root)
        self.assertEqual((s["arms"]["c"]["memory_run_share"], s["arms"]["c"]["memory_chars_mean"],
                          s["arms"]["b"]["memory_run_share"]), (2 / 3, 30, 0))
        self.assertIn("| 0.67 | 30 |", clbench.markdown(s))

    def test_the_export_holds_the_allowed_fields_and_no_answer(self):
        root, path = self.root(), os.path.join(self.dir, "rows.jsonl")
        self.edit_rows(os.path.join(root, "run0-b", "questions.jsonl"),
                       lambda r: [dict(r[0], plugin_fault="/made/up/reason")] + r[1:])
        with contextlib.redirect_stdout(io.StringIO()):
            clbench.main(["stats", root, "--export", path])
        with open(path) as fh:
            text = fh.read()
        rows = [json.loads(line) for line in text.splitlines()]
        self.assertEqual(len(rows), 24)
        self.assertEqual(set(rows[0]), set(clbench.EXPORT))
        self.assertEqual((rows[0]["study"], rows[0]["position"], rows[0]["plugin_fault"]), ("made-up-study", 1, True))
        self.assertNotIn("/made/up", text)

    def test_the_margin_is_fixed(self):
        root = self.root()
        with open(clbench.manifest_path(root)) as fh:
            manifest = json.load(fh)
        with open(clbench.manifest_path(root), "w") as fh:
            json.dump(dict(manifest, margin=0.5), fh)
        with self.assertRaisesRegex(SystemExit, "differs from the fixed margin"):
            clbench.stats(root)
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            clbench.main(["stats", root, "--margin", "0.5"])

    def test_fifty_run_indexes_take_the_quantile_of_49_degrees_of_freedom(self):
        means = [0.1, -0.1] * 25
        low, high = clbench.t_interval(means)
        self.assertAlmostEqual((high - low) / 2, 2.0096 * statistics.stdev(means) / 50 ** 0.5)

    def test_the_t_table_matches_the_integrated_density(self):
        def mass(q, df, n=2000):
            """P(0 < T < q) by Simpson's rule over Student's t density."""
            c = math.exp(math.lgamma((df + 1) / 2) - math.lgamma(df / 2)) / math.sqrt(df * math.pi)
            f = lambda x: c * (1 + x * x / df) ** (-(df + 1) / 2)
            h = q / n
            return (f(0) + f(q) + sum((4 if i % 2 else 2) * f(i * h) for i in range(1, n))) * h / 3
        self.assertEqual(len(clbench.T975), 60)
        for df, q in enumerate(clbench.T975, 1):
            self.assertTrue(mass(q - 0.00006, df) < 0.475 < mass(q + 0.00006, df), (df, q))


if __name__ == "__main__":
    unittest.main()

"""Unit tests for clbench.py's pure parts, on made-up templates, questions and a made-up database."""
import json
import os
import shutil
import sqlite3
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
            self.assertEqual(fh.read().splitlines(), ['provider = "claude-code"', "pick = false"])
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
            if "args" in a:
                self.assertEqual([b["command"]] + b["args"], ["env", clbench.ENTRYPOINT, "monot"] + a["args"])
            else:
                self.assertEqual(b["command"].replace("env %s " % clbench.ENTRYPOINT, ""), a["command"])
                self.assertIn("exec env %s monot handoff" % clbench.ENTRYPOINT, b["command"])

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
        self.assertEqual(arm.folder, os.path.join(self.dir, "root", "made-up-run", "proj"))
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

    def test_the_server_lists_one_tool_and_answers_a_call(self):
        ask = lambda method, params=None: clbench_sql.reply(dict(id=1, method=method, params=params), lambda s: s)
        self.assertEqual([t["name"] for t in ask("tools/list")["result"]["tools"]], ["query"])
        called = ask("tools/call", dict(name="query", arguments=dict(sql="SELECT 1")))
        self.assertEqual(called["result"]["content"], [dict(type="text", text="SELECT 1")])
        self.assertIn("error", ask("tools/call", dict(name="other")))
        self.assertIsNone(clbench_sql.reply(dict(method="notifications/initialized"), None))

    def test_one_prompt_then_one_repair_on_the_same_session(self):
        t = dict(T, QUESTION_TEMPLATE="{question_text}\nActions:\n")
        for used, right in ((3, True), (16, False)):
            arm = mock.Mock(mhome=None)
            arm.count.return_value = os.path.join(self.dir, "count%d" % used)
            arm.end.return_value = {}
            with open(arm.count.return_value, "w") as fh:
                fh.write("x\n" * used)
            arm.claude.side_effect = [dict(result="no json", total_cost_usd=0.5),
                                      dict(result='{"action": "ANSWER", "content": "7"}', total_cost_usd=0.25)]
            q = dict(question_id="made-up", question="How many?", answer="7", answer_type="integer")
            h = clbench.ask_tool(arm, t, q, 1, 40, None, None, mock.Mock())
            first, second = arm.claude.call_args_list
            self.assertEqual((first.args[1], first.args[2], second.args[2]), (second.args[1], True, False))
            self.assertEqual((h["correct"], h["budget_exceeded"], h["num_queries"], h["turns"], h["cost_usd"]),
                             (right, not right, used, 2, 0.75))

    def test_counts_come_from_the_sessions_own_log_lines(self):
        lines = [dict(event="recall", session="s1", injected=["a", "b"]), dict(event="pick", session="s1", memory="a"),
                 dict(event="pick", session="s1", memory=None, skip="cap"), dict(event="deliver", session="s1"),
                 dict(event="pick_drop", session="s1", reason="no_tool_call"), dict(event="mcp", session="s1"),
                 dict(event="deliver", session="s2")]
        self.assertEqual(clbench.monot_counts(lines, "s1"), dict(
            gate_injections=2, picks_chosen=1, picks_delivered=1, picks_dropped=dict(no_tool_call=1),
            pick_skips=dict(cap=1), monot_mcp_calls=1))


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


if __name__ == "__main__":
    unittest.main()

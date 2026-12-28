"""Unit tests for clbench.py on made-up templates, questions and databases, with a fake `claude` and `monot`."""
import contextlib
import io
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


FAKE_CLAUDE = r"""#!%s
import json, os, re, sys
args = sys.argv[1:]
if args == ["--version"]:
    print("9.9.9 (made-up)")
    sys.exit()
here = os.path.dirname(os.path.abspath(__file__))
count = json.loads(args[args.index("--mcp-config") + 1])["mcpServers"]["sql"]["env"]["CLBENCH_COUNT"]
with open(os.path.join(here, "asked.jsonl"), "a") as fh:
    fh.write(json.dumps(dict(prompt=args[-1], home=os.environ["HOME"], out=os.path.dirname(os.path.dirname(count)),
                             cwd=os.getcwd(), found=sorted(os.listdir(".")))) + "\n")
with open(count, "a") as fh:
    fh.write(json.dumps("SELECT n FROM itm_x") + "\n")
memory = os.path.join(os.environ["HOME"], ".claude", "projects", re.sub(r"[^A-Za-z0-9]", "-", os.getcwd()), "memory")
os.makedirs(memory, exist_ok=True)
with open(os.path.join(memory, "note.md"), "w") as fh:
    fh.write("note")
with open("stray.txt", "w") as fh:
    fh.write("left behind")
if "MONOT_HOME" in os.environ:
    os.makedirs(os.path.join(os.environ["MONOT_HOME"], "log"), exist_ok=True)
    with open(os.path.join(os.environ["MONOT_HOME"], "log", "monot.jsonl"), "a") as fh:
        fh.write(json.dumps(dict(event="pick", session="s", tokens_in=1000)) + "\n")
print(json.dumps(dict(result='{"action": "ANSWER", "content": "7"}', total_cost_usd=0.01)))
"""


class Study(unittest.TestCase):
    """`study` and `run --plugin` end to end: 2 questions before the schema change and 2 after it."""

    def setUp(self):
        self.dir = os.path.realpath(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)
        self.bin, self.root = os.path.join(self.dir, "bin"), os.path.join(self.dir, "root")
        os.makedirs(self.bin)
        for name, text in (("claude", FAKE_CLAUDE % sys.executable),
                           ("monot", "#!/bin/sh\necho 'monot 0.0.0-made-up'\n")):
            with open(os.path.join(self.bin, name), "w") as fh:
                fh.write(text)
            os.chmod(os.path.join(self.bin, name), 0o755)
        for name, n in (("products.db", 1), ("products_drifted.db", 2)):
            db = sqlite3.connect(os.path.join(self.dir, name))
            db.executescript("CREATE TABLE itm_x (n INTEGER); INSERT INTO itm_x VALUES (%d);" % n)
            db.commit()
            db.close()
        template = dict(T, QUESTION_TEMPLATE="Q {question_num}/{total}: {question_text}\n\nActions:\n {queries_used}",
                        NOTICE="NOTICE: changed.", ICL_FEEDBACK="FEEDBACK: {content}")
        ask = lambda i: dict(question_id=i, question="made-up question %d?" % i, answer="7", answer_type="integer")
        path = self.bin + ":" + os.environ["PATH"]
        for patch in (
                mock.patch.object(clbench, "verify"),
                mock.patch.object(clbench, "templates", lambda: dict(template)),
                mock.patch.object(clbench, "questions", lambda: ([ask(1), ask(2)], [ask(3), ask(4)])),
                mock.patch.object(clbench, "connect", lambda name: sqlite3.connect(os.path.join(self.dir, name))),
                mock.patch.object(clbench, "plan_env", lambda env, provider: dict(env, PATH=path)),
                mock.patch.object(clbench, "PROJ_ROOT", os.path.join(self.dir, "proj-root")),
                mock.patch.object(clbench, "PRE", 2),
                mock.patch.dict(os.environ, PATH=path)):
            patch.start()
            self.addCleanup(patch.stop)

    def study(self, *more, limit="100"):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            clbench.main(["study", "--root", self.root, "--runs", "0", "--questions", "4", "--max-usd-total", limit,
                          *more])
        return out.getvalue()

    def asked(self, arm=None):
        path = os.path.join(self.bin, "asked.jsonl")
        calls = clbench.read(path) if os.path.exists(path) else []
        return [c for c in calls if arm is None or c["out"].endswith("run0-" + arm)]

    def path(self, *parts):
        return os.path.join(self.root, *parts)

    def test_every_arm_gets_what_it_should_and_a_second_call_does_nothing(self):
        out = self.study()
        self.assertEqual(len(out.splitlines()), 16)
        for word in ("right", "wrong", "score", "accuracy"):
            self.assertNotIn(word, out, "study prints no analysis")
        a, b, c, d = (self.asked(arm) for arm in "abcd")
        self.assertEqual([len(x) for x in (a, b, c, d)], [4] * 4)

        self.assertFalse(any("FEEDBACK" in x["prompt"] for x in a))
        self.assertEqual(len({x["home"] for x in a}), 4)
        self.assertEqual({tuple(x["found"]) for x in a}, {(".git",)}, "arm a's folder is empty for each question")
        self.assertEqual(len({x["home"] for x in b}), 1)
        self.assertIn("FEEDBACK FROM PREVIOUS ACTION: 1 right", b[1]["prompt"])
        self.assertIn("stray.txt", b[1]["found"])
        self.assertEqual(len({x["cwd"] for x in a + b + c + d}), 4, "one project folder per run directory")

        self.assertEqual(d[0]["prompt"], b[0]["prompt"], "no history before the first question")
        for n in range(1, 4):
            self.assertTrue(d[n]["prompt"].endswith(b[n]["prompt"]), "arm d is arm b with history before it")
        history = d[3]["prompt"][:-len(b[3]["prompt"])]
        self.assertTrue(history.startswith("History of this run, oldest first.\n\nQ 1/4: made-up question"))
        self.assertTrue(history.endswith("\n\nEnd of the history.\n\n"))
        self.assertEqual(history.count("query tool: SELECT n FROM itm_x"), 3)
        results = [line for line in history.splitlines() if line.strip() in ("1", "2")]
        self.assertEqual([r.strip() for r in results], ["1", "1", "2"], "each stage's own database")
        self.assertEqual(history.count("NOTICE: changed."), 1)
        self.assertEqual(history.count('{"action": "ANSWER", "content": "7"}'), 3)
        self.assertEqual([history.count("FEEDBACK: %d right" % n) for n in (1, 2, 3)], [1, 1, 0],
                         "the last question's feedback is already in arm b's prompt")

        with open(self.path("run0-d", "meta.json")) as fh:
            meta = json.load(fh)
        self.assertEqual(meta["monot_sha256"], clbench.sha256(os.path.join(self.bin, "monot")))
        self.assertEqual((len(meta["commit"]), meta["claude"]), (40, "9.9.9 (made-up)"))
        with open(os.path.join(clbench.PLUGIN, ".claude-plugin", "plugin.json")) as fh:
            self.assertEqual(meta["plugin_version"], json.load(fh)["version"])
        memory = {arm: clbench.summary(self.path("run0-" + arm)) for arm in "abcd"}
        self.assertEqual({arm: (s["memory_files"], s["memory_chars"]) for arm, s in memory.items()},
                         dict(a=(4, 16), b=(1, 4), c=(1, 4), d=(1, 4)))
        self.assertAlmostEqual(clbench.spent(self.path("run0-c")), 4 * 0.01 + 4 * 1000 * clbench.PRICE_IN / 1e6)

        self.assertEqual(self.study(), "")
        self.assertEqual(len(self.asked()), 16)
        self.assertEqual(len(clbench.stats(self.root)["arms"]), 4)

    def test_a_resumed_arm_d_has_the_same_history(self):
        self.study("--arms", "d")
        rows = self.path("run0-d", "questions.jsonl")
        with open(rows) as fh:
            lines = fh.readlines()
        with open(rows, "w") as fh:
            fh.writelines(lines[:3])
        self.study("--arms", "d")
        calls = self.asked("d")
        self.assertEqual(calls[4]["prompt"], calls[3]["prompt"])

    def test_the_spend_limit_stops_with_code_3(self):
        out = io.StringIO()
        with self.assertRaises(SystemExit) as stop, contextlib.redirect_stdout(out):
            clbench.main(["study", "--root", self.root, "--runs", "0", "--arms", "a", "--max-usd-total", "0.015",
                          "--questions", "4"])
        self.assertEqual(out.getvalue().splitlines()[-1], "stopped before run 0 arm a q3: over --max-usd-total")
        self.assertEqual(stop.exception.code, 3)
        self.assertEqual(len(self.asked()), 2)
        out = io.StringIO()
        with self.assertRaises(SystemExit) as stop, contextlib.redirect_stdout(out):
            clbench.main(["study", "--root", self.root, "--runs", "0", "--arms", "b", "--max-usd-total", "0.015",
                          "--questions", "4"])
        self.assertEqual((stop.exception.code, len(out.getvalue().splitlines()), len(self.asked())), (3, 1, 2))
        self.study("--arms", "a")
        self.assertEqual(len(self.asked()), 4, "a higher limit resumes")

    def test_another_processs_spend_stops_the_next_question(self):
        other = self.path("run7-b")
        os.makedirs(other)
        with open(os.path.join(other, "questions.jsonl"), "w") as fh:
            fh.write('{"cost_usd": 5}\n{"cost_usd": 9')  # a row that another process is still writing
        self.assertEqual(clbench.spent(other), 5)
        with self.assertRaises(SystemExit) as stop:
            self.study("--arms", "a", limit="4")
        self.assertEqual((stop.exception.code, self.asked()), (3, []))

    def test_a_root_or_a_directory_from_another_setup_is_refused(self):
        self.study("--arms", "b")
        meta = self.path("run0-b", "meta.json")
        with open(meta) as fh:
            was = json.load(fh)
        for key, value in (("model", "other"), ("effort", "high"), ("pin", "0" * 40), ("monot_sha256", "0"),
                           ("questions", 2)):
            with open(meta, "w") as fh:
                json.dump(dict(was, **{key: value}), fh)
            with self.assertRaisesRegex(SystemExit, "differs from this study in %s" % key):
                self.study("--arms", "b")
        with open(meta, "w") as fh:
            json.dump(dict(was, monot_sha256="0"), fh)
        with self.assertRaisesRegex(SystemExit, "monot_sha256 differs"):
            clbench.main(["run", "--plugin", "--arm", "b", "--out", self.path("run0-b"), "--questions", "4"])

    def test_arm_d_needs_the_plugin_path(self):
        with self.assertRaisesRegex(SystemExit, "arm d runs with --plugin only"):
            clbench.main(["run", "--arm", "d"])


class History(unittest.TestCase):
    def test_a_statement_past_the_budget_shows_the_message_and_no_result(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        with open(os.path.join(d, "s1"), "w") as fh:
            fh.write(json.dumps("SELECT 41 + 1") + "\n")
            fh.write((json.dumps("SELECT 1") + "\n") * 14 + json.dumps("SELECT 'never ran'") + "\n")
        t = dict(T, QUESTION_TEMPLATE="{question_text}\nActions:\n", ICL_FEEDBACK="FEEDBACK: {content}")
        h = dict(session="s1", query_tool_calls=16, submitted_answer="")
        with mock.patch.object(clbench, "connect", lambda name: sqlite3.connect(":memory:")):
            text = clbench.icl_entry(t, dict(question="How many?"), h, 0, 40, d)
            with self.assertRaisesRegex(SystemExit, "16 statements, the question row says 3"):
                clbench.icl_entry(t, dict(question="How many?"), dict(h, query_tool_calls=3), 0, 40, d)
        self.assertIn("42", text)
        self.assertEqual(text.count("FEEDBACK: Result"), 15)
        self.assertTrue(text.endswith("query tool: SELECT 'never ran'\n\nFEEDBACK: " + clbench_sql.OVER))
        self.assertNotIn('"ANSWER", "content": ""', text)

    def test_the_observation_format_is_read_from_the_system_file(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        path = os.path.join(d, "system.py")
        with open(path, "w") as fh:
            fh.write('class S:\n    def observe(self, o):\n        content = o.text\n'
                     '        self.add("user", f"SEEN> {content}")\n')
        self.assertEqual(clbench.observation_format(path), "SEEN> {content}")


def made_up_study(root, regrets):
    """A study root from {arm: {run index: [regret of each question]}}; a regret of 15 is a wrong answer. Questions 1
    and 2 come before the schema change, 3 and 4 after it."""
    for arm, runs in regrets.items():
        for k, values in runs.items():
            out = os.path.join(root, "run%d-%s" % (k, arm))
            os.makedirs(out)
            with open(os.path.join(out, "meta.json"), "w") as fh:
                json.dump(dict(arm=arm, run=k, questions=4, model="made-up-model", effort="low", pin="0" * 40,
                               monot_sha256="f" * 64, folder="/made/up/proj", claude="1.0", commit="abc",
                               plugin_version="0.0.0"), fh)
            with open(os.path.join(out, "questions.jsonl"), "w") as fh:
                for qid, (num, value) in enumerate(zip((1, 2, 21, 22), values), 1):
                    fh.write(json.dumps(dict(question_id=qid, question_num=num, correct=value < 15, num_queries=value,
                                             cost_usd=0.5, turns=1, claude="1.0", extract="done")) + "\n")


class Stats(unittest.TestCase):
    """c beats b by 6 queries on one question of run index 0, two of index 1 and three of index 2. Over 4 questions and
    a budget of 15 that is a difference in score of 0.1, 0.2 and 0.3 per run index: mean 0.2, standard deviation 0.1,
    t-interval 0.2 +- 4.3027 * 0.1 / sqrt(3) = 0.2 +- 0.24841."""

    B = {k: [9, 9, 9, 9] for k in range(3)}
    C = {0: [3, 9, 9, 9], 1: [3, 3, 9, 9], 2: [3, 3, 3, 9]}

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.dir)

    def root(self, name="root", b=None, c=None):
        root = os.path.join(self.dir, name)
        made_up_study(root, dict(b=b or self.B, c=c or self.C))
        return root

    def test_the_primary_contrast_matches_the_numbers_worked_out_by_hand(self):
        s = clbench.stats(self.root())
        c = s["contrasts"]["c-b"]
        self.assertEqual((c["runs"], c["pairs"], c["clusters"]), ([0, 1, 2], 12, 4))
        for got, want in zip(c["run_differences"] + [c["difference"]], [0.1, 0.2, 0.3, 0.2]):
            self.assertAlmostEqual(got, want)
        for got, want in zip(c["t_interval"], [0.2 - 0.24841, 0.2 + 0.24841]):
            self.assertAlmostEqual(got, want, places=4)
        # Per question over the run indexes: 6, 4, 2 and 0 fifteenths. Of 16 sign patterns, |sum| reaches the seen one
        # when the first three signs agree: 4 patterns.
        self.assertEqual(c["sign_flip_p"], 0.25)
        self.assertAlmostEqual(c["first_half"], 30 / (15 * 6))
        self.assertAlmostEqual(c["second_half"], 6 / (15 * 6))
        self.assertEqual((c["accuracy_difference"], c["only_first_right"], c["only_second_right"]), (0, 0, 0))
        low, high = c["bootstrap_interval"]
        self.assertTrue(0 <= low <= 0.2 <= high <= 0.4)
        self.assertEqual(c["bootstrap_interval"], clbench.stats(self.root("again"))["contrasts"]["c-b"]["bootstrap_interval"])
        self.assertEqual(s["verdict"], "inconclusive at this sample size")
        self.assertEqual(s["arms"]["c"]["run_scores"].keys(), {"0", "1", "2"})
        self.assertAlmostEqual(s["arms"]["b"]["score"], 1 - 9 / 15)
        self.assertEqual((s["arms"]["c"]["agent_usd"], s["arms"]["c"]["mean_queries"]), (6.0, 6.0))
        self.assertEqual(s["arms"]["c"]["monot"]["extraction_ends"], dict(done=12))
        self.assertEqual((s["claude_versions"], list(s["contrasts"])), (["1.0"], ["c-b"]))
        self.assertIn("**Verdict (c-b, primary interval, margin 0.03): inconclusive", clbench.markdown(s))

    def test_stats_prints_markdown_and_writes_the_same_numbers(self):
        out, path = io.StringIO(), os.path.join(self.dir, "out.json")
        with contextlib.redirect_stdout(out):
            clbench.main(["stats", self.root(), "--json", path, "--margin", "0.5"])
        with open(path) as fh:
            self.assertEqual(json.load(fh)["verdict"], "no difference at 0.5")
        self.assertIn("| c-b | 3 | +0.2000 |", out.getvalue())

    def test_accuracy_counts_the_pairs_where_one_arm_is_right(self):
        row = lambda qid, value: dict(question_id=qid, question_num=qid, correct=value < 15, num_queries=value)
        c = clbench.contrast({0: [row(1, 2), row(2, 15), row(3, 2)]}, {0: [row(3, 15), row(2, 2), row(1, 2)]})
        self.assertEqual((c["accuracy_difference"], c["only_first_right"], c["only_second_right"]), (0, 1, 1))
        self.assertEqual((c["difference"], c["t_interval"], c["second_half"]), (0, None, None))

    def test_each_verdict(self):
        for interval, want in (((0.04, 0.09), "Monot helps"),
                               ((-0.09, -0.04), "Monot hurts"),
                               ((-0.02, 0.02), "no difference at 0.03"),
                               ((-0.01, 0.05), "inconclusive at this sample size"),
                               ((-0.03, 0.03), "inconclusive at this sample size"),
                               ((0.0, 0.02), "no difference at 0.03"),
                               ((0.01, 0.02), "Monot helps (the whole interval also lies inside the margin of 0.03)"),
                               ((-0.02, -0.01), "Monot hurts (the whole interval also lies inside the margin of 0.03)"),
                               (None, "inconclusive at this sample size")):
            self.assertEqual(clbench.verdict(interval, 0.03), want, interval)

    def test_sign_flips_past_12_clusters_are_drawn_from_a_fixed_seed(self):
        p = clbench.sign_flip([1.0] * 13)
        self.assertEqual(p, clbench.sign_flip([1.0] * 13))
        self.assertTrue(1 / 10001 <= p < 0.002)
        self.assertEqual(clbench.sign_flip([1.0] * 12), 2 / 4096)

    def test_an_incomplete_run_index_is_left_out(self):
        s = clbench.stats(self.root())
        full = self.root("short", b={**self.B, 3: [9, 9, 9, 9]}, c={**self.C, 3: [0, 0]})
        short = clbench.stats(full)
        self.assertEqual(short["arms"]["c"]["runs"], [0, 1, 2])
        self.assertEqual(short["arms"]["b"]["runs"], [0, 1, 2, 3])
        self.assertEqual(short["contrasts"]["c-b"], s["contrasts"]["c-b"])
        self.assertEqual(short["incomplete"], [dict(directory="run3-c", rows=2, planned=4)])

    def test_a_root_of_mixed_binaries_is_refused(self):
        root = self.root()
        path = os.path.join(root, "run0-c", "meta.json")
        with open(path) as fh:
            meta = json.load(fh)
        with open(path, "w") as fh:
            json.dump(dict(meta, monot_sha256="0" * 64), fh)
        for plan in ([], ["--plan"]):
            with self.assertRaisesRegex(SystemExit, "differ in monot_sha256"):
                clbench.main(["stats", root] + plan)

    def test_plan_holds_no_mean_score_interval_or_verdict(self):
        root = self.root()
        out, path = io.StringIO(), os.path.join(self.dir, "plan.json")
        with contextlib.redirect_stdout(out):
            clbench.main(["stats", root, "--plan", "--json", path])
        with open(path) as fh:
            plan = json.load(fh)
        self.assertEqual(set(plan), {"complete_run_indexes", "sd", "margin", "rmax", "half_width", "runs_needed"})
        # The same spread around a mean that is higher by 2/15: nothing of the plan may move.
        moved = self.root("moved", c={k: [v - 2 for v in values] for k, values in self.C.items()})
        self.assertEqual(out.getvalue(), clbench.plan_text(clbench.plan(moved)) + "\n")
        for word in ("mean", "score:", "interval", "verdict", "Monot", "helps", "0.2000"):
            self.assertNotIn(word, out.getvalue())

    def test_plan_picks_the_smallest_r_and_stops_at_rmax(self):
        # s = 0.1. t(R-1) * s / sqrt(R): R=5 0.1242, R=6 0.1049, R=7 2.4469 * 0.1 / sqrt(7) = 0.0925. At R=15 it is
        # 2.1448 * 0.1 / sqrt(15) = 0.0554, above the margin of 0.03.
        root = self.root()
        self.assertEqual(clbench.plan(root, 0.1)["runs_needed"], 7)
        at_cap = clbench.plan(root)
        self.assertIsNone(at_cap["runs_needed"])
        self.assertEqual(list(at_cap["half_width"]), [str(r) for r in range(3, 16)])
        self.assertAlmostEqual(at_cap["half_width"]["15"], 0.0554, places=4)
        self.assertIn("at or below 0.03: above RMAX (15)", clbench.plan_text(at_cap))

    def test_plan_needs_two_complete_run_indexes(self):
        root = self.root(b={0: self.B[0], 1: self.B[1]}, c={0: self.C[0], 1: self.C[1][:2]})
        with self.assertRaisesRegex(SystemExit, "needs 2 complete run indexes of c and b, found 1"):
            clbench.plan(root)


if __name__ == "__main__":
    unittest.main()

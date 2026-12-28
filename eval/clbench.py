#!/usr/bin/env python3
"""CL-Bench's database_exploration task (Continual Learning Bench, https://github.com/pgasawa/continual-learning-bench)
ported to the standard library, to score Monot next to the Baseline.

Every arm answers the same questions in the same order, one fresh `claude -p` session per question:
  a  no memory: a fresh home per question, and no feedback from the question before;
  b  the Baseline: one home for the run, so Claude Code's built-in memory carries from question to question;
  c  the Baseline plus Monot: recall and a pick on every prompt, capture after every turn, extraction after every question;
  d  full history (with --plugin only): arm b, and each prompt holds every earlier question with its SQL, results,
     answer and feedback, as CL-Bench's `icl` system keeps them.
`run --plugin` is the arms as a live session has them: Claude runs the SQL through the `query` tool of
clbench_sql.py, one question is one prompt, and in arm c Claude Code fires Monot's hooks from a copy of plugin/.
Its project folder is under /private/tmp/monot-clbench/, and the account's synced plugins and skills are off.
With `--pick-at-prompt`, a second UserPromptSubmit hook (clbench_pick.py) holds each prompt until its pick is ready.
The answering agent runs through the user's own `claude` login. Data and runs live under ~/.monot/eval/clbench/.
Nothing from the benchmark is committed: the prompts and the questions are read from the pinned clone at run time.

  python3 clbench.py fetch                         clone the pinned commit, download both databases, check every hash
  python3 clbench.py check-port                    free: order, scoring and SQL output against CL-Bench's published run
  python3 clbench.py run --arm c --questions 10    one arm of one run; --max-usd stops it past that spend
  python3 clbench.py report RUN_DIR...             the table per arm
  python3 clbench.py study --root DIR --runs 0-4 --max-usd-total X   every arm and run index; a second call resumes
  python3 clbench.py stats DIR [--plan]            the paired contrasts, or only the sample size of stage 2
The protocol of the study is CLBENCH.md.

CL-Bench's prompt asks the agent to keep memory notes; `run --no-memory-instruction` leaves that request out.
`run --plugin` takes the `monot` on PATH and no memory instruction.
`run --plugin --arm c --pick-at-prompt` gives Claude each pick with its prompt, not after a tool call.
`run --no-picks` turns picks off in arm c; `run --full-system-prompt` keeps the per-machine sections in the system prompt.
"""
import argparse
import ast
import glob
import gzip
import hashlib
import itertools
import json
import os
import random
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import time
import uuid
from collections import Counter
from datetime import datetime, timezone

from harness import BINARY, EVAL, PICK_WAIT, pick_home, plan_env, read, slug

ROOT = os.path.join(EVAL, "clbench")
CLONE, DATA, RUNS = (os.path.join(ROOT, d) for d in ("repo", "data", "runs"))
URL = "https://github.com/pgasawa/continual-learning-bench"
PIN = "5f8c50eb1e84b2eda2ef4faff757dfc812a0ea26"
HF = "https://huggingface.co/datasets/continual-learning-bench/database-exploration/resolve/main/"
TASK = "src/tasks/database_exploration"
QUESTIONS = "data/database_exploration/questions.json"
POST_QUESTIONS = "data/database_exploration/questions_post_drift.json"
PUBLISHED = "final_results/runs/claude-code-sonnet-4.6/tasks/database_exploration.json.gz"
SHA256 = {
    QUESTIONS: "f98e515c14b74f4d30c29401fb79cca9ceeb15fe9ee2432b10265a4a649d1771",
    POST_QUESTIONS: "c05aa6a33def3878e6b655a1cba6454e55e1a9c16ded8c1fe53b7811986a45de",
    "products.db": "edf8ee80ff125de0bfd6c37a1d185efa9e3037ce28eb1bd1d32ae0829bd264a6",
    "products_drifted.db": "a53d523f70604be0e4328f3722417895250ac35e1127cc504b609576aee70fad",
}
SEED, PRE, POST, BUDGET = 42, 20, 20, 15  # variants/schema_drift.json at PIN
ROWS, SQL_SECONDS = 50, 10  # MAX_QUERY_RESULT_ROWS and SQL_QUERY_TIMEOUT_SECONDS in task.py
CALL_SECONDS = 300  # CL-Bench's Claude system gives one claude call 300 s
MAX_TURNS = 40
PLUGIN_CALL_SECONDS = 600  # with --plugin one call holds all of a question's queries
ENTRY_WAIT = 60  # for the queue entry that the detached capture job writes
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PLUGIN = os.path.join(REPO, "plugin")
SQL_SERVER = os.path.join(os.path.dirname(os.path.abspath(__file__)), "clbench_sql.py")
PICK_HOOK = os.path.join(os.path.dirname(os.path.abspath(__file__)), "clbench_pick.py")
ENTRYPOINT = "CLAUDE_CODE_ENTRYPOINT=cli"  # Monot skips sdk-cli, which `claude -p` sets
# With --plugin the project folder is outside the home folder: Claude Code loads `.claude/CLAUDE.md` from every
# ancestor of it. Not /private/tmp/claude-*, which Monot skips.
PROJ_ROOT = "/private/tmp/monot-clbench"
# https://code.claude.com/docs/en/settings-reference#syncclaudeaiplugins
NO_SYNC = json.dumps({"syncClaudeAiPlugins": False, "syncClaudeAiSkills": False})
# Replaces QUESTION_TEMPLATE from "Actions:" to its end, and the JSON schema after it.
TOOL_PROTOCOL = ('Run SQL with the `query` tool (budget: {budget} queries). Then reply with only '
                 '{{"action": "ANSWER", "content": "<answer>"}}\n'
                 'where <answer> is the exact value that answers the question, such as a number or a short name, '
                 'not a description of how to get it.')
MODEL, EFFORT = "claude-sonnet-5-5", "low"
TOOLS = "Read,Write,Edit"  # what built-in memory needs; no Bash, Glob or Grep that could find the database on disk
PRICE_IN, PRICE_OUT = 2.0, 10.0  # $ per million tokens, Sonnet 5.5 list: prices Monot's calls, which log cost 0.0
PROVIDER = 'provider = "claude-code"\n'
EXTRACT_WAIT = 900
SAME_STUDY = ("model", "effort", "pin", "monot_sha256", "questions")  # one value across the runs of a study
CONTRASTS = (("c", "b"), ("d", "b"), ("c", "a"), ("b", "a"), ("d", "c"))  # c minus b is the primary one
MARGIN = 0.03
RMAX = 15  # most run indexes of the two-stage study; lower it before the protocol is pushed, never after
STAT_SEED, RESAMPLES, EXACT_FLIPS = 20261228, 10000, 12
# The 0.975 quantile of Student's t for df 1 to 30. A larger df takes the value of 30: a slightly wider interval.
T975 = (12.7062, 4.3027, 3.1824, 2.7764, 2.5706, 2.4469, 2.3646, 2.3060, 2.2622, 2.2281, 2.2010, 2.1788, 2.1604,
        2.1448, 2.1314, 2.1199, 2.1098, 2.1009, 2.0930, 2.0860, 2.0796, 2.0739, 2.0687, 2.0639, 2.0595, 2.0555,
        2.0518, 2.0484, 2.0452, 2.0423)


def constants(path):
    """The module-level literals of a Python file, read without running it."""
    with open(path) as fh:
        tree = ast.parse(fh.read())
    out = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            try:
                out[node.targets[0].id] = ast.literal_eval(node.value)
            except ValueError:
                pass
    return out


def schema_text(doc, action, content):
    """CL-Bench's schema_to_prompt_instruction for DatabaseAction, with the JSON schema pydantic 2 makes of it."""
    field = lambda title, description: {"description": description, "title": title, "type": "string"}
    schema = {"description": doc, "properties": {"action": field("Action", action), "content": field("Content", content)},
              "required": ["action", "content"], "title": "DatabaseAction", "type": "object"}
    return ("\n\nYou MUST respond with valid JSON matching this schema exactly:\n```json\n%s\n```\n"
            "Respond ONLY with the JSON object, no other text." % json.dumps(schema, indent=2))


def templates(clone=CLONE):
    """The task's prompt text from the clone: prompts.py, the change notice and the action docstring from task.py, and
    the Claude system's memory instruction."""
    t = constants(os.path.join(clone, TASK, "prompts.py"))
    t["MEMORY"] = constants(os.path.join(clone, "src/systems/claude/system.py"))["_DEFAULT_MEMORY_INSTRUCTION"]
    with open(os.path.join(clone, TASK, "task.py")) as fh:
        tree = ast.parse(fh.read())
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == "DatabaseAction":
            doc = ast.get_docstring(node)
        if (isinstance(node, ast.Assign) and isinstance(node.value, ast.Constant) and node.value.value
                and any(isinstance(x, ast.Attribute) and x.attr == "_stage_change_notice" for x in node.targets)):
            t["NOTICE"] = node.value.value
    t["SCHEMA"] = schema_text(doc, t["ACTION_FIELD_DESCRIPTION"], t["CONTENT_FIELD_DESCRIPTION"])
    t["ICL_FEEDBACK"] = observation_format(os.path.join(clone, "src/systems/icl/system.py"))
    return t


def observation_format(path):
    """How CL-Bench's `icl` system writes an observation into its history: the f-string in its observe(), as a format
    string."""
    with open(path) as fh:
        tree = ast.parse(fh.read())
    for f in ast.walk(tree):
        if isinstance(f, ast.FunctionDef) and f.name == "observe":
            for node in ast.walk(f):
                if isinstance(node, ast.JoinedStr):
                    return "".join(v.value if isinstance(v, ast.Constant) else "{%s}" % v.value.id for v in node.values)
    sys.exit("%s: no f-string in observe()" % path)


def order(pre, post, run, seed=SEED, pre_n=PRE, post_n=POST):
    """_build_schema_drift_question_sequence: each stage shuffled on its own for run index `run`, the boundary kept."""
    a, b = list(pre[:pre_n]), list(post[:post_n])
    off = run * 100003
    random.Random(seed + 410917 + off).shuffle(a)
    random.Random(seed + 910357 + off).shuffle(b)
    return a + b


def evaluate(submitted, q):
    """_evaluate_answer: the first number for integer and float answers (1% or the tolerance), else text, any case."""
    if not submitted or not submitted.strip():
        return False
    s, expected = submitted.strip(), str(q["answer"]).strip()
    kind = q.get("answer_type", "text")
    try:
        if kind == "integer":
            nums = re.findall(r"-?\d+", s)
            return bool(nums) and int(nums[0]) == int(expected)
        if kind == "float":
            nums = re.findall(r"-?\d+\.?\d*", s)
            return bool(nums) and abs(float(nums[0]) - float(expected)) <= max(q.get("tolerance", 0),
                                                                                abs(float(expected)) * 0.01)
    except (ValueError, IndexError):
        return False
    return s.lower() == expected.lower()


def metrics(history, budget=BUDGET):
    """evaluate() of task.py over the question rows: a right answer's regret is its queries, a wrong one's the budget."""
    n = len(history)
    regret = [float(h["num_queries"]) if h["correct"] else float(budget) for h in history]
    mid = n // 2
    first, second = (history[:mid], history[mid:]) if mid else (history, history)
    avg = lambda rows, f: sum(f(h) for h in rows) / len(rows) if rows else 0.0
    return dict(questions=n, correct=sum(h["correct"] for h in history), accuracy=avg(history, lambda h: h["correct"]),
                avg_queries=avg(history, lambda h: h["num_queries"]), cumulative_regret=sum(regret),
                score=1 - sum(regret) / (n * budget) if n else 0.0,
                first_half_avg_queries=avg(first, lambda h: h["num_queries"]),
                second_half_avg_queries=avg(second, lambda h: h["num_queries"]),
                first_half_accuracy=avg(first, lambda h: h["correct"]),
                second_half_accuracy=avg(second, lambda h: h["correct"]),
                rewards=[round(1 - r / budget, 4) for r in regret])


def gain(history, stateless, budget=BUDGET):
    """CL-Bench's gain: the mean reward of a run minus the mean reward of the stateless arm, over the questions both
    answered."""
    reward = lambda h: 1 - (h["num_queries"] if h["correct"] else budget) / budget
    a = {h["question_id"]: reward(h) for h in stateless}
    shared = [h for h in history if h["question_id"] in a]
    return sum(reward(h) - a[h["question_id"]] for h in shared) / len(shared) if shared else None


def table(columns, rows):
    """_format_results: one padded line per row, newlines and tabs inside a value turned to spaces, NULL for None."""
    if not rows:
        return "(no results)"
    if not columns:
        return "\n".join(str(r) for r in rows)
    clean = lambda v: "NULL" if v is None else str(v).replace("\r\n", " ").replace("\n", " ").replace("\r", " ").replace("\t", " ")
    cells = [[clean(v) for v in row] for row in rows]
    widths = [len(c) for c in columns]
    for row in cells:
        for i, v in enumerate(row):
            widths[i] = max(widths[i], len(v))
    lines = [" | ".join(c.ljust(w) for c, w in zip(columns, widths)), "-+-".join("-" * w for w in widths)]
    return "\n".join(lines + [" | ".join(v.ljust(w) for v, w in zip(row, widths)) for row in cells])


def calls_in(count):
    """The query calls one session made: the lines of its count file."""
    try:
        with open(count) as fh:
            return sum(1 for _ in fh)
    except FileNotFoundError:
        return 0


def run_sql(conn, sql):
    """_execute_sql: .tables, .schema, PRAGMA and read-only statements, 50 rows at most, 10 s at most."""
    sql = sql.strip().rstrip(";").strip()
    deadline = time.monotonic() + SQL_SECONDS
    conn.set_progress_handler(lambda: 1 if time.monotonic() > deadline else 0, 1000)
    error = lambda e: ("ERROR: query exceeded %ds timeout" % SQL_SECONDS if "interrupted" in str(e).lower()
                       else "ERROR: %s" % e)
    try:
        if sql.lower() == ".tables":
            rows = conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name").fetchall()
            return "\n".join(r[0] for r in rows)
        if sql.lower().startswith(".schema"):
            parts = sql.split(maxsplit=1)
            rows = (conn.execute("SELECT sql FROM sqlite_master WHERE name = ?", (parts[1].strip(),)) if len(parts) > 1
                    else conn.execute("SELECT sql FROM sqlite_master WHERE type='table'")).fetchall()
            return "\n\n".join(r[0] for r in rows if r[0])
        if sql.upper().startswith("PRAGMA"):
            try:
                cursor = conn.execute(sql)
                rows = cursor.fetchall()
                return table([d[0] for d in cursor.description], rows) if cursor.description else "(no results)"
            except Exception as e:
                return error(e)
        first = sql.split()[0].upper() if sql.split() else ""
        if first not in ("SELECT", "WITH", "EXPLAIN", "PRAGMA"):
            return "ERROR: Only SELECT / WITH / EXPLAIN / PRAGMA statements are allowed. Got: %s" % first
        try:
            cursor = conn.execute(sql)
            rows = cursor.fetchmany(ROWS + 1)
            text = table([d[0] for d in cursor.description] if cursor.description else [], rows[:ROWS])
            return text + ("\n... (showing first %d rows)" % ROWS if len(rows) > ROWS else "")
        except Exception as e:
            return error(e)
    finally:
        conn.set_progress_handler(None, 0)


def candidates(text):
    """_json_candidates: the whole reply, each fenced block, and each JSON value that starts inside it, oldest first."""
    text = text.strip()
    if not text:
        return []
    out = [text]
    for part in text.split("```")[1::2] if "```" in text else []:
        part = part.strip()
        part = part[4:].strip() if part.startswith("json") else part
        if part.startswith(("{", "[")):
            out.append(part)
    decoder = json.JSONDecoder()
    for i, c in enumerate(text):
        if c in "{[":
            try:
                out.append(text[i:i + decoder.raw_decode(text[i:])[1]])
            except ValueError:
                pass
    return list(dict.fromkeys(out))


def action_in(value):
    """The first object with string `action` and `content`, at the top or nested, as validate_with_coercion finds it."""
    if isinstance(value, dict):
        if isinstance(value.get("action"), str) and isinstance(value.get("content"), str):
            return value["action"], value["content"]
        value = list(value.values())
    if isinstance(value, list):
        for v in value:
            found = action_in(v)
            if found:
                return found
    return None


def parse_action(text):
    """(action, content) from the newest JSON candidate that holds one, or None."""
    for c in reversed(candidates(text or "")):
        try:
            found = action_in(json.loads(c))
        except ValueError:
            continue
        if found:
            return found
    return None


def prompt(t, question, num, total, used, feedback, memory_dir, notice=None):
    """The text one turn sends: _build_question_query inside the Claude system's _build_prompt."""
    text = t["QUESTION_TEMPLATE"].format(question_num=num, total=total, question_text=question, budget=BUDGET,
                                         queries_used=used)
    if notice:
        text = "%s\n\n%s" % (notice, text)
    parts = ["FEEDBACK FROM PREVIOUS ACTION: %s\n" % feedback] if feedback else []
    memory = ["\n\n" + t["MEMORY"].format(memory_dir=memory_dir)] if "MEMORY" in t else []
    return "\n".join(parts + [text, t["SCHEMA"]] + memory)


def feedback_of(t, h, num, q):
    """The feedback the next question's first prompt carries for a finished question."""
    args = dict(question_num=num, answer=h["submitted_answer"], ground_truth=q["answer"], num_queries=h["num_queries"],
                ground_truth_sql=q.get("sql", "N/A").strip())
    key = ("FEEDBACK_TIMEOUT" if h["timed_out"] else "FEEDBACK_BUDGET_EXCEEDED" if h["budget_exceeded"]
           else "FEEDBACK_CORRECT" if h["correct"] else "FEEDBACK_INCORRECT")
    return t[key].format(**args)


def icl_entry(t, q, h, i, total, counts):
    """Arm d: one finished question as CL-Bench's `icl` history holds it, ported to the tool protocol: its prompt, each
    SQL statement with its result, and the answer. The count file has the statements; each result comes from running
    them again on the database of the question's stage. A statement past the budget ran nothing."""
    from clbench_sql import OVER  # that module imports this one
    note = lambda text: t["ICL_FEEDBACK"].format(content=text)
    statements = whole_lines(os.path.join(counts, h["session"]))
    if len(statements) != h["query_tool_calls"]:
        sys.exit("%s holds %d statements, the question row says %d" % (os.path.join(counts, h["session"]),
                                                                       len(statements), h["query_tool_calls"]))
    parts = [tool_prompt(t, q["question"], i + 1, total, None, t["NOTICE"] if i == PRE else None)]
    conn = connect("products.db" if i < PRE else "products_drifted.db")
    for used, sql in enumerate(statements, 1):
        parts.append("query tool: %s" % sql)
        parts.append(note(OVER if used > BUDGET else t["QUERY_RESULT_TEMPLATE"].format(
            queries_used=used, budget=BUDGET, remaining=BUDGET - used,
            result_text=run_sql(conn, sql) if isinstance(sql, str) else "ERROR: sql must be a string")))
    conn.close()
    if h["submitted_answer"]:
        parts.append(json.dumps(dict(action="ANSWER", content=h["submitted_answer"])))
    return "\n\n".join(parts)


def icl_history(t, past):
    """The one text block arm d puts before the prompt of arm b, from (entry, feedback) of every finished question,
    oldest first. The feedback of the last one is not here: arm b's prompt already begins with it."""
    if not past:
        return ""
    parts = [entry + ("" if i == len(past) - 1 else "\n\n" + t["ICL_FEEDBACK"].format(content=feedback))
             for i, (entry, feedback) in enumerate(past)]
    return "History of this run, oldest first.\n\n%s\n\nEnd of the history.\n\n" % "\n\n".join(parts)


def monot_cost(lines, sessions=None):
    """List-price dollars of Monot's own calls (picks and extraction) from its log lines."""
    usd = 0.0
    for e in lines:
        if e.get("event") in ("pick", "extract", "dedupe") and (sessions is None or e.get("session") in sessions):
            usd += (e.get("tokens_in", 0) or 0) * PRICE_IN / 1e6 + (e.get("tokens_out", 0) or 0) * PRICE_OUT / 1e6
    return usd


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for block in iter(lambda: fh.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def data_path(name):
    return os.path.join(DATA if name.endswith(".db") else CLONE, name)


def verify():
    """Refuses to go on when a file is missing or differs from the pinned hash."""
    bad = [n for n, h in SHA256.items() if not os.path.exists(data_path(n)) or sha256(data_path(n)) != h]
    if bad:
        sys.exit("missing or changed (run fetch): %s" % ", ".join(bad))


def fetch():
    if not os.path.isdir(os.path.join(CLONE, ".git")):
        subprocess.run(["git", "clone", "-q", URL, CLONE], check=True)
    subprocess.run(["git", "-C", CLONE, "checkout", "-q", PIN], check=True)
    os.makedirs(DATA, exist_ok=True)
    for name in ("products.db", "products_drifted.db"):
        if not os.path.exists(data_path(name)):
            subprocess.run(["curl", "-fsSL", "-o", data_path(name) + ".part", HF + name], check=True)
            os.rename(data_path(name) + ".part", data_path(name))
    verify()
    print("ok: %s at %s, both databases" % (URL, PIN[:7]))


def questions():
    with open(data_path(QUESTIONS)) as a, open(data_path(POST_QUESTIONS)) as b:
        return json.load(a), json.load(b)


def connect(name):
    return sqlite3.connect("file:%s?immutable=1" % data_path(name), uri=True)  # WAL files: mode=ro cannot open them


def check_port():
    """Free checks against CL-Bench's own Claude Code run at PIN: the question order of every run index, the verdict and
    the score of every answer, and the text of every query result."""
    verify()
    pre, post = questions()
    by_id = {q["question_id"]: q for q in pre + post}
    with gzip.open(os.path.join(CLONE, PUBLISHED)) as fh:
        published = json.load(fh)
    dbs = [connect("products.db"), connect("products_drifted.db")]
    out = dict(order=[0, 0], verdict=[0, 0], score=[0, 0], sql=[0, 0], sql_differs=[])
    for run in published["run_traces"]:
        trace = run["trace"]
        history = trace["result"]["metrics"]["question_history"]
        ours = [q["question_id"] for q in order(pre, post, run["run_index"])]
        out["order"][ours == [h["question_id"] for h in history]] += 1
        for h in history:
            out["verdict"][evaluate(h["submitted_answer"], by_id[h["question_id"]]) == h["correct"]] += 1
        out["score"][abs(metrics(history)["score"] - trace["result"]["metrics"]["score"]) < 1e-9] += 1
        for step in trace["interactions"]:
            action = (step.get("response") or {}).get("action") or {}
            seen = ((step.get("observation") or {}).get("content") or "")
            if str(action.get("action", "")).strip().upper() != "QUERY" or not seen.startswith("Query result"):
                continue
            text = run_sql(dbs[step["query"]["instance_index"] >= PRE], action["content"])
            same = seen.split("\n\n", 1)[1] == text
            out["sql"][same] += 1
            if not same and len(out["sql_differs"]) < 5:
                out["sql_differs"].append(action["content"][:120])
    baseline = [o["reward"] for o in published["summary"]["baseline"]["instance_outcomes"]]
    out["published_stateless_mean_reward"] = round(sum(baseline) / len(baseline), 4)
    for k in ("order", "verdict", "score", "sql"):
        out[k] = "%d of %d match" % (out[k][1], sum(out[k]))
    print(json.dumps(out, indent=2))


def now():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H%M%SZ")


class Arm:
    """One arm's world: its home, its folder with a made-up origin on main, and for arm c a Monot home."""

    def __init__(self, arm, out, binary, picks=True, full_system_prompt=False, folder=None):
        self.arm, self.out, self.binary = arm, out, binary
        self.picks, self.full_system_prompt = picks, full_system_prompt
        self.folder = folder or os.path.join(out, "proj")
        os.makedirs(os.path.join(self.folder, ".git", "refs", "heads"), exist_ok=True)
        with open(os.path.join(self.folder, ".git", "config"), "w") as fh:
            fh.write('[remote "origin"]\n\turl = https://github.com/made-up/clbench-db\n')
        with open(os.path.join(self.folder, ".git", "HEAD"), "w") as fh:
            fh.write("ref: refs/heads/main\n")
        self.home = None
        self.mhome = os.path.join(out, "monot") if arm == "c" else None
        self.log = os.path.join(self.mhome, "log", "monot.jsonl") if self.mhome else None
        if self.mhome:
            pick_home(self.mhome, PROVIDER)
            if not picks:
                with open(os.path.join(self.mhome, "extract.toml"), "w") as fh:
                    fh.write(PROVIDER + "pick = false\n")
        self.ctx = os.path.join(out, "context.json")
        self.settings = json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": [
            {"type": "command", "command": "cat '%s' 2>/dev/null; true" % self.ctx}]}]}})
        self.mcp = json.dumps({"mcpServers": {"plugin_monot_monot": {
            "command": binary, "args": ["mcp"], "env": {"MONOT_HOME": self.mhome or ""}}}})

    def new_home(self, name):
        self.home = os.path.join(self.out, name)
        self.env = plan_env(dict(HOME=self.home, PATH="/usr/bin:/bin"), PROVIDER)
        self.projects = os.path.join(self.home, ".claude", "projects", slug(os.path.realpath(self.folder)))
        if self.mhome:
            self.menv = dict(self.env, MONOT_HOME=self.mhome, MONOT_POLL="0", CLAUDE_CODE_ENTRYPOINT="cli",
                             CLAUDE_PROJECT_DIR=self.folder)

    def transcript(self, sid):
        return os.path.join(self.projects, sid + ".jsonl")

    def hook(self, args, payload, sid):
        payload = dict(payload, session_id=sid, cwd=self.folder, transcript_path=self.transcript(sid))
        r = subprocess.run([self.binary] + args, input=json.dumps(payload).encode(), env=self.menv,
                           capture_output=True, timeout=600)
        return r.stdout.decode("utf-8", "replace")

    def context(self, out):
        try:
            return json.loads(out)["hookSpecificOutput"]["additionalContext"] if out.strip() else ""
        except (ValueError, KeyError):
            return ""

    def before(self, sid, text, pid):
        """Arm c, before a turn: recall, then with picks on the pick once its job logs, delivered through `monot
        deliver`; both texts go to Claude through the stub UserPromptSubmit hook."""
        parts = []
        if self.mhome:
            parts.append(self.context(self.hook(["recall"], dict(hook_event_name="UserPromptSubmit", prompt=text,
                                                                 prompt_id=pid), sid)))
            if self.picks and wait_pick(self.log, sid, pid).get("memory"):
                parts.append(self.context(self.hook(["deliver"], dict(hook_event_name="PostToolUse", prompt_id=pid,
                                                                      tool_name="Read"), sid)))
        parts = [p for p in parts if p]
        with open(self.ctx, "w") as fh:
            if parts:
                json.dump({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
                                                  "additionalContext": "\n\n".join(parts)}}, fh)
        return len(parts)

    def after(self, sid, reply):
        if self.mhome and os.path.exists(self.transcript(sid)):
            self.hook(["capture", "--job"], dict(hook_event_name="Stop", stop_hook_active=False,
                                                 transcript_len=os.path.getsize(self.transcript(sid)),
                                                 last_assistant_message=reply), sid)

    def start(self, sid):
        if self.mhome:
            self.hook(["handoff"], dict(hook_event_name="SessionStart", source="startup"), sid)

    def end(self, sid):
        """Arm c: SessionEnd, then extraction until the session's cursor reaches the transcript's end, as xr_session."""
        if not self.mhome:
            return {}
        if not os.path.exists(self.transcript(sid)):
            return dict(extract="no transcript")
        self.hook(["extract"], dict(hook_event_name="SessionEnd", reason="other"), sid)
        return self.drain(sid)

    def drain(self, sid):
        path, size = os.path.join(self.mhome, "extract", sid + ".json"), os.path.getsize(self.transcript(sid))
        end, stops = time.monotonic() + EXTRACT_WAIT, 0
        while time.monotonic() < end:
            subprocess.run([self.binary, "extract", "--job"], env=self.menv, capture_output=True, timeout=EXTRACT_WAIT)
            try:
                with open(path) as fh:
                    entry = json.load(fh)
            except (OSError, ValueError):
                return dict(extract="no queue entry")
            if entry["cursor"] >= size or entry["failed"]:
                return dict(extract="failed" if entry["failed"] else "done", strikes=entry["strikes"])
            last = read(self.log)[-1:]
            if last and "stop" in last[0]:
                stops += 1
                if stops >= 6:
                    sys.exit("extraction stopped: %s" % last[0]["stop"])
                time.sleep(30)
            time.sleep(2)
        return dict(extract="not done in %d s" % EXTRACT_WAIT)

    timeout = CALL_SECONDS

    def argv(self, sid):
        args = ["claude", "-p", "--output-format", "json", "--model", MODEL, "--effort", EFFORT,
                "--permission-mode", "bypassPermissions", "--tools", TOOLS, "--strict-mcp-config"]
        if not self.full_system_prompt:
            args.append("--exclude-dynamic-system-prompt-sections")
        if self.mhome:
            args += ["--settings", self.settings, "--mcp-config", self.mcp]
        return args

    def claude(self, text, sid, first):
        args = self.argv(sid)
        r = None
        for attempt in (0, 1):
            resume = not first or (attempt and os.path.exists(self.transcript(sid)))
            try:
                p = subprocess.run(args + (["--resume", sid] if resume else ["--session-id", sid]) + ["--", text],
                                   cwd=self.folder, env=self.env, capture_output=True, text=True, timeout=self.timeout)
            except subprocess.TimeoutExpired:
                return dict(timed_out=True, result="", total_cost_usd=0.0)
            try:
                r = json.loads(p.stdout)
            except ValueError:
                r = dict(is_error=True, result="", total_cost_usd=0.0, error=(p.stdout + p.stderr)[-400:])
            if not r.get("is_error") and p.returncode == 0 and r.get("result"):
                return r
        if r.get("is_error") or p.returncode != 0:
            # A usage limit or an outage is not a wrong answer: stop before the question's row is written, so the run
            # resumes at this question.
            sys.exit("claude failed twice, run stopped: %s" % (r.get("result") or r.get("error") or "exit %d" % p.returncode)[:300])
        return r


def plugin_copy(src, dst, waits=None, habits=True):
    """A copy of the plugin whose hooks differ in one thing: each `monot` runs with CLAUDE_CODE_ENTRYPOINT=cli.
    With `waits`, UserPromptSubmit also gets clbench_pick.py, which writes its wait per prompt to that file.
    With habits=False, the copy leaves out the `monot habits` SessionStart hook."""
    shutil.copytree(src, dst, dirs_exist_ok=True)
    path = os.path.join(dst, "hooks", "hooks.json")
    with open(os.path.join(src, "hooks", "hooks.json")) as fh:
        config = json.load(fh)
    if not habits:
        config["hooks"]["SessionStart"] = [g for g in config["hooks"]["SessionStart"]
                                           if not any(h["command"].endswith("exec monot habits") for h in g["hooks"])]
    for hook in (h for groups in config["hooks"].values() for g in groups for h in g["hooks"]):
        # Each hook is a shell line; a prefix on the whole line would reach only its first command.
        if hook["command"].count("exec monot ") != 1:
            sys.exit("hooks.json: no single `exec monot` in a hook")
        hook["command"] = hook["command"].replace("exec monot ", "exec env %s monot " % ENTRYPOINT)
    if waits:
        # sys.executable: the hooks' PATH need not hold the harness's python3.
        config["hooks"]["UserPromptSubmit"][0]["hooks"].append(dict(
            type="command", command="env", args=[ENTRYPOINT, sys.executable, PICK_HOOK, os.path.abspath(waits)],
            timeout=PICK_WAIT + 20))
    with open(path, "w") as fh:
        json.dump(config, fh, indent=2)
    return dst


def project_folder(out):
    """One project folder per run directory: two roots can hold a run directory of the same name."""
    out = os.path.realpath(out)
    return os.path.join(PROJ_ROOT, "%s-%s" % (os.path.basename(out), hashlib.sha256(out.encode()).hexdigest()[:12]),
                        "proj")


def empty_folder(folder):
    """Arm a: whatever the question before wrote into the project folder goes, all but the made-up .git."""
    for name in os.listdir(folder):
        path = os.path.join(folder, name)
        if name != ".git":
            shutil.rmtree(path) if os.path.isdir(path) and not os.path.islink(path) else os.remove(path)


class PluginArm(Arm):
    """Arms b and c as live sessions: SQL through a tool, and in arm c Claude Code runs Monot as a plugin."""

    timeout = PLUGIN_CALL_SECONDS

    def __init__(self, arm, out, binary, result_template, picks=True, pick_at_prompt=False):
        super().__init__(arm, out, binary, picks=picks, full_system_prompt=True,
                         folder=project_folder(out))
        self.result_template, self.db_path = result_template, None
        waits = os.path.join(out, "waits.jsonl") if pick_at_prompt else None
        self.plugin = plugin_copy(PLUGIN, os.path.join(out, "plugin"), waits) if self.mhome else None
        os.makedirs(os.path.join(out, "queries"), exist_ok=True)

    def new_home(self, name):
        super().new_home(name)
        # MONOT_UPDATE=0: a release binary would otherwise replace itself on PATH from a scratch home.
        self.env.update(PATH=os.path.dirname(self.binary) + ":" + self.env["PATH"], MONOT_UPDATE="0")
        if self.mhome:
            self.env.update(MONOT_HOME=self.mhome, MONOT_POLL="0")
            self.menv.update(PATH=self.env["PATH"], MONOT_UPDATE="0")

    def count(self, sid):
        return os.path.join(self.out, "queries", sid)

    def argv(self, sid):
        servers = {"sql": {"command": sys.executable, "args": [SQL_SERVER], "env": {
            "CLBENCH_DB": self.db_path, "CLBENCH_COUNT": self.count(sid), "CLBENCH_RESULT": self.result_template}}}
        args = ["claude", "-p", "--output-format", "json", "--model", MODEL, "--effort", EFFORT,
                "--permission-mode", "bypassPermissions", "--tools", TOOLS, "--strict-mcp-config", "--settings", NO_SYNC]
        if self.mhome:
            # --strict-mcp-config drops a plugin's own MCP server, so it is named here.
            servers["plugin_monot_monot"] = {"command": self.binary, "args": ["mcp"],
                                             "env": {"MONOT_HOME": self.mhome}}
            args += ["--plugin-dir", self.plugin]
        return args + ["--mcp-config", json.dumps({"mcpServers": servers})]

    def end(self, sid):
        """Claude Code has fired Stop and SessionEnd by now; only the extraction is left to the harness."""
        if not self.mhome:
            return {}
        if not os.path.exists(self.transcript(sid)):
            return dict(extract="no transcript")
        path = os.path.join(self.mhome, "extract", sid + ".json")
        end = time.monotonic() + ENTRY_WAIT
        while not os.path.exists(path):
            if time.monotonic() > end:
                return dict(extract="no queue entry")
            time.sleep(0.2)
        with open(path) as fh:
            ended = json.load(fh)["ended"]
        if not ended:
            # SessionEnd ran before the capture job queued the session, so it marked nothing.
            self.hook(["extract"], dict(hook_event_name="SessionEnd", reason="other"), sid)
        return dict(self.drain(sid), end_by_harness=not ended)


def tool_prompt(t, question, num, total, feedback, notice=None):
    head, mark, _ = t["QUESTION_TEMPLATE"].partition("Actions:\n")
    if not mark:
        sys.exit("the question template has no `Actions:` line")
    t = dict(t, QUESTION_TEMPLATE=head + TOOL_PROTOCOL, SCHEMA="")
    t.pop("MEMORY", None)
    return prompt(t, question, num, total, 0, feedback, None, notice).rstrip("\n")


def repair(reply, text):
    return "\n".join(["Your previous response did not match the required benchmark schema.",
                      "Validation error: no JSON object with string action and content",
                      "Previous response:", reply,
                      "Return ONLY a corrected JSON object for the same task.", "Original prompt:", text])


def monot_counts(lines, sid):
    """What Monot's log says about one session."""
    mine = [e for e in lines if e.get("session") == sid]
    of = lambda event: [e for e in mine if e.get("event") == event]
    return dict(gate_injections=sum(len(e.get("injected") or []) for e in of("recall")),
                picks_chosen=sum(1 for e in of("pick") if e.get("memory")),
                picks_delivered=len(of("deliver")),
                picks_dropped=dict(Counter(e["reason"] for e in of("pick_drop"))),
                pick_skips=dict(Counter(e["skip"] for e in of("pick") if e.get("skip"))),
                monot_mcp_calls=len(of("mcp")))


def ask_tool(arm, t, q, num, total, feedback, notice, calls, history=""):
    """One question as one session and one prompt, with one repair prompt on `--resume`. Returns the question row."""
    sid, started, cost, turns, longest = str(uuid.uuid4()), time.monotonic(), 0.0, 0, 0.0
    sent, found, r = [history + tool_prompt(t, q["question"], num, total, feedback, notice)], None, None
    for k, text in enumerate(sent):
        at = time.monotonic()
        r = arm.claude(text, sid, k == 0)
        seconds = round(time.monotonic() - at, 1)
        turns, longest = turns + 1, max(longest, seconds)
        cost += r.get("total_cost_usd") or 0.0
        calls.write(json.dumps(dict(session=sid, question_id=q["question_id"], turn=turns, prompt_chars=len(text),
                                    reply=(r.get("result") or "")[:2000], cost=r.get("total_cost_usd"),
                                    seconds=seconds, usage=r.get("usage"), error=r.get("error"),
                                    timed_out=r.get("timed_out"))) + "\n")
        calls.flush()
        if r.get("timed_out"):
            break
        found = parse_action(r.get("result"))
        found = found if found and found[0].strip().upper() == "ANSWER" else None
        if found:
            break
        if k == 0:
            sent.append(repair(r.get("result") or "", text))
    used = calls_in(arm.count(sid))
    h = dict(question_id=q["question_id"], question_num=num, session=sid,
             submitted_answer=found[1] if found else "", timed_out=not found,
             unparsed=not found and not r.get("timed_out"), budget_exceeded=used > BUDGET)
    h.update(correct=bool(found) and used <= BUDGET and evaluate(found[1], q), num_queries=min(used, BUDGET + 1),
             query_tool_calls=used, turns=turns, cost_usd=round(cost, 6), call_s=longest)
    h.update(arm.end(sid))
    h["wall_s"] = round(time.monotonic() - started, 1)
    if arm.mhome:
        h.update(monot_counts(read(arm.log), sid))
    return h


def wait_pick(log, sid, pid):
    """The pick line of prompt `pid`, or an error line after PICK_WAIT seconds."""
    end = time.monotonic() + PICK_WAIT
    while time.monotonic() < end:
        try:
            line = next((e for e in read(log) if e.get("event") == "pick" and e.get("session") == sid
                         and e.get("prompt_id") == pid), None)
        except (OSError, ValueError):
            line = None
        if line:
            return line
        time.sleep(0.2)
    return dict(event="pick", session=sid, prompt_id=pid, memory=None, skip="error")


def ask(arm, t, q, num, total, feedback, notice, calls):
    """One question as CL-Bench's per-question Claude conversation: QUERY turns until ANSWER, the budget, a timeout or
    a reply that the repair prompt cannot fix. Returns the question row."""
    sid, used, turns, cost, picks = str(uuid.uuid4()), 0, 0, 0.0, 0
    arm.start(sid)
    seen = feedback
    h = dict(question_id=q["question_id"], question_num=num, session=sid, submitted_answer="", timed_out=False,
             budget_exceeded=False, unparsed=False)
    while True:
        text = prompt(t, q["question"], num, total, used, seen, os.path.join(arm.projects, "memory"),
                      notice if turns == 0 else None)
        sent = [text]
        r, found = None, None
        for k, text in enumerate(sent):
            picks += arm.before(sid, text, "p%d" % (turns + 1))
            r = arm.claude(text, sid, turns == 0)
            turns += 1
            cost += r.get("total_cost_usd") or 0.0
            calls.write(json.dumps(dict(session=sid, question_id=q["question_id"], turn=turns, prompt_chars=len(text),
                                        reply=(r.get("result") or "")[:2000], cost=r.get("total_cost_usd"),
                                        usage=r.get("usage"), error=r.get("error"), timed_out=r.get("timed_out"))) + "\n")
            calls.flush()
            arm.after(sid, r.get("result") or "")
            if r.get("timed_out"):
                break
            found = parse_action(r.get("result"))
            if not found and k == 0:
                sent.append(repair(r.get("result") or "", text))
        if r.get("timed_out") or not found or turns >= MAX_TURNS:
            h.update(timed_out=True, unparsed=not r.get("timed_out"))
            break
        action, content = found
        action = action.strip().upper()
        if action == "QUERY":
            used += 1
            if used > BUDGET:
                h["budget_exceeded"] = True
                break
            seen = t["QUERY_RESULT_TEMPLATE"].format(queries_used=used, budget=BUDGET, remaining=BUDGET - used,
                                                     result_text=run_sql(arm.db, content))
        elif action == "ANSWER":
            h["submitted_answer"] = content
            break
        else:
            seen = "Unknown action '%s'. Use QUERY to run SQL or ANSWER to submit your answer." % found[0]
    h.update(correct=not (h["timed_out"] or h["budget_exceeded"]) and evaluate(h["submitted_answer"], q),
             num_queries=used, turns=turns, cost_usd=round(cost, 6),
             picks_delivered=picks)
    h.update(arm.end(sid))
    return h


def whole_lines(path):
    """The JSON lines of a file that another process may be appending to, without a half-written last line."""
    try:
        with open(path) as fh:
            data = fh.read()
    except FileNotFoundError:
        return []
    return [json.loads(line) for line in data.split("\n")[:-1] if line.strip()]


def spent(out):
    """The list spend of one run directory: its question rows and Monot's own calls."""
    return (sum(h["cost_usd"] for h in whole_lines(os.path.join(out, "questions.jsonl")))
            + monot_cost(whole_lines(os.path.join(out, "monot", "log", "monot.jsonl"))))


def differing(metas, keys):
    return [k for k in keys if len({json.dumps(m.get(k)) for m in metas}) > 1]


def read_meta(out):
    with open(os.path.join(out, "meta.json")) as fh:
        return json.load(fh)


def provenance(binary):
    """What pins a run to its code: the binary's hash, the checkout's commit and the plugin version."""
    with open(os.path.join(PLUGIN, ".claude-plugin", "plugin.json")) as fh:
        version = json.load(fh)["version"]
    return dict(monot_sha256=sha256(binary) if os.path.exists(binary) else "", plugin_version=version,
                commit=subprocess.run(["git", "-C", REPO, "rev-parse", "HEAD"], capture_output=True,
                                      text=True).stdout.strip())


def run(args, quiet=False, over=None):
    """One arm of one run. `study` passes `quiet`, which prints no verdict and no summary, and `over`, which says
    whether the study's whole spend is past its limit. Returns False when a spend limit stopped it."""
    global MODEL
    MODEL = args.model
    verify()
    t = templates()
    if args.arm == "d" and not args.plugin:
        sys.exit("arm d runs with --plugin only")
    if args.pick_at_prompt and (not args.plugin or args.arm != "c" or args.no_picks):
        sys.exit("--pick-at-prompt needs --plugin, --arm c and picks on")
    if args.no_memory_instruction or args.plugin:
        del t["MEMORY"]
    pre, post = questions()
    sequence = order(pre, post, args.run)[:args.questions]
    out = args.out or os.path.join(RUNS, "%s-run%d-%s" % (now(), args.run, args.arm))
    os.makedirs(out, exist_ok=True)
    binary = os.path.abspath(args.binary)
    if args.plugin:
        # The hooks run `monot` by name, so the harness takes the same one.
        binary = shutil.which("monot") or sys.exit("--plugin needs monot on PATH")
        arm = PluginArm(args.arm, out, binary, t["QUERY_RESULT_TEMPLATE"], picks=not args.no_picks,
                        pick_at_prompt=args.pick_at_prompt)
    else:
        arm = Arm(args.arm, out, binary, picks=not args.no_picks, full_system_prompt=args.full_system_prompt)
    arm.new_home("home")
    rows_path = os.path.join(out, "questions.jsonl")
    done = read(rows_path) if os.path.exists(rows_path) else []
    meta = dict(arm=args.arm, run=args.run, questions=len(sequence), model=MODEL, effort=EFFORT, pin=PIN,
                claude=subprocess.run(["claude", "--version"], capture_output=True, text=True).stdout.strip(),
                binary=binary, max_usd=args.max_usd, memory_instruction="MEMORY" in t,
                no_picks=args.no_picks, full_system_prompt=args.full_system_prompt or args.plugin, plugin=args.plugin,
                pick_at_prompt=args.pick_at_prompt, folder=arm.folder,
                monot=subprocess.run([binary, "version"], capture_output=True, text=True).stdout.strip()
                if os.path.exists(binary) else "", **provenance(binary))
    if done:
        changed = differing([read_meta(out), meta], ("arm", "run", "plugin", "model", "effort", "pin", "monot_sha256"))
        if changed:
            sys.exit("%s cannot resume: %s differs from its meta.json" % (out, ", ".join(changed)))
    with open(os.path.join(out, "meta.json"), "w") as fh:
        json.dump(meta, fh, indent=2)
    feedback, past, total, within = None, [], len(order(pre, post, args.run)), True

    def finished(h, i, q):
        """The feedback the next question gets, after adding this one to arm d's history."""
        if args.arm == "a":
            return None
        text = feedback_of(t, h, i + 1, q)
        if args.arm == "d":
            past.append((icl_entry(t, q, h, i, total, os.path.join(out, "queries")), text))
        return text

    with open(rows_path, "a") as rows, open(os.path.join(out, "calls.jsonl"), "a") as calls:
        for i, q in enumerate(sequence):
            if i < len(done):
                feedback = finished(done[i], i, q)
                continue
            used = spent(out)
            if used > args.max_usd or (over and over()):
                print("stopped before run %d arm %s q%d: over --max-usd-total" % (args.run, args.arm, i + 1) if over
                      else "stopped: $%.2f spent, over --max-usd %.2f" % (used, args.max_usd))
                within = False
                break
            if args.arm == "a":
                arm.new_home("home-q%02d" % (i + 1))
                empty_folder(arm.folder)
            name = "products.db" if i < PRE else "products_drifted.db"
            if args.plugin:
                arm.db_path = data_path(name)
            else:
                arm.db = connect(name)
            notice = t["NOTICE"] if i == PRE else None
            if args.plugin:
                h = ask_tool(arm, t, q, i + 1, total, feedback, notice, calls, icl_history(t, past))
            else:
                h = ask(arm, t, q, i + 1, total, feedback, notice, calls)
            h["claude"] = meta["claude"]  # meta.json holds only the last call's version
            rows.write(json.dumps(h) + "\n")
            rows.flush()
            done.append(h)
            feedback = finished(h, i, q)
            if quiet:  # no verdict while a study runs: nobody stops it on what the answers look like
                print("run %d arm %s q%d of %d done $%.3f %s" % (args.run, args.arm, i + 1, len(sequence), h["cost_usd"],
                                                                h.get("extract", "")), flush=True)
            else:
                print("q%d id %s %s queries %d $%.3f %s" % (i + 1, q["question_id"], "right" if h["correct"] else "wrong",
                                                            h["num_queries"], h["cost_usd"], h.get("extract", "")),
                      flush=True)
    if not quiet:
        print(json.dumps(summary(out), indent=2))
    return within


def facts(mhome):
    """Arm c's facts by type, from the front matter of every memory file the extraction wrote."""
    count = {}
    for path in glob.glob(os.path.join(mhome, "repos", "**", "*.md"), recursive=True):
        if "/handoffs/" in path or "/replaced/" in path:
            continue
        with open(path) as fh:
            m = re.search(r"^\s*type: (\w+)$", fh.read().split("\n---\n")[0], re.M)
        kind = m.group(1) if m else "unknown"
        count[kind] = count.get(kind, 0) + 1
    return count


def builtin_memory(out, folder):
    """The files of Claude Code's built-in memory at the end of a run and their characters, over every home of `out`."""
    name = slug(os.path.realpath(folder))
    files = chars = 0
    for home in glob.glob(os.path.join(glob.escape(out), "home*")):
        for top, _, names in os.walk(os.path.join(home, ".claude", "projects", name, "memory")):
            for n in names:
                with open(os.path.join(top, n), errors="replace") as fh:
                    files, chars = files + 1, chars + len(fh.read())
    return dict(memory_files=files, memory_chars=chars)


def summary(out):
    """The table row of one arm's run directory, with Monot's counters for arm c."""
    meta = read_meta(out)
    rows = read(os.path.join(out, "questions.jsonl"))
    m = metrics(rows)
    s = dict(arm=meta["arm"], run=meta["run"], questions=m["questions"], correct=m["correct"],
             accuracy=round(m["accuracy"], 3), avg_queries=round(m["avg_queries"], 2), score=round(m["score"], 3),
             agent_usd=round(sum(h["cost_usd"] for h in rows), 3), agent_calls=sum(h["turns"] for h in rows),
             unparsed=sum(h.get("unparsed", False) for h in rows), **builtin_memory(out, meta["folder"]))
    log = os.path.join(out, "monot", "log", "monot.jsonl")
    if os.path.exists(log):
        lines = read(log)
        recalls = [e for e in lines if e.get("event") == "recall"]
        picks = [e for e in lines if e.get("event") == "pick"]
        runs = [e for e in lines if e.get("event") == "extract" and "to" in e]
        s.update(monot_usd=round(monot_cost(lines), 3),
                 index_size_last=recalls[-1].get("index_size") if recalls else 0,
                 injections=sum(len(e.get("injected") or []) for e in recalls),
                 picks=len(picks), picks_with_memory=sum(1 for e in picks if e.get("memory")),
                 pick_skips={k: sum(1 for e in picks if e.get("skip") == k) for k in {e.get("skip") for e in picks} if k},
                 delivered=sum(1 for e in lines if e.get("event") == "deliver"),
                 pick_drops=dict(Counter(e["reason"] for e in lines if e.get("event") == "pick_drop")),
                 mcp_calls=sum(1 for e in lines if e.get("event") == "mcp"),
                 extract_runs=len(runs), strikes=sum(1 for e in lines if e.get("event") == "extract" and "strike" in e),
                 rot_drops=sum((e.get("dropped") or {}).get("rot", 0) for e in recalls),
                 facts=facts(os.path.join(out, "monot")))
    s["usd"] = round(s["agent_usd"] + s.get("monot_usd", 0), 3)
    return s


def report(dirs):
    """One table row per arm, and the gain of b and c over a on the questions they share."""
    rows = {summary(d)["arm"]: (summary(d), read(os.path.join(d, "questions.jsonl"))) for d in dirs}
    stateless = rows.get("a", (None, None))[1]
    lines = ["| Arm | Questions | Accuracy | Mean queries | Score | Gain over a | Spend (list $) |", "|---|---|---|---|---|---|---|"]
    for arm in sorted(rows):
        s, history = rows[arm]
        g = gain(history, stateless) if stateless and arm != "a" else None
        lines.append("| %s | %d | %.2f | %.2f | %.3f | %s | %.2f |" % (arm, s["questions"], s["accuracy"], s["avg_queries"],
                                                                     s["score"], "-" if g is None else "%+.3f" % g, s["usd"]))
    print("\n".join(lines))
    for arm in sorted(rows):
        print(json.dumps(rows[arm][0]))


def run_range(text):
    """`0-4`, `9` or `0,2,5` as run indexes."""
    out = []
    for part in text.split(","):
        first, dash, last = part.partition("-")
        out += range(int(first), int(last if dash else first) + 1)
    if not out or len(set(out)) != len(out):
        raise argparse.ArgumentTypeError("no run index, or one twice: %r" % text)
    return out


def run_dirs(root):
    return sorted(os.path.dirname(p) for p in glob.glob(os.path.join(glob.escape(root), "*", "meta.json")))


def study(args):
    """Every (run index, arm) with --plugin in DIR/run<k>-<arm>, run index outer. A second call resumes. Before each
    arm-run and each question it sums the spend of every run directory under DIR, which only reads, so processes of
    different arms can share DIR; each can pass the limit by one question."""
    root, limit = os.path.abspath(args.root), args.max_usd_total
    if not args.arms or set(args.arms) - set("abcd") or len(set(args.arms)) != len(args.arms):
        sys.exit("--arms takes each of a, b, c and d once at most")
    binary = shutil.which("monot") or sys.exit("study needs monot on PATH")
    want = dict(model=MODEL, effort=EFFORT, pin=PIN, monot_sha256=sha256(binary),
                questions=min(args.questions, PRE + POST))
    for d in run_dirs(root):
        changed = differing([want, read_meta(d)], SAME_STUDY)
        if changed:
            sys.exit("%s differs from this study in %s" % (d, ", ".join(changed)))
    total = lambda: sum(spent(d) for d in glob.glob(os.path.join(glob.escape(root), "*")))
    for k in args.runs:
        for arm in args.arms:
            out = os.path.join(root, "run%d-%s" % (k, arm))
            if len(whole_lines(os.path.join(out, "questions.jsonl"))) >= want["questions"]:
                continue
            used = total()
            if used > limit:
                print("stopped before run %d arm %s: $%.2f spent, over --max-usd-total %.2f" % (k, arm, used, limit))
                sys.exit(3)
            one = parser().parse_args(["run", "--plugin", "--arm", arm, "--run", str(k), "--out", out,
                                       "--binary", binary, "--questions", str(want["questions"])])
            one.max_usd = limit - used + spent(out)  # run() counts this directory's earlier rows against it
            if not run(one, quiet=True, over=lambda: total() > limit):
                sys.exit(3)


def regret(h):
    return h["num_queries"] if h["correct"] else BUDGET


def t_interval(means):
    """The two-sided 95% t-interval of the mean of one value per run index, or None with fewer than two."""
    n = len(means)
    if n < 2:
        return None
    mid, half = sum(means) / n, T975[min(n - 1, len(T975)) - 1] * statistics.stdev(means) / n ** 0.5
    return [mid - half, mid + half]


def bootstrap(clusters):
    """The 95% percentile interval of the mean difference when whole questions are resampled. A cluster holds one
    question's integer regret differences from every run index."""
    rng, sums = random.Random(STAT_SEED), [(sum(c), len(c)) for c in clusters]
    means = []
    for _ in range(RESAMPLES):
        drawn = rng.choices(sums, k=len(sums))
        means.append(sum(s for s, _ in drawn) / (BUDGET * sum(n for _, n in drawn)))
    means.sort()
    cut = RESAMPLES // 40  # 2.5% off each end
    return [means[cut], means[-cut - 1]]


def sign_flip(values):
    """Two-sided p of mean 0 under random signs: every sign pattern up to EXACT_FLIPS values, else RESAMPLES of them."""
    seen = abs(sum(values)) - 1e-9
    extreme = lambda signs: abs(sum(s * v for s, v in zip(signs, values))) >= seen
    if len(values) <= EXACT_FLIPS:
        return sum(map(extreme, itertools.product((1, -1), repeat=len(values)))) / 2 ** len(values)
    rng = random.Random(STAT_SEED)
    hits = sum(extreme(rng.choices((1, -1), k=len(values))) for _ in range(RESAMPLES))
    return (hits + 1) / (RESAMPLES + 1)


def paired(x, y, k):
    """Run index `k`: (row of x, row of y) for each question id."""
    other = {h["question_id"]: h for h in y[k]}
    if set(other) != {h["question_id"] for h in x[k]}:
        sys.exit("run index %d: the two arms answered different questions" % k)
    return [(h, other[h["question_id"]]) for h in x[k]]


def mean_difference(pairs):
    """The mean difference in score over (row of x, row of y) pairs, kept in whole queries until the last division so
    that equal arms give exactly 0."""
    return sum(regret(b) - regret(a) for a, b in pairs) / (BUDGET * len(pairs)) if pairs else None


def contrast_run_means(x, y):
    """The mean difference of each run index that both hold, in run index order."""
    return [mean_difference(paired(x, y, k)) for k in sorted(set(x) & set(y))]


def contrast(x, y):
    """x minus y over the run indexes complete in both, paired by run index and question id. `x` and `y` map a run index
    to its question rows."""
    shared = sorted(set(x) & set(y))
    if not shared:
        return None
    pairs, means = [p for k in shared for p in paired(x, y, k)], contrast_run_means(x, y)
    diff = mean_difference
    by_question = {}
    for a, b in pairs:
        by_question.setdefault(a["question_id"], []).append(regret(b) - regret(a))
    clusters = [by_question[q] for q in sorted(by_question)]
    return dict(runs=shared, pairs=len(pairs), difference=diff(pairs), run_differences=means,
                t_interval=t_interval(means), bootstrap_interval=bootstrap(clusters),
                sign_flip_p=sign_flip([sum(c) / (BUDGET * len(c)) for c in clusters]), clusters=len(clusters),
                first_half=diff([(a, b) for a, b in pairs if a["question_num"] <= PRE]),
                second_half=diff([(a, b) for a, b in pairs if a["question_num"] > PRE]),
                accuracy_difference=(sum(a["correct"] for a, _ in pairs) - sum(b["correct"] for _, b in pairs)) / len(pairs),
                only_first_right=sum(1 for a, b in pairs if a["correct"] and not b["correct"]),
                only_second_right=sum(1 for a, b in pairs if b["correct"] and not a["correct"]))


def verdict(interval, margin):
    """The c minus b decision from the primary interval, the rules in this order."""
    if interval:
        low, high = interval
        inside = -margin < low and high < margin
        also = " (the whole interval also lies inside the margin of %g)" % margin if inside else ""
        if low > 0:
            return "Monot helps" + also
        if high < 0:
            return "Monot hurts" + also
        if inside:
            return "no difference at %g" % margin
    return "inconclusive at this sample size"


def monot_totals(per_run, rows):
    """Arm c's counters of summary() added over the run indexes, and how each question's extraction ended."""
    out = {}
    for key in ("injections", "picks", "picks_with_memory", "delivered", "mcp_calls", "extract_runs", "strikes",
                "rot_drops"):
        out[key] = sum(s.get(key, 0) for s in per_run)
    for key in ("pick_skips", "pick_drops", "facts"):
        out[key] = dict(sum((Counter(s.get(key, {})) for s in per_run), Counter()))
    out["index_size_last"] = [s.get("index_size_last", 0) for s in per_run]
    out["extraction_ends"] = dict(Counter(h.get("extract", "none") for h in rows))
    return out


def load_study(root):
    """The metas of a study root, the question rows of each arm's complete run indexes by (arm, run), their
    directories, the run directories left out, and the Claude Code versions the rows name."""
    dirs = run_dirs(root) or sys.exit("no run directory under %s" % root)
    metas = {d: read_meta(d) for d in dirs}
    changed = differing(metas.values(), SAME_STUDY)
    if changed:
        sys.exit("run directories of %s differ in %s" % (root, ", ".join(changed)))
    done, dirs_of, incomplete, seen, claude = {}, {}, [], set(), set()
    for d, meta in metas.items():
        arm, k = meta["arm"], meta["run"]
        if (arm, k) in seen:
            sys.exit("two run directories hold run index %d of arm %s" % (k, arm))
        seen.add((arm, k))
        rows = whole_lines(os.path.join(d, "questions.jsonl"))
        claude |= {h["claude"] for h in rows if "claude" in h}
        if len({h["question_id"] for h in rows}) != len(rows):
            sys.exit("%s holds a question twice" % d)
        if len(rows) < meta["questions"]:
            incomplete.append(dict(directory=os.path.basename(d), rows=len(rows), planned=meta["questions"]))
            continue
        done.setdefault(arm, {})[k] = rows
        dirs_of.setdefault(arm, {})[k] = d
    return metas, done, dirs_of, incomplete, claude


def plan(root, margin=MARGIN):
    """The blinded sample size re-estimation: from the c minus b differences of the complete run indexes it takes only
    their number and standard deviation. No mean, score, interval or verdict leaves this function."""
    done = load_study(root)[1]
    c = contrast_run_means(done.get("c", {}), done.get("b", {}))
    n = len(c)
    if n < 2:
        sys.exit("--plan needs 2 complete run indexes of c and b, found %d" % n)
    s = statistics.stdev(c)
    width = {r: T975[min(r - 1, len(T975)) - 1] * s / r ** 0.5 for r in range(n, max(n, RMAX) + 1)}
    needed = next((r for r in width if width[r] <= margin), None)
    return dict(complete_run_indexes=n, sd=s, margin=margin, rmax=RMAX, half_width={str(r): w for r, w in width.items()},
                runs_needed=needed)


def plan_text(p):
    return "\n".join(
        ["Complete run indexes: %d" % p["complete_run_indexes"],
         "Standard deviation s of the per-run-index c-b score differences: %.4f" % p["sd"], "",
         "| Run indexes R | Expected half-width |", "|---|---|"]
        + ["| %s | %.4f |" % (r, w) for r, w in p["half_width"].items()]
        + ["", "Smallest R with a half-width at or below %g: %s" % (p["margin"], p["runs_needed"] or
                                                                  "above RMAX (%d)" % p["rmax"])])


def stats(root, margin=MARGIN):
    """The numbers of a study root. A run index counts for an arm only with all its planned question rows."""
    metas, done, dirs_of, incomplete, claude = load_study(root)
    dirs = list(metas)
    versions = {k: {m.get(k) for m in metas.values()} for k in ("claude", "commit", "plugin_version")}
    versions["claude"] |= claude
    arms = {}
    for arm in sorted(done):
        runs = sorted(done[arm])
        rows = [h for k in runs for h in done[arm][k]]
        per_run = [summary(dirs_of[arm][k]) for k in runs]
        scores = [metrics(done[arm][k])["score"] for k in runs]
        arms[arm] = dict(runs=runs, questions=len(rows), accuracy=metrics(rows)["accuracy"],
                         mean_queries=metrics(rows)["avg_queries"], score=sum(scores) / len(scores),
                         run_scores=dict(zip(map(str, runs), scores)),
                         agent_usd=sum(h["cost_usd"] for h in rows),
                         monot_usd=sum(monot_cost(whole_lines(os.path.join(dirs_of[arm][k], "monot", "log",
                                                                          "monot.jsonl"))) for k in runs),
                         timed_out=sum(h.get("timed_out", False) for h in rows),
                         unparsed=sum(h.get("unparsed", False) for h in rows),
                         memory_files=sum(s["memory_files"] for s in per_run),
                         memory_chars=sum(s["memory_chars"] for s in per_run))
        if arm == "c":
            arms[arm]["monot"] = monot_totals(per_run, rows)
    contrasts = {}
    for x, y in CONTRASTS:
        found = contrast(done.get(x, {}), done.get(y, {}))
        if found:
            contrasts["%s-%s" % (x, y)] = found
    first = metas[dirs[0]]
    return dict({k: first.get(k) for k in SAME_STUDY}, margin=margin,
                claude_versions=sorted(filter(None, versions["claude"])),
                commits=sorted(filter(None, versions["commit"])),
                plugin_versions=sorted(filter(None, versions["plugin_version"])), incomplete=incomplete,
                list_spend_all_directories=sum(spent(d) for d in dirs), arms=arms, contrasts=contrasts,
                verdict=verdict(contrasts.get("c-b", {}).get("t_interval"), margin))


def markdown(s):
    signed = lambda v: "-" if v is None else "%+.4f" % v
    span = lambda v: "-" if v is None else "%+.4f to %+.4f" % tuple(v)
    table_of = lambda head, rows: ["| %s |" % " | ".join(head), "|%s" % ("---|" * len(head))] + [
        "| %s |" % " | ".join(map(str, r)) for r in rows]
    out = ["# CL-Bench study", "",
           "Model %s, effort %s, pin %s, monot SHA-256 %s, %d questions per run index." % (
               s["model"], s["effort"], s["pin"][:7], s["monot_sha256"], s["questions"]),
           "Claude Code versions: %s. Harness commits: %s. Plugin versions: %s." % tuple(
               ", ".join(s[k]) or "-" for k in ("claude_versions", "commits", "plugin_versions")),
           "List spend of every run directory: $%.2f." % s["list_spend_all_directories"]]
    out += ["Incomplete, left out: %s (%d of %d rows)." % (i["directory"], i["rows"], i["planned"])
            for i in s["incomplete"]]
    out += ["", "## Arms", ""] + table_of(
        ["Arm", "Run indexes", "Questions", "Accuracy", "Mean queries", "Score", "Score per run index", "Agent $",
         "Monot $", "Timed out (unparsed)", "Memory files", "Memory characters"],
        [[arm, ",".join(map(str, a["runs"])), a["questions"], "%.3f" % a["accuracy"], "%.2f" % a["mean_queries"],
          "%.4f" % a["score"], " ".join("%.3f" % v for v in a["run_scores"].values()), "%.2f" % a["agent_usd"],
          "%.2f" % a["monot_usd"], "%d (%d)" % (a["timed_out"], a["unparsed"]), a["memory_files"], a["memory_chars"]]
         for arm, a in s["arms"].items()])
    if "monot" in s["arms"].get("c", {}):
        out += ["", "## Monot's counters (arm c)", ""] + table_of(
            ["Counter", "Total"], [[k, json.dumps(v, sort_keys=True)] for k, v in s["arms"]["c"]["monot"].items()])
    out += ["", "## Contrasts", "", "Score of the first arm minus the second. c-b is the primary contrast.", ""] + table_of(
        ["Contrast", "Run indexes", "Difference", "95% t-interval (primary)", "95% bootstrap (secondary)",
         "Sign-flip p", "Questions 1-20", "Questions 21-40", "Accuracy difference", "Only first right",
         "Only second right"],
        [[name, len(c["runs"]), signed(c["difference"]), span(c["t_interval"]), span(c["bootstrap_interval"]),
          "%.4f" % c["sign_flip_p"], signed(c["first_half"]), signed(c["second_half"]),
          signed(c["accuracy_difference"]), c["only_first_right"], c["only_second_right"]]
         for name, c in s["contrasts"].items()])
    out += ["", "**Verdict (c-b, primary interval, margin %g): %s**" % (s["margin"], s["verdict"])]
    return "\n".join(out)


def parser():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("fetch")
    sub.add_parser("check-port")
    r = sub.add_parser("run")
    r.add_argument("--arm", choices="abcd", required=True)
    r.add_argument("--run", type=int, default=0, help="run index: picks the question order")
    r.add_argument("--questions", type=int, default=PRE + POST)
    r.add_argument("--max-usd", type=float, default=15.0, help="stop before the next question past this list spend")
    r.add_argument("--binary", default=BINARY)
    r.add_argument("--model", default=MODEL, help="the answering agent's model")
    r.add_argument("--out", help="run directory; an existing one resumes after its last question")
    r.add_argument("--no-memory-instruction", action="store_true",
                   help="leave CL-Bench's memory instruction out of every prompt")
    r.add_argument("--no-picks", action="store_true", help="arm c with pick = false: only gate injections reach Claude")
    r.add_argument("--full-system-prompt", action="store_true",
                   help="leave --exclude-dynamic-system-prompt-sections out of the claude call")
    r.add_argument("--plugin", action="store_true",
                   help="SQL as a tool, and Monot in arm c as a plugin whose hooks Claude Code fires")
    r.add_argument("--pick-at-prompt", action="store_true",
                   help="with --plugin, arm c: hold each prompt until its pick is ready and send the pick with it")
    rep = sub.add_parser("report")
    rep.add_argument("dirs", nargs="+")
    st = sub.add_parser("study")
    st.add_argument("--root", required=True, help="holds one run<k>-<arm> directory per arm-run; a second call resumes")
    st.add_argument("--runs", type=run_range, required=True, help="run indexes, as 0-4, 9 or 0,2")
    st.add_argument("--arms", default="abcd")
    st.add_argument("--max-usd-total", type=float, required=True, help="exit 3 past this list spend of the whole root")
    st.add_argument("--questions", type=int, default=PRE + POST)
    sm = sub.add_parser("stats")
    sm.add_argument("root")
    sm.add_argument("--json", dest="json_out", help="write the same numbers to this file")
    sm.add_argument("--margin", type=float, default=MARGIN)
    sm.add_argument("--plan", action="store_true",
                    help="only the sample size of stage 2: no mean, score, interval or verdict")
    return p


def main(argv=None):
    a = parser().parse_args(argv)
    if a.cmd == "fetch":
        fetch()
    elif a.cmd == "check-port":
        check_port()
    elif a.cmd == "run":
        run(a)
    elif a.cmd == "study":
        study(a)
    elif a.cmd == "stats":
        s = (plan if a.plan else stats)(a.root, a.margin)
        print((plan_text if a.plan else markdown)(s))
        if a.json_out:
            with open(a.json_out, "w") as fh:
                json.dump(s, fh, indent=2)
    else:
        report(a.dirs)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""CL-Bench's database_exploration task (Continual Learning Bench, https://github.com/pgasawa/continual-learning-bench)
ported to the standard library, to score Monot next to the Baseline.

Every arm answers the same questions in the same order, one fresh `claude -p` session per question:
  a  no memory: a fresh home per question, and no feedback from the question before;
  b  the Baseline: one home for the run, so Claude Code's built-in memory carries from question to question;
  c  the Baseline plus Monot: recall and a pick on every prompt, capture after every turn, extraction after every question;
  d  full history (with --plugin only): arm b, and each prompt holds every earlier question with its SQL, results,
     answer and feedback, as CL-Bench's `icl` system keeps them;
  e  arm b with CL-Bench's memory instruction in each prompt (with --plugin only);
  f  arm c with that instruction (with --plugin only).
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
  python3 clbench.py study --root DIR --runs 0-49 --only 0-4 --monot PATH --claude PATH --max-usd-total X
                                                   every arm of each run index at once; waits while the service
                                                   does not answer; a second call goes on
  python3 clbench.py stats DIR [--incomplete]      the paired contrasts of the finished study; --export FILE writes
                                                   the rows that are published
The protocol of the study is CLBENCH.md.

CL-Bench's prompt asks the agent to keep memory notes; `run --no-memory-instruction` leaves that request out.
`run --plugin` takes the `monot` on PATH, and the memory instruction only in arms e and f.
`run --plugin --arm c --pick-at-prompt` gives Claude each pick with its prompt, not after a tool call.
`run --no-picks` turns picks off in arm c; `run --full-system-prompt` keeps the per-machine sections in the system prompt.
"""
import argparse
import ast
import contextlib
import fcntl
import glob
import gzip
import hashlib
import json
import math
import multiprocessing
import os
import random
import re
import shlex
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
CLAUDE = "claude"  # `study` sets the pinned executable's absolute path
RETRY_WAITS = (30, 120, 600)  # seconds before each further attempt of a `claude` call that failed
# feedback: of the question before. per_question: a fresh home and project folder for each question.
ARMS = {arm: dict(per_question=arm == "a", feedback=arm != "a", monot=arm in "cf", instruction=arm in "ef",
                  history=arm == "d") for arm in "abcdef"}
CONTRASTS = (("c", "b"), ("f", "e"), ("e", "b"), ("d", "b"), ("b", "a"), ("f", "c"))  # c minus b is the primary one
MARGIN = 0.03
NO_UPDATE = dict(DISABLE_AUTOUPDATER="1", MONOT_UPDATE="0")  # for every process that runs a pinned executable
MONOT_TOML = PROVIDER + "update = false\n"  # the second switch of Monot's update check
SPEND_EXIT, WAIT_EXIT, SERVICE_EXIT = 3, 4, 5  # exit codes: spend limit, no service for too long, a claude call failed
SERVICE_WAIT, SERVICE_LIMIT, SERVICE_SECONDS = 600, 12 * 3600, 120  # between service checks, in all, for one check
SET_ASIDE_LIMIT = 3  # an arm-run set aside this often is not started again
INDEX_GATE = 10  # Monot's gate needs this many memories in the store
MARKER = "in-progress"  # in a run directory while a question runs
STOPPED = "stopped.txt"  # in a run directory whose process gave a reason when it stopped
MEMORY_PATH = re.compile(r"/\.claude/projects/[^/]+/memory/", re.I)  # a file of Claude Code's built-in memory
# The protocol's plan. `stats` gives a verdict for this plan only. The hashes are of the release v0.41.0 binary of Monot
# for aarch64-apple-darwin and of the Claude Code 2.1.358 executable.
PLAN = dict(arms="abcdef", runs=list(range(50)), questions=40,
            monot="654691c1037a157db0d15326c8f6eff73368581cf8e813a7082d80b1b4c5aead",
            claude="3d2258f595959d3fc8034b80c91dde095774637dbaddc791b21f5013c35e1763")
# What `stats --export` writes of a row, by its published name. Nothing that can hold a path or free text.
EXPORT = dict(study="study", arm="arm", run="run", position="question_num", question_id="question_id", right="correct",
              queries="num_queries", query_attempts="query_tool_calls", reward="reward", timed_out="timed_out",
              unparsed="unparsed", budget_exceeded="budget_exceeded", out_of_scope="out_of_scope",
              no_transcript="no_transcript", plugin_fault="plugin_fault", spend_usd="cost_usd")
RUN_DIR = re.compile(r"run(\d+)-([a-f])(\.failed-\d+)?$")
FILE_TOOLS = TOOLS.split(",")
MONOT_TOOL = "mcp__plugin_monot_monot__"
GIT_STUB = (os.path.join(".git", "config"), os.path.join(".git", "HEAD"))  # what set_folder writes
DATABASES = ("products.db", "products_drifted.db")
CLONE_FILES = (QUESTIONS, POST_QUESTIONS, TASK + "/prompts.py", TASK + "/task.py", "src/systems/claude/system.py",
               "src/systems/icl/system.py")  # what the harness reads from the clone
# The 0.975 quantile of Student's t for df 1 to 60. A larger df takes the value of 60: a slightly wider interval.
T975 = (
    12.7062, 4.3027, 3.1824, 2.7764, 2.5706, 2.4469, 2.3646, 2.3060, 2.2622, 2.2281, 2.2010, 2.1788, 2.1604, 2.1448,
    2.1314, 2.1199, 2.1098, 2.1009, 2.0930, 2.0860, 2.0796, 2.0739, 2.0687, 2.0639, 2.0595, 2.0555, 2.0518, 2.0484,
    2.0452, 2.0423, 2.0395, 2.0369, 2.0345, 2.0322, 2.0301, 2.0281, 2.0262, 2.0244, 2.0227, 2.0211, 2.0195, 2.0181,
    2.0167, 2.0154, 2.0141, 2.0129, 2.0117, 2.0106, 2.0096, 2.0086, 2.0076, 2.0066, 2.0057, 2.0049, 2.0040, 2.0032,
    2.0025, 2.0017, 2.0010, 2.0003)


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


def regret(h, budget=BUDGET):
    """The queries a question is charged: its own when the answer is right and every file call stayed in the arm's
    folders, else the whole budget."""
    return h["num_queries"] if h["correct"] and not h.get("out_of_scope") else budget


def metrics(history, budget=BUDGET):
    """evaluate() of task.py over the question rows: a right answer's regret is its queries, a wrong one's the budget."""
    n = len(history)
    regrets = [float(regret(h, budget)) for h in history]
    mid = n // 2
    first, second = (history[:mid], history[mid:]) if mid else (history, history)
    avg = lambda rows, f: sum(f(h) for h in rows) / len(rows) if rows else 0.0
    return dict(questions=n, correct=sum(h["correct"] for h in history), accuracy=avg(history, lambda h: h["correct"]),
                avg_queries=avg(history, lambda h: h["num_queries"]), cumulative_regret=sum(regrets),
                score=1 - sum(regrets) / (n * budget) if n else 0.0,
                first_half_avg_queries=avg(first, lambda h: h["num_queries"]),
                second_half_avg_queries=avg(second, lambda h: h["num_queries"]),
                first_half_accuracy=avg(first, lambda h: h["correct"]),
                second_half_accuracy=avg(second, lambda h: h["correct"]),
                rewards=[round(1 - r / budget, 4) for r in regrets])


def gain(history, stateless, budget=BUDGET):
    """CL-Bench's gain: the mean reward of a run minus the mean reward of the stateless arm, over the questions both
    answered."""
    reward = lambda h: 1 - regret(h, budget) / budget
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


def count_lines(count):
    """The lines of one session's count file. A last line without its newline is an interruption: no reader counts it."""
    try:
        with open(count) as fh:
            data = fh.read()
    except FileNotFoundError:
        return []
    if data and not data.endswith("\n"):
        service_down("%s ends in a broken line" % os.path.basename(count))
    return data.split("\n")[:-1]


def calls_in(count):
    """The query calls one session made: the lines of its count file."""
    return len(count_lines(count))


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
    key = ("FEEDBACK_TIMEOUT" if h["timed_out"] or h.get("unparsed") else "FEEDBACK_BUDGET_EXCEEDED" if h["budget_exceeded"]
           else "FEEDBACK_CORRECT" if h["correct"] else "FEEDBACK_INCORRECT")
    return t[key].format(**args)


def icl_entry(t, q, h, i, total, counts):
    """Arm d: one finished question as CL-Bench's `icl` history holds it, ported to the tool protocol: its prompt, each
    SQL statement with the text the query tool returned, and the answer. Both come from the session's count file. The
    history ends at the first statement past the budget, without its result and without a later answer."""
    note = lambda text: t["ICL_FEEDBACK"].format(content=text)
    calls = [json.loads(line) for line in count_lines(os.path.join(counts, h["session"]))]
    if len(calls) != h["query_tool_calls"]:
        sys.exit("%s holds %d statements, the question row says %d" % (os.path.join(counts, h["session"]),
                                                                       len(calls), h["query_tool_calls"]))
    parts = [tool_prompt(t, q["question"], i + 1, total, None, t["NOTICE"] if i == PRE else None)]
    for used, (sql, text) in enumerate(calls[:BUDGET + 1], 1):
        parts.append("query tool: %s" % sql)
        if used <= BUDGET:
            parts.append(note(text))
    if h["submitted_answer"] and len(calls) <= BUDGET:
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


def number(value):
    return type(value) in (int, float) and math.isfinite(value)


def monot_cost(lines, sessions=None):
    """List-price dollars of Monot's own calls (picks and extraction) from its log lines. None when a token count is not
    a number: the cost is then unknown."""
    usd = 0.0
    for e in lines:
        if e.get("event") in ("pick", "extract", "dedupe", "waiting_rules") and (sessions is None or e.get("session") in sessions):
            used = e.get("tokens_in") or 0, e.get("tokens_out") or 0
            if e.get("unpriced") or not all(map(number, used)):
                return None
            usd += used[0] * PRICE_IN / 1e6 + used[1] * PRICE_OUT / 1e6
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

    def __init__(self, arm, out, binary, picks=True, full_system_prompt=False, folder=None, attempt=1):
        self.arm, self.out, self.binary = arm, out, binary
        self.picks, self.full_system_prompt = picks, full_system_prompt
        # Each attempt of an arm-run has its own paths: a detached job of an attempt that was set aside cannot write
        # into the next one.
        self.state = os.path.join(out, "attempt-%d" % attempt)
        os.makedirs(self.state, exist_ok=True)
        self.base = folder or os.path.join(self.state, "proj")
        self.set_folder(self.base)
        self.home, self.reported = None, {}
        self.mhome = os.path.join(self.state, "monot") if ARMS[arm]["monot"] else None
        self.log = os.path.join(self.mhome, "log", "monot.jsonl") if self.mhome else None
        if self.mhome:
            pick_home(self.mhome, MONOT_TOML)
            if not picks:
                with open(os.path.join(self.mhome, "extract.toml"), "w") as fh:
                    fh.write(MONOT_TOML + "pick = false\n")
        self.ctx = os.path.join(self.state, "context.json")
        self.settings = json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": [
            {"type": "command", "command": "cat '%s' 2>/dev/null; true" % self.ctx}]}]}})
        self.mcp = json.dumps({"mcpServers": {"plugin_monot_monot": {
            "command": binary, "args": ["mcp"], "env": {"MONOT_HOME": self.mhome or "", "MONOT_UPDATE": "0"}}}})

    def set_folder(self, folder):
        """The arm's project folder, with a made-up origin on main."""
        self.folder = folder
        os.makedirs(os.path.join(folder, ".git", "refs", "heads"), exist_ok=True)
        with open(os.path.join(folder, ".git", "config"), "w") as fh:
            fh.write('[remote "origin"]\n\turl = https://github.com/made-up/clbench-db\n')
        with open(os.path.join(folder, ".git", "HEAD"), "w") as fh:
            fh.write("ref: refs/heads/main\n")

    def new_home(self, name):
        self.home = os.path.join(self.state, name)
        # https://code.claude.com/docs/en/env-vars#env-var-disable_autoupdater
        self.env = dict(plan_env(dict(HOME=self.home, PATH="/usr/bin:/bin"), PROVIDER), **NO_UPDATE)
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
            last = parsed_lines(self.log)[-1:]
            if last and "stop" in last[0]:
                stops += 1
                if stops >= 6:
                    return dict(extract="stopped")  # Monot's own claude call: a plugin fault, and the run goes on
                time.sleep(30)
            time.sleep(2)
        return dict(extract="not done in %d s" % EXTRACT_WAIT)

    timeout = CALL_SECONDS

    def argv(self, sid):
        args = [CLAUDE, "-p", "--output-format", "json", "--model", MODEL, "--effort", EFFORT,
                "--permission-mode", "bypassPermissions", "--tools", TOOLS, "--strict-mcp-config"]
        if not self.full_system_prompt:
            args.append("--exclude-dynamic-system-prompt-sections")
        if self.mhome:
            args += ["--settings", self.settings, "--mcp-config", self.mcp]
        return args

    def claude(self, text, sid, first, seen=lambda r, seconds: None):
        """One turn of session `sid`, its prompt on standard input. A call that fails is retried in the same session
        after RETRY_WAITS; `seen` gets every attempt with the cost of that attempt alone."""
        args, r, failed, empty = self.argv(sid), None, False, False
        for wait in (0,) + RETRY_WAITS:
            time.sleep(wait)
            resume = not first or os.path.exists(self.transcript(sid))
            at = time.monotonic()
            try:
                p = subprocess.run(args + (["--resume", sid] if resume else ["--session-id", sid]), input=text,
                                   cwd=self.folder, env=self.env, capture_output=True, text=True, timeout=self.timeout)
            except subprocess.TimeoutExpired:
                r = dict(timed_out=True, result="", total_cost_usd=0.0, resumed=resume)
                seen(r, round(time.monotonic() - at, 1))
                return r
            try:
                r = json.loads(p.stdout)
            except ValueError:
                r = dict(is_error=True, result="", total_cost_usd=0.0, error=(p.stdout + p.stderr)[-400:])
            # A resumed call reports the whole session's spend, earlier calls included:
            # https://code.claude.com/docs/en/agent-sdk/cost-tracking#accumulate-costs-across-multiple-calls
            # A call with --session-id starts a new session, so its total counts whole.
            total, before = r.get("total_cost_usd") or 0.0, self.reported.get(sid, 0.0) if resume else 0.0
            r.update(raw_cost=total, resumed=resume, exit=p.returncode)
            r["total_cost_usd"] = total - before if total >= before else total
            self.reported[sid] = total or before
            seen(r, round(time.monotonic() - at, 1))
            failed = bool(r.get("is_error")) or p.returncode != 0
            if not failed:
                if r.get("result") or empty:
                    return r
                empty = True
        if failed:
            service_down("claude failed %d times, run stopped: %s" % (
                1 + len(RETRY_WAITS), (r.get("result") or r.get("error") or "exit %d" % p.returncode)[:300]))
        return r


def service_down(why):
    """A usage limit or an outage is not a wrong answer: the child ends before the question's row is written. The marker
    stays, so `study` runs this arm-run again from its first question."""
    print(why, file=sys.stderr, flush=True)
    stop = SystemExit(SERVICE_EXIT)
    stop.why = why
    raise stop


def note_stop(out, why, root):
    """Keeps why a process stopped in its arm-run, for the set-aside list of `stats`, which is published: no home path,
    study root or email address."""
    for private, name in ((root, "ROOT"), (os.path.expanduser("~"), "~")):
        why = why.replace(private, name)
    why = re.sub(r"[\w.+-]+@[\w-]+(\.[\w-]+)+", "<email>", why)
    with open(os.path.join(out, STOPPED), "w") as fh:
        fh.write(" ".join(why.split()) + "\n")


def plugin_copy(src, dst, waits=None, habits=True, monot=None):
    """A copy of the plugin whose hooks differ in one thing: each `monot` runs with CLAUDE_CODE_ENTRYPOINT=cli. With
    `monot`, the hooks also call that executable by its path instead of the one on PATH, with its update check off.
    With `waits`, UserPromptSubmit also gets clbench_pick.py, which writes its wait per prompt to that file.
    With habits=False, the copy leaves out the `monot habits` SessionStart hook."""
    clean(dst)  # a file of an earlier copy must not stay
    shutil.copytree(src, dst)
    path = os.path.join(dst, "hooks", "hooks.json")
    with open(os.path.join(src, "hooks", "hooks.json")) as fh:
        config = json.load(fh)
    if not habits:
        config["hooks"]["SessionStart"] = [g for g in config["hooks"]["SessionStart"]
                                           if not any(h["command"].endswith("exec monot habits") for h in g["hooks"])]
    called = shlex.quote(monot) if monot else "monot"
    env = ENTRYPOINT + (" MONOT_UPDATE=0" if monot else "")
    for hook in (h for groups in config["hooks"].values() for g in groups for h in g["hooks"]):
        # Each hook is a shell line; a prefix on the whole line would reach only its first command.
        if hook["command"].count("exec monot ") != 1:
            sys.exit("hooks.json: no single `exec monot` in a hook")
        hook["command"] = (hook["command"].replace("command -v monot ", "command -v %s " % called)
                           .replace("exec monot ", "exec env %s %s " % (env, called)))
    if waits:
        # sys.executable: the hooks' PATH need not hold the harness's python3.
        config["hooks"]["UserPromptSubmit"][0]["hooks"].append(dict(
            type="command", command="env", args=[ENTRYPOINT, sys.executable, PICK_HOOK, os.path.abspath(waits)],
            timeout=PICK_WAIT + 20))
    with open(path, "w") as fh:
        json.dump(config, fh, indent=2)
    return dst


def project_folder(out, attempt=1):
    """One project folder per run directory and attempt: two roots can hold a run directory of the same name."""
    out = os.path.realpath(out)
    return os.path.join(PROJ_ROOT, "%s-%s-%d" % (os.path.basename(out), hashlib.sha256(out.encode()).hexdigest()[:12],
                                                 attempt), "proj")


def clean(path):
    """Removes a directory. A cleanup that fails raises, which stops the run."""
    if os.path.lexists(path):
        shutil.rmtree(path)


class PluginArm(Arm):
    """Arms b and c as live sessions: SQL through a tool, and in arm c Claude Code runs Monot as a plugin."""

    timeout = PLUGIN_CALL_SECONDS

    def __init__(self, arm, out, binary, result_template, picks=True, pick_at_prompt=False, attempt=1):
        super().__init__(arm, out, binary, picks=picks, full_system_prompt=True,
                         folder=project_folder(out, attempt), attempt=attempt)
        self.result_template, self.db_path = result_template, None
        waits = os.path.join(self.state, "waits.jsonl") if pick_at_prompt else None
        self.plugin = (plugin_copy(PLUGIN, os.path.join(self.state, "plugin"), waits, monot=binary)
                       if self.mhome else None)
        os.makedirs(os.path.join(out, "queries"), exist_ok=True)

    def new_home(self, name):
        super().new_home(name)
        # A pinned claude: its folder first, for Monot's own `claude` calls, and no other folder that could hold a
        # `monot` or a `claude`.
        path = (os.path.dirname(CLAUDE) + ":/usr/bin:/bin" if os.path.isabs(CLAUDE)
                else os.path.dirname(self.binary) + ":" + self.env["PATH"])
        # MONOT_UPDATE=0: a release binary would otherwise replace itself from a scratch home.
        self.env.update(PATH=path)
        if self.mhome:
            self.env.update(MONOT_HOME=self.mhome, MONOT_POLL="0")
            self.menv.update(PATH=self.env["PATH"])

    def count(self, sid):
        return os.path.join(self.out, "queries", sid)

    def argv(self, sid):
        servers = {"sql": {"command": sys.executable, "args": [SQL_SERVER], "env": {
            "CLBENCH_DB": self.db_path, "CLBENCH_COUNT": self.count(sid), "CLBENCH_RESULT": self.result_template}}}
        args = [CLAUDE, "-p", "--output-format", "json", "--model", MODEL, "--effort", EFFORT,
                "--permission-mode", "bypassPermissions", "--tools", TOOLS, "--strict-mcp-config", "--settings", NO_SYNC]
        if self.mhome:
            # --strict-mcp-config drops a plugin's own MCP server, so it is named here.
            servers["plugin_monot_monot"] = {"command": self.binary, "args": ["mcp"],
                                             "env": {"MONOT_HOME": self.mhome, "MONOT_UPDATE": "0"}}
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


def tool_prompt(t, question, num, total, feedback, notice=None, memory_dir=None):
    """The prompt of the tool protocol. With `memory_dir` it ends with CL-Bench's memory instruction, where CL-Bench's
    Claude system puts it: after the question and its reply format."""
    head, mark, _ = t["QUESTION_TEMPLATE"].partition("Actions:\n")
    if not mark:
        sys.exit("the question template has no `Actions:` line")
    t = dict(t, QUESTION_TEMPLATE=head + TOOL_PROTOCOL, SCHEMA="")
    if memory_dir is None:
        t.pop("MEMORY", None)
    return prompt(t, question, num, total, 0, feedback, memory_dir, notice).rstrip("\n")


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
                picks_dropped=dict(Counter(e.get("reason") for e in of("pick_drop"))),
                pick_skips=dict(Counter(e["skip"] for e in of("pick") if e.get("skip"))),
                monot_mcp_calls=len(of("mcp")),
                index_size=max((e["index_size"] for e in of("recall") if e.get("index_size") is not None), default=None))


def logged(calls, total, **of):
    """The callback of Arm.claude: every attempt becomes a line of calls.jsonl and adds its cost to `total`."""
    def seen(r, seconds):
        total["cost_usd"] += r.get("total_cost_usd") or 0.0
        total["call_s"] = max(total["call_s"], seconds)
        total["models"].update(r.get("modelUsage") or {})
        calls.write(json.dumps(dict(of, reply=(r.get("result") or "")[:2000], cost=r.get("total_cost_usd"),
                                    raw_cost=r.get("raw_cost"), resumed=r.get("resumed"), exit=r.get("exit"),
                                    is_error=r.get("is_error"), seconds=seconds, usage=r.get("usage"),
                                    error=r.get("error"), timed_out=r.get("timed_out"))) + "\n")
        calls.flush()
    return seen


def ask_tool(arm, t, q, num, total, feedback, notice, calls, history="", turns_ended=None):
    """One question as one session and one prompt, with one repair prompt on `--resume`. Returns the question row.
    `turns_ended` sees the row before anything waits for Monot."""
    sid, started, turns = str(uuid.uuid4()), time.monotonic(), 0
    used_up = dict(cost_usd=0.0, call_s=0.0, models=set())
    memory_dir = os.path.join(arm.projects, "memory") if "MEMORY" in t else None
    sent, found, r = [history + tool_prompt(t, q["question"], num, total, feedback, notice, memory_dir)], None, None
    for k, text in enumerate(sent):
        turns += 1
        r = arm.claude(text, sid, k == 0, logged(calls, used_up, session=sid, question_id=q["question_id"], turn=turns,
                                                 prompt_chars=len(text)))
        if r.get("timed_out"):
            break
        found = parse_action(r.get("result"))
        found = found if found and found[0].strip().upper() == "ANSWER" else None
        if found:
            break
        if k == 0:
            sent.append(repair(r.get("result") or "", text))
    used = calls_in(arm.count(sid))
    timed_out = bool(r.get("timed_out"))
    h = dict(question_id=q["question_id"], question_num=num, session=sid,
             submitted_answer=found[1] if found else "", timed_out=timed_out, unparsed=not found and not timed_out,
             budget_exceeded=used > BUDGET)
    h.update(correct=bool(found) and used <= BUDGET and evaluate(found[1], q), num_queries=min(used, BUDGET + 1),
             query_tool_calls=used, turns=turns, cost_usd=round(used_up["cost_usd"], 6), call_s=used_up["call_s"],
             models=sorted(used_up["models"]),
             other_models=other_models(arm.transcript(sid), used_up["models"], timed_out))
    if turns_ended:
        turns_ended(h)
    h.update(monot_after(arm, sid))
    h["wall_s"] = round(time.monotonic() - started, 1)
    return h


def other_models(transcript, named, timed_out):
    """The models other than the study's that answered in one session, by its transcript. `<synthetic>`, which Claude
    Code puts on a message that it writes itself, such as an error or a limit notice, is one of them. A model that only
    a reply's modelUsage names (`named`) can be an auxiliary call of Claude Code. With no message to read, the replies
    decide: they name the study's model and no other."""
    said = set()
    for e in parsed_lines(transcript):
        message = e.get("message")
        if e.get("type") == "assistant" and isinstance(message, dict) and message.get("model"):
            said.add(str(message["model"]))
    if not said:
        said = set(named) or (set() if timed_out else {"no model"})
    return sorted(said - {MODEL})


def monot_after(arm, sid):
    """What Monot does after the agent's answer, and what its log says about the session. The answer exists by now, so
    nothing here stops the run or drops the row: a failure becomes plugin_fault, and counters that cannot be read are
    null."""
    if not arm.mhome:
        return {}
    out, why = {}, None
    try:
        out = arm.end(sid)
    except Exception as e:  # a hook or a job over its time, a torn queue entry
        out, why = dict(extract="error"), type(e).__name__
    try:
        lines = monot_lines(arm.log)
        counts = monot_counts(lines, sid)
        if not os.path.exists(arm.log):
            why, counts = why or "no Monot log", dict.fromkeys(counts)
        elif not any(e.get("session") == sid and e.get("event") == "recall" for e in lines):
            why = why or "no recall line"
    except Exception as e:
        counts, why = dict.fromkeys(monot_counts([], sid)), why or type(e).__name__
    if not why and out.get("extract") != "done":
        why = "extraction: %s" % out.get("extract")
    return dict(out, plugin_fault=why, **counts)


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
    sid, used, turns, picks = str(uuid.uuid4()), 0, 0, 0
    used_up = dict(cost_usd=0.0, call_s=0.0, models=set())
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
            r = arm.claude(text, sid, turns == 0, logged(calls, used_up, session=sid, question_id=q["question_id"],
                                                         turn=turns + 1, prompt_chars=len(text)))
            turns += 1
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
             num_queries=used, turns=turns, cost_usd=round(used_up["cost_usd"], 6),
             picks_delivered=picks)
    h.update(arm.end(sid))
    return h


def parsed_lines(path):
    """The JSON objects of the lines of a file that parse, the last line included. For files that the harness does not
    write, such as transcripts and Monot's log: a torn line there must stop nothing."""
    out = []
    try:
        with open(path, errors="replace") as fh:
            for line in fh:
                with contextlib.suppress(ValueError):
                    value = json.loads(line)
                    if isinstance(value, dict):
                        out.append(value)
    except OSError:
        pass
    return out


def monot_lines(path):
    """The lines of Monot's log, with every field that the harness reads in a shape that no reader can trip over. A
    count that is not a number becomes None and marks its line `bad`: an accounting fault."""
    lines = parsed_lines(path)
    for e in lines:
        e.pop("bad", None), e.pop("unpriced", None)
        for key in ("tokens_in", "tokens_out", "index_size"):
            if e.get(key) is not None and not number(e[key]):
                e[key], e["bad"] = None, True
                if key != "index_size":
                    e["unpriced"] = True
        for key in ("event", "session", "reason", "skip"):
            if e.get(key) is not None and not isinstance(e[key], str):
                e[key] = json.dumps(e[key])
        if not isinstance(e.get("injected"), list):
            e.pop("injected", None)
        dropped = e.get("dropped")
        rot = dropped.get("rot", 0) if isinstance(dropped, dict) else 0
        if not number(rot):
            rot, e["bad"] = 0, True
        e["dropped"] = dict(rot=rot)
    return lines


def monot_log(out):
    """Monot's log lines of a run directory, over its attempts."""
    logs = glob.glob(os.path.join(glob.escape(out), "attempt-*", "monot", "log", "monot.jsonl"))
    return [e for path in sorted(logs) for e in monot_lines(path)]


def spent(out):
    """The list spend of one run directory: every `claude` call in calls.jsonl and Monot's own calls. A line of Monot's
    log whose tokens are not numbers adds nothing: its cost is unknown, and `stats` counts it."""
    return (sum(c.get("cost") or 0.0 for c in parsed_lines(os.path.join(out, "calls.jsonl")))
            + monot_cost([e for e in monot_log(out) if not e.get("unpriced")]))


def run_dirs(root):
    """(path, run index, arm, set aside) of every run directory under `root`; every other entry is not one."""
    found = []
    for name in sorted(os.listdir(root)) if os.path.isdir(root) else []:
        m = RUN_DIR.match(name)
        if m and os.path.isdir(os.path.join(root, name)):
            found.append((os.path.join(root, name), int(m.group(1)), m.group(2), bool(m.group(3))))
    return found


def total_spend(root):
    """The spend of every run directory and of every service check."""
    return (sum(spent(d[0]) for d in run_dirs(root))
            + sum(c.get("cost") or 0.0 for c in parsed_lines(os.path.join(root, "service.jsonl"))))


def service_ok(root, claude):
    """Whether the pinned claude answers one minimal call with what it was asked for. A reply that only holds a message
    about a limit is not an answer. Every call adds a line to ROOT/service.jsonl."""
    home, folder = os.path.join(root, "service-home"), os.path.join(PROJ_ROOT, "service")
    os.makedirs(home, exist_ok=True)
    os.makedirs(folder, exist_ok=True)
    args = [claude, "-p", "--output-format", "json", "--model", MODEL, "--effort", EFFORT, "--tools", "",
            "--strict-mcp-config", "--setting-sources", "", "--settings", NO_SYNC, "--no-session-persistence"]
    try:
        p = subprocess.run(args, input="Reply with OK", cwd=folder, capture_output=True, text=True,
                           env=dict(plan_env(dict(HOME=home, PATH="/usr/bin:/bin"), PROVIDER), **NO_UPDATE),
                           timeout=SERVICE_SECONDS)
        r = json.loads(p.stdout)
        said = r.get("result")
        ok = p.returncode == 0 and not r.get("is_error") and str(said).strip().lower() == "ok"
    except subprocess.TimeoutExpired:
        r, ok, said = {}, False, "no reply in %d s" % SERVICE_SECONDS
    except ValueError:
        r, ok, said = {}, False, (p.stdout + p.stderr)[-300:]
    with open(os.path.join(root, "service.jsonl"), "a") as fh:
        fh.write(json.dumps(dict(at=now(), ok=ok, cost=r.get("total_cost_usd") or 0.0, reply=str(said)[:300])) + "\n")
    return ok


def wait_for_service(root, claude):
    """Returns when the service answers. A plan's usage limit can last hours, so the study waits."""
    if service_ok(root, claude):
        return
    started = time.monotonic()
    print("%s: the service does not answer; checking every %d s, for %d h at most" % (
        now(), SERVICE_WAIT, SERVICE_LIMIT // 3600), flush=True)
    while time.monotonic() - started < SERVICE_LIMIT:
        time.sleep(SERVICE_WAIT)
        if service_ok(root, claude):
            print("%s: the service answers again after %d s" % (now(), time.monotonic() - started), flush=True)
            return
    print("%s: no answer from the service for %d h; the study stops. The same command goes on with it." % (
        now(), SERVICE_LIMIT // 3600), flush=True)
    sys.exit(WAIT_EXIT)


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    return True


def lock_file(out):
    """Outside the run directory, so a rename of the directory cannot move the lock or remove another writer's."""
    out = os.path.abspath(out)
    return os.path.join(os.path.dirname(out), "locks", os.path.basename(out) + ".lock")


@contextlib.contextmanager
def lock(path):
    """One holder per lock file, which holds its process id. A lock whose process is gone is taken over."""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path + ".guard", "a") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)  # two takers of one stale lock must not both win
        holder = 0
        with contextlib.suppress(FileNotFoundError, ValueError):
            with open(path) as fh:
                holder = int(fh.read())
        if holder > 0 and alive(holder):
            sys.exit("%s is held by process %d (delete it if that process is not this harness)" % (path, holder))
        with contextlib.suppress(FileNotFoundError):
            os.remove(path)
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
        os.write(fd, b"%d" % os.getpid())
        os.close(fd)
    try:
        yield
    finally:
        os.remove(path)


def interrupted(out):
    """Why the arm-run of `out` was cut off inside a question, or None."""
    if os.path.exists(os.path.join(out, MARKER)):
        return "a question was interrupted"
    for path in [os.path.join(out, "questions.jsonl"), os.path.join(out, "calls.jsonl")] + sorted(
            glob.glob(os.path.join(glob.escape(out), "queries", "*"))):
        with contextlib.suppress(FileNotFoundError):
            with open(path, "rb") as fh:
                data = fh.read()
            if data and not data.endswith(b"\n"):
                return "%s ends in a broken line" % os.path.relpath(path, out)
    return None


def run_lines(path):
    """The JSON objects of a file that the harness writes, one a line. A blank, torn or unreadable line raises
    ValueError: nothing is skipped."""
    try:
        with open(path) as fh:
            data = fh.read()
    except FileNotFoundError:
        return []
    if data and not data.endswith("\n"):
        raise ValueError("a broken last line")
    lines = [json.loads(line) for line in data.split("\n")[:-1]]
    if not all(isinstance(line, dict) for line in lines):
        raise ValueError("a line that is not an object")
    return lines


def rows_of(out):
    """The question rows of a run directory: what is validated is what is counted and analysed."""
    return run_lines(os.path.join(out, "questions.jsonl"))


def count_records(count):
    """(SHA-256, queries) of one session's count file, each line of it a [statement, text] record; else ValueError."""
    try:
        with open(count, "rb") as fh:
            data = fh.read()
    except FileNotFoundError:
        data = b""
    if data and not data.endswith(b"\n"):
        raise ValueError("a broken last line")
    records = [json.loads(line) for line in data.split(b"\n")[:-1]]
    if not all(isinstance(r, list) and len(r) == 2 and isinstance(r[1], str) for r in records):
        raise ValueError("a line that is not a query record")
    return hashlib.sha256(data).hexdigest(), len(records)


def row_count(out):
    try:
        with open(os.path.join(out, "questions.jsonl"), "rb") as fh:
            return fh.read().count(b"\n")
    except FileNotFoundError:
        return 0


def fault(out, k, arm, sequence, study_id, digest):
    """The one validator of a run directory: why `out` does not hold rows, partial or complete, that this study wrote
    for run index `k` and `arm` under the manifest `digest`, or None. `sequence` holds the questions of the run index
    in their order."""
    if os.path.basename(out) != "run%d-%s" % (k, arm):
        return "not the canonical name"
    try:
        rows = rows_of(out)
        if not rows:
            return None
        asked = run_lines(os.path.join(out, "calls.jsonl"))
        meta = read_meta(out)
    except (OSError, ValueError):
        return "questions.jsonl, calls.jsonl or meta.json cannot be read"
    if (meta.get("arm"), meta.get("run"), meta.get("manifest")) != (arm, k, digest):
        return "meta.json names another arm, run index or manifest"
    if len(rows) > len(sequence):
        return "more rows than questions"
    seen = set()
    for num, (h, q) in enumerate(zip(rows, sequence), 1):
        want = (study_id, digest, arm, k, num, q["question_id"])
        if tuple(h.get(x) for x in ("study", "manifest", "arm", "run", "question_num", "question_id")) != want:
            return "row %d is not this study's row of question id %s at this position" % (num, q["question_id"])
        sid, queries, calls, cost = (h.get(x) for x in ("session", "num_queries", "query_tool_calls", "cost_usd"))
        if not isinstance(sid, str) or not sid or sid in seen:
            return "row %d has no session of its own" % num
        seen.add(sid)
        flags = ("correct", "out_of_scope", "timed_out", "unparsed", "budget_exceeded")
        if not (all(type(h.get(x)) is bool for x in flags)
                and isinstance(h.get("submitted_answer"), str) and type(queries) is int and 0 <= queries <= BUDGET + 1
                and type(calls) is int and isinstance(cost, (int, float)) and cost >= 0
                and isinstance(h.get("reward"), (int, float))):
            return "row %d has a missing or invalid field" % num
        # What ask_tool writes: an unreadable reply had its repair turn, and a question without an answer holds none.
        answered = not (h["timed_out"] or h["unparsed"])
        if (h["timed_out"] and h["unparsed"] or h["budget_exceeded"] != (calls > BUDGET)
                or not answered and h["submitted_answer"] or h.get("turns") not in ((2,) if h["unparsed"] else (1, 2))
                or h.get("other_models") != []):
            return "row %d: its flags do not agree with each other" % num
        if h["correct"] != (answered and queries <= BUDGET and evaluate(h["submitted_answer"], q)):
            return "row %d: right does not agree with its answer" % num
        if abs(h["reward"] - (1 - regret(h) / BUDGET)) > 1e-9:
            return "row %d: the reward does not agree with right, queries and out_of_scope" % num
        try:
            digest_now, counted = count_records(os.path.join(out, "queries", sid))
        except (OSError, ValueError):
            return "row %d: the count file of its session holds a line that is not a query record" % num
        if calls != counted or queries != min(counted, BUDGET + 1):
            return "row %d does not agree with the count file of its session" % num
        if h.get("count_sha256") != digest_now:
            return "row %d: the count file of its session changed after the row was written" % num
    # Only a complete arm-run: in another, the calls of the cut off question have no row, and it is set aside anyway.
    if len(rows) == len(sequence) and ({(str(c.get("session")), str(c.get("question_id"))) for c in asked}
                                       != {(h["session"], str(h["question_id"])) for h in rows}):
        return "calls.jsonl and the rows name different sessions or questions"
    return None


def not_done(out, k, arm, sequence, study_id, digest):
    """Why `out` does not hold the complete and valid arm-run `k`/`arm`, or None. A study's skip of a directory and
    `stats` both ask this."""
    why = interrupted(out) or fault(out, k, arm, sequence, study_id, digest)
    if why:
        return why
    found = len(rows_of(out))
    return None if found == len(sequence) else "%d of %d rows" % (found, len(sequence))


def times_set_aside(out):
    return len(glob.glob(glob.escape(out) + ".failed-*"))


def set_aside(out, why):
    """Keeps a cut off arm-run whole as <name>.failed-<n> and removes its project folder. `why` is what the caller
    found: it is the reason when no stopped process wrote one."""
    attempt = times_set_aside(out) + 1
    n = 1
    while os.path.exists("%s.failed-%d" % (out, n)):
        n += 1
    clean(os.path.dirname(project_folder(out, attempt)))
    if not os.path.exists(os.path.join(out, STOPPED)):
        note_stop(out, why, os.path.dirname(out))  # a crash or a kill: the process wrote none
    os.rename(out, "%s.failed-%d" % (out, n))


def clear(out, k, arm, count, study_id, digest):
    """Under the arm-run's lock: True when `out` holds its complete and valid arm-run. An arm-run that did not complete
    in one process is set aside, whatever stopped it, and False. One that has all its rows and is wrong is a data fault:
    the study stops."""
    if not os.path.isdir(out) or not os.listdir(out):
        return False
    why = not_done(out, k, arm, study_sequence(k, count), study_id, digest)
    if not why:
        return True
    if not interrupted(out) and row_count(out) >= count:
        print("data fault in run%d-%s: %s. The study stops." % (k, arm, why), flush=True)
        sys.exit(1)
    set_aside(out, why)
    print("set aside run %d arm %s: %s" % (k, arm, why), flush=True)
    return False


def write_json(path, data):
    with open(path + ".tmp", "w") as fh:
        json.dump(data, fh, indent=2, sort_keys=True)
    os.replace(path + ".tmp", path)


def folder_size(top, skip=()):
    """The files below `top` and their characters, without the relative paths in `skip`."""
    files = chars = 0
    for dirpath, _, names in os.walk(top):
        for n in names:
            path = os.path.join(dirpath, n)
            if os.path.relpath(path, top) in skip:
                continue
            files += 1
            with contextlib.suppress(OSError):
                with open(path, errors="replace") as fh:
                    chars += len(fh.read())
    return files, chars


def tool_uses(transcript):
    """(name, input) of every tool call of the assistant in a transcript."""
    out = []
    for e in parsed_lines(transcript):
        message = e.get("message")
        content = message.get("content") if e.get("type") == "assistant" and isinstance(message, dict) else None
        out += [(str(b.get("name")), b.get("input")) for b in content if isinstance(b, dict)
                and b.get("type") == "tool_use"] if isinstance(content, list) else []
    return out


def inside(path, folders):
    """Whether `path` lies in one of `folders`, by file identity, so that letter case does not decide it: the closest
    ancestor of the resolved path that exists, and each ancestor of that one, is compared with each folder."""
    part = os.path.realpath(path)
    while not os.path.exists(part):
        part = os.path.dirname(part)
    while True:
        if any(os.path.exists(f) and os.path.samefile(part, f) for f in folders):
            return True
        if os.path.dirname(part) == part:
            return False
        part = os.path.dirname(part)


def observed(arm, h):
    """What one question left behind: the built-in memory and the project folder after it, the calls on built-in memory
    files, the Monot tool calls, and whether a file call left the arm's home, project folder, Monot home and plugin
    copy. Every file call goes to audit.jsonl, which holds paths; the question row holds none."""
    transcript = arm.transcript(h["session"])
    uses = tool_uses(transcript)
    allowed = [p for p in (arm.home, arm.folder, arm.mhome, arm.plugin) if p]
    outside = unknown = writes = reads = 0
    with open(os.path.join(arm.out, "audit.jsonl"), "a") as fh:
        for name, given in uses:
            if name not in FILE_TOOLS:
                continue
            path = given.get("file_path") if isinstance(given, dict) else None
            if not isinstance(path, str) or not path or "\0" in path:
                unknown += 1
                fh.write(json.dumps(dict(session=h["session"], tool=name, path=None)) + "\n")
                continue
            if path == "~" or path.startswith("~/"):
                path = arm.home + path[1:]
            full = os.path.realpath(os.path.join(arm.folder, path))
            allow = inside(full, allowed)
            # The null device holds nothing: a call on it brings no information into a question or between questions.
            null = os.path.exists(full) and os.path.samefile(full, os.devnull)
            outside += not (allow or null)
            if MEMORY_PATH.search(full) and inside(full, [arm.home]):
                writes += name in ("Write", "Edit")
                reads += name == "Read"
            fh.write(json.dumps(dict(session=h["session"], tool=name, path=path, inside=allow,
                                     **({"null_device": True} if null else {}))) + "\n")
    memory = [folder_size(d) for d in
              glob.glob(os.path.join(glob.escape(arm.home), ".claude", "projects", "*", "memory"))]
    out = dict(memory_files=sum(f for f, _ in memory), memory_chars=sum(c for _, c in memory),
               memory_writes=writes, memory_reads=reads, project_files=folder_size(arm.folder, GIT_STUB)[0],
               out_of_scope=outside > 0, unknown_paths=unknown,
               no_transcript=not parsed_lines(transcript))
    if ARMS[arm.arm]["instruction"]:  # the folder that the prompt names
        out["named_memory_files"] = folder_size(os.path.join(arm.projects, "memory"))[0]
    if arm.mhome:
        out["monot_mcp"] = dict(Counter(n[len(MONOT_TOOL):] for n, _ in uses if n.startswith(MONOT_TOOL)))
    return out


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


def git(repo, *args):
    p = subprocess.run(["git", "-C", repo] + list(args), capture_output=True, text=True)
    if p.returncode:
        sys.exit("git %s in %s failed: %s" % (args[0], repo, p.stderr.strip()))
    return p.stdout.strip()


def tree_sha256(top):
    """One hash over the path and content of every file below `top`."""
    h = hashlib.sha256()
    for dirpath, _, names in sorted(os.walk(top)):
        for n in sorted(names):
            path = os.path.join(dirpath, n)
            h.update(("%s\0%s\n" % (os.path.relpath(path, top), sha256(path) if os.path.isfile(path) else "")).encode())
    return h.hexdigest()


def version_of(path, asked):
    """What an executable prints for its version. An exit that is not 0 stops the run."""
    p = subprocess.run([path, asked], env=dict(os.environ, **NO_UPDATE), capture_output=True, text=True)
    if p.returncode:
        sys.exit("`%s %s` exits with %d" % (path, asked, p.returncode))
    return p.stdout.strip()


def executable(path, name):
    """The real file behind `--monot` or `--claude`, its version and its hash."""
    real = os.path.realpath(path)
    # Monot finds `claude` by name on PATH, so the pinned file keeps that name.
    if not os.path.isabs(path) or not os.access(real, os.X_OK) or (name == "claude" and os.path.basename(real) != name):
        sys.exit("--%s takes the absolute path of the %s executable, got %s" % (name, name, path))
    version = version_of(real, "version" if name == "monot" else "--version")
    return dict(path=real, version=version, sha256=sha256(real))


def manifest(runs, arms, count, monot, claude):
    """Everything that a study holds fixed."""
    verify()
    dirty = git(REPO, "status", "--porcelain", "--", "eval", "plugin")
    if dirty:
        sys.exit("commit first, eval/ or plugin/ differs from HEAD:\n%s" % dirty)
    if git(CLONE, "rev-parse", "HEAD") != PIN or git(CLONE, "status", "--porcelain", "--untracked-files=no"):
        sys.exit("the clone is not CL-Bench at %s, unchanged (run fetch)" % PIN[:7])
    return dict(harness_commit=git(REPO, "rev-parse", "HEAD"), plugin_sha256=tree_sha256(PLUGIN), pin=PIN,
                clone_head=PIN, clone_sha256={n: sha256(os.path.join(CLONE, n)) for n in CLONE_FILES},
                db_sha256={n: sha256(data_path(n)) for n in DATABASES}, monot=executable(monot, "monot"),
                claude=executable(claude, "claude"), model=MODEL, effort=EFFORT, tools=TOOLS,
                arms={a: ARMS[a] for a in arms}, runs=list(runs), questions=count, margin=MARGIN)


def manifest_path(root):
    return os.path.join(root, "manifest.json")


def read_manifest(root):
    if not os.path.exists(manifest_path(root)):
        sys.exit("%s has no manifest.json" % root)
    with open(manifest_path(root)) as fh:
        return json.load(fh)


def as_planned(m):
    """Whether a manifest is the protocol's plan."""
    return (m["arms"] == {a: ARMS[a] for a in PLAN["arms"]} and m["runs"] == PLAN["runs"]
            and (m["questions"], m["margin"], m["model"], m["effort"], m["tools"], m["pin"])
            == (PLAN["questions"], MARGIN, MODEL, EFFORT, TOOLS, PIN)
            and (m["monot"]["sha256"], m["claude"]["sha256"]) == (PLAN["monot"], PLAN["claude"]))


def pin_study(root, want):
    """Writes DIR/manifest.json, with a new study id, on the first call and compares on every later one. Returns the
    file's digest."""
    path = manifest_path(root)
    os.makedirs(root, exist_ok=True)
    if not os.path.exists(path):
        if run_dirs(root):
            sys.exit("%s holds run directories and no manifest.json" % root)
        temp = "%s.%d" % (path, os.getpid())
        write_json(temp, dict(want, study_id=uuid.uuid4().hex))
        with contextlib.suppress(FileExistsError):
            os.link(temp, path)  # atomic, and never over another call's manifest
        os.remove(temp)
    have, want = read_manifest(root), json.loads(json.dumps(want))
    changed = sorted(k for k in (set(have) | set(want)) - {"study_id"} if have.get(k) != want.get(k))
    if changed:
        sys.exit("%s differs from this call in: %s" % (path, ", ".join(changed)))
    return sha256(path)


def run(args, quiet=False, study=None):
    """One arm of one run. `study`, from arm_run(), holds the manifest's digest, the pinned monot and whether the whole
    root's spend reached its limit; then no verdict or summary is printed. Returns False when a spend limit stopped it."""
    global MODEL
    MODEL = args.model
    flags = ARMS[args.arm]
    if (flags["history"] or flags["instruction"]) and not args.plugin:
        sys.exit("arm %s runs with --plugin only" % args.arm)
    if args.pick_at_prompt and (not args.plugin or args.arm != "c" or args.no_picks):
        sys.exit("--pick-at-prompt needs --plugin, --arm c and picks on")
    verify()
    t = templates()
    if not (flags["instruction"] if args.plugin else not args.no_memory_instruction):
        del t["MEMORY"]
    pre, post = questions()
    sequence = order(pre, post, args.run)[:args.questions]
    out = args.out or os.path.join(RUNS, "%s-run%d-%s" % (now(), args.run, args.arm))
    os.makedirs(out, exist_ok=True)
    binary = os.path.abspath(args.binary)
    with lock(lock_file(out)):
        if study:
            study["claim"]()  # under the lock and before any row is read
        rows_path = os.path.join(out, "questions.jsonl")
        done = read(rows_path) if os.path.exists(rows_path) else []
        attempt = times_set_aside(out) + 1
        if args.plugin:
            binary = study["monot"] if study else shutil.which("monot") or sys.exit("--plugin needs monot on PATH")
            if not done:  # a fresh arm-run starts with an empty project folder
                clean(os.path.dirname(project_folder(out, attempt)))
            arm = PluginArm(args.arm, out, binary, t["QUERY_RESULT_TEMPLATE"], picks=not args.no_picks,
                            pick_at_prompt=args.pick_at_prompt, attempt=attempt)
        else:
            arm = Arm(args.arm, out, binary, picks=not args.no_picks, full_system_prompt=args.full_system_prompt,
                      attempt=attempt)
        arm.new_home("home")
        alone = bool(study and study["alone"])  # it started without all the planned arms of its run index
        meta = dict(arm=args.arm, run=args.run, questions=len(sequence), model=MODEL, effort=EFFORT, pin=PIN,
                    claude=version_of(CLAUDE, "--version"), alone=alone,
                    binary=binary, max_usd=args.max_usd if math.isfinite(args.max_usd) else None,
                    memory_instruction="MEMORY" in t, no_picks=args.no_picks,
                    full_system_prompt=args.full_system_prompt or args.plugin, plugin=args.plugin,
                    pick_at_prompt=args.pick_at_prompt, folder=arm.folder, manifest=study and study["digest"],
                    monot=version_of(binary, "version") if os.path.exists(binary) else "", **provenance(binary))
        if done:
            changed = differing([read_meta(out), meta], ("arm", "run", "plugin", "model", "effort", "pin",
                                                         "monot_sha256", "folder", "manifest"))
            if changed:
                sys.exit("%s cannot resume: %s differs from its meta.json" % (out, ", ".join(changed)))
            if args.plugin and not flags["per_question"]:
                found = folder_size(arm.folder, GIT_STUB)[0]
                if found != done[-1].get("project_files", found):
                    sys.exit("%s cannot resume: %s holds %d files, its last row says %d" % (
                        out, arm.folder, found, done[-1]["project_files"]))
        write_json(os.path.join(out, "meta.json"), meta)
        feedback, past, total, within = None, [], len(order(pre, post, args.run)), True

        def finished(h, i, q):
            """The feedback the next question gets, after adding this one to arm d's history."""
            if not flags["feedback"]:
                return None
            text = feedback_of(t, h, i + 1, q)
            if flags["history"]:
                past.append((icl_entry(t, q, h, i, total, os.path.join(out, "queries")), text))
            return text

        marker = os.path.join(out, MARKER)
        with open(rows_path, "a") as rows, open(os.path.join(out, "calls.jsonl"), "a") as calls:
            for i, q in enumerate(sequence):
                if i < len(done):
                    feedback = finished(done[i], i, q)
                    continue
                used = spent(out)
                if used >= args.max_usd:  # a study has no limit here: it stops between run indexes only
                    print("stopped: $%.2f spent, at --max-usd %.2f" % (used, args.max_usd), flush=True)
                    within = False
                    break
                with open(marker, "w") as fh:
                    fh.write("question %d\n" % (i + 1))
                    fh.flush()
                    os.fsync(fh.fileno())
                if flags["per_question"]:
                    folder = os.path.join(os.path.dirname(arm.base), "q%02d" % (i + 1), "proj")
                    clean(folder)
                    arm.set_folder(folder)
                    arm.new_home("home-q%02d" % (i + 1))
                name = "products.db" if i < PRE else "products_drifted.db"
                if args.plugin:
                    arm.db_path = data_path(name)
                else:
                    arm.db = connect(name)
                notice = t["NOTICE"] if i == PRE else None
                if args.plugin:
                    def turns_ended(h):  # before any wait for Monot: one outage gets one answer in every arm
                        if h["other_models"]:  # as at a usage limit, if the plan then answers with another model
                            service_down("run %d arm %s q%d: the session names %s, not only %s" % (
                                args.run, args.arm, i + 1, ", ".join(h["other_models"]), MODEL))
                        why = "timed out" if h["timed_out"] else "got no answer" if h["unparsed"] else None
                        if why and not study["ok"]():
                            service_down("run %d arm %s q%d %s and the service does not answer" % (
                                args.run, args.arm, i + 1, why))

                    h = ask_tool(arm, t, q, i + 1, total, feedback, notice, calls, icl_history(t, past),
                                 turns_ended if study else None)
                    # Monot's own claude call can be what the limit stopped.
                    if study and h.get("plugin_fault") and not study["ok"]():
                        service_down("run %d arm %s q%d had a plugin fault and the service does not answer" % (
                            args.run, args.arm, i + 1))
                    h.update(observed(arm, h))
                else:
                    h = ask(arm, t, q, i + 1, total, feedback, notice, calls)
                h.update(claude=meta["claude"],  # meta.json holds only the last call's version
                         manifest=meta["manifest"], study=study and study["id"], arm=args.arm, run=args.run,
                         reward=1 - regret(h) / BUDGET)
                # Commit: check the count file, build the history entry, write the row, then remove the marker.
                if args.plugin and calls_in(arm.count(h["session"])) != h["query_tool_calls"]:
                    service_down("the count file of q%d changed after its answer" % (i + 1))
                if args.plugin:
                    h["count_sha256"] = count_records(arm.count(h["session"]))[0]
                feedback = finished(h, i, q)
                rows.write(json.dumps(h) + "\n")
                rows.flush()
                os.fsync(rows.fileno())
                os.remove(marker)
                done.append(h)
                if quiet:  # no verdict while a study runs: nobody stops it on what the answers look like
                    print("run %d arm %s q%d of %d done $%.3f %s" % (args.run, args.arm, i + 1, len(sequence),
                                                                     h["cost_usd"], h.get("extract", "")), flush=True)
                else:
                    print("q%d id %s %s queries %d $%.3f %s" % (
                        i + 1, q["question_id"], "right" if h["correct"] else "wrong", h["num_queries"], h["cost_usd"],
                        h.get("extract", "")), flush=True)
    if not quiet:
        print(json.dumps(summary(out), indent=2))
    return within


def facts(mhome):
    """Arm c's facts by type, from the front matter of every memory file the extraction wrote."""
    count = {}
    for path in glob.glob(os.path.join(mhome, "**", "repos", "**", "*.md"), recursive=True):
        if "/handoffs/" in path or "/replaced/" in path:
            continue
        with open(path, errors="replace") as fh:
            m = re.search(r"^\s*type: (\w+)$", fh.read().split("\n---\n")[0], re.M)
        kind = m.group(1) if m else "unknown"
        count[kind] = count.get(kind, 0) + 1
    return count


def builtin_memory(out):
    """The files of Claude Code's built-in memory at the end of a run and their characters, over every home of `out`."""
    found = [folder_size(d) for d in
             glob.glob(os.path.join(glob.escape(out), "attempt-*", "home*", ".claude", "projects", "*", "memory"))]
    return dict(memory_files=sum(f for f, _ in found), memory_chars=sum(c for _, c in found))


def summary(out):
    """The table row of one arm's run directory, with Monot's counters for arm c."""
    meta = read_meta(out)
    rows = read(os.path.join(out, "questions.jsonl"))
    m = metrics(rows)
    s = dict(arm=meta["arm"], run=meta["run"], questions=m["questions"], correct=m["correct"],
             accuracy=round(m["accuracy"], 3), avg_queries=round(m["avg_queries"], 2), score=round(m["score"], 3),
             agent_usd=round(sum(h["cost_usd"] for h in rows), 3), agent_calls=sum(h["turns"] for h in rows),
             unparsed=sum(h.get("unparsed", False) for h in rows), **builtin_memory(out))
    lines = monot_log(out)
    if lines:
        recalls = [e for e in lines if e.get("event") == "recall"]
        picks = [e for e in lines if e.get("event") == "pick"]
        # An extraction run ends with its cursor (`to`, with `skip` when no model was asked) or with a strike.
        runs = [e for e in lines if e.get("event") == "extract" and ("to" in e or "strike" in e)]
        usd = monot_cost(lines)
        s.update(monot_usd=None if usd is None else round(usd, 3),
                 index_size_last=recalls[-1].get("index_size") if recalls else 0,
                 injections=sum(len(e.get("injected") or []) for e in recalls),
                 picks=len(picks), picks_with_memory=sum(1 for e in picks if e.get("memory")),
                 pick_skips={k: sum(1 for e in picks if e.get("skip") == k) for k in {e.get("skip") for e in picks} if k},
                 delivered=sum(1 for e in lines if e.get("event") == "deliver"),
                 pick_drops=dict(Counter(e.get("reason") for e in lines if e.get("event") == "pick_drop")),
                 mcp_calls=sum(1 for e in lines if e.get("event") == "mcp"),
                 extract_attempted=len(runs), extract_skipped=sum("skip" in e for e in runs),
                 extract_done=sum("to" in e and "skip" not in e for e in runs),
                 strikes=sum(1 for e in runs if "strike" in e),
                 rot_drops=sum((e.get("dropped") or {}).get("rot", 0) for e in recalls),
                 facts=facts(out))
    monot = s.get("monot_usd", 0)
    s["usd"] = None if monot is None else round(s["agent_usd"] + monot, 3)
    return s


def report(dirs):
    """One table row per arm, and the gain of b and c over a on the questions they share."""
    rows = {summary(d)["arm"]: (summary(d), read(os.path.join(d, "questions.jsonl"))) for d in dirs}
    stateless = rows.get("a", (None, None))[1]
    lines = ["| Arm | Questions | Accuracy | Mean queries | Score | Gain over a | Spend (list $) |", "|---|---|---|---|---|---|---|"]
    for arm in sorted(rows):
        s, history = rows[arm]
        g = gain(history, stateless) if stateless and arm != "a" else None
        lines.append("| %s | %d | %.2f | %.2f | %.3f | %s | %s |" % (
            arm, s["questions"], s["accuracy"], s["avg_queries"], s["score"], "-" if g is None else "%+.3f" % g,
            "-" if s["usd"] is None else "%.2f" % s["usd"]))
    print("\n".join(lines))
    for arm in sorted(rows):
        print(json.dumps(rows[arm][0]))


def run_range(text):
    """`0-4`, `9` or `0,2,5` as run indexes."""
    out = []
    for part in text.split(","):
        first, dash, last = part.partition("-")
        first, last = int(first), int(last if dash else first)
        if last < first:
            raise argparse.ArgumentTypeError("a descending range: %r" % part)
        out += range(first, last + 1)
    if len(set(out)) != len(out):
        raise argparse.ArgumentTypeError("a run index twice: %r" % text)
    return out


def money(text):
    value = float(text)
    if not (value > 0 and math.isfinite(value)):
        raise argparse.ArgumentTypeError("a spend limit is a positive finite number, not %r" % text)
    return value


def study_sequence(k, count):
    """The questions of run index `k` of a study, in order."""
    return order(*questions(), k)[:count]


def arm_run(root, arm, k, digest, batch, attempt, most):
    """One arm-run of a study, in its own process, from its first question to its last one. `digest` is the manifest
    that the parent scheduled it from, `batch` the arms that start together, `attempt` the number that the parent gave
    this try and `most` the set-aside limit."""
    global CLAUDE
    m = read_manifest(root)
    if sha256(manifest_path(root)) != digest or arm not in m["arms"] or k not in m["runs"]:
        sys.exit("run %d arm %s is not part of the plan that this study started with" % (k, arm))
    pin_study(root, manifest(m["runs"], m["arms"], m["questions"], m["monot"]["path"], m["claude"]["path"]))
    CLAUDE = m["claude"]["path"]
    out = os.path.join(root, "run%d-%s" % (k, arm))
    one = parser().parse_args(["run", "--plugin", "--arm", arm, "--run", str(k), "--questions", str(m["questions"]),
                               "--out", out])
    one.max_usd = math.inf  # the study checks its limit between run indexes

    claimed = []

    def claim():
        """This child works only when its attempt is still the one that is due and nothing is there yet."""
        if times_set_aside(out) != attempt - 1 or attempt > most:
            service_down("run%d-%s: attempt %d is not due, no work" % (k, arm, attempt))
        if os.listdir(out):
            if clear(out, k, arm, m["questions"], m["study_id"], digest):
                sys.exit(0)
            service_down("run%d-%s was not complete, no work" % (k, arm))
        claimed.append(out)  # from here on the directory is this child's

    try:
        run(one, quiet=True, study=dict(digest=digest, id=m["study_id"], monot=m["monot"]["path"], claim=claim,
                                        alone=len(batch) < len(m["arms"]), ok=lambda: service_ok(root, CLAUDE)))
    except SystemExit as stop:
        why = getattr(stop, "why", None) or stop.code
        if claimed and isinstance(why, str):
            note_stop(out, why, root)
        raise


def study(args):
    """Every (run index, arm) with --plugin in DIR/run<k>-<arm>. For each run index in order, one child process per arm
    at the same time, and all of them end before the next run index. A second call goes on with the arm-runs that are
    not complete. An arm-run runs in one process from its first question to its last one: one that did not is set aside
    and run again, at most --set-aside-limit times. Before the children start, the spend is summed and the study waits
    until the service answers, so it can pass the limit by one run index and a spend stop cuts no arm-run."""
    root = os.path.abspath(args.root)
    if args.set_aside_limit < 1:
        sys.exit("--set-aside-limit is 1 or more")
    if not args.arms or set(args.arms) - set(ARMS) or len(set(args.arms)) != len(args.arms):
        sys.exit("--arms takes each of %s once at most" % ", ".join(ARMS))
    if args.runs != sorted(args.runs):
        sys.exit("--runs goes up")
    only = set(args.only or args.runs)
    if only - set(args.runs):
        sys.exit("--only holds run indexes outside the plan: %s" % ", ".join(map(str, sorted(only - set(args.runs)))))
    with lock(os.path.join(root, "study.lock")):
        with open(os.path.join(root, "study.log"), "a") as fh:
            fh.write(json.dumps(dict(at=now(), arguments={k: v for k, v in vars(args).items() if k != "cmd"},
                                     harness_commit=git(REPO, "rev-parse", "HEAD"))) + "\n")
        schedule(args, root, [k for k in args.runs if k in only])


def schedule(args, root, runs):
    """The arm-runs of the run indexes `runs`, under the root's lock."""
    limit, count = args.max_usd_total, min(args.questions, PRE + POST)
    plan = manifest(args.runs, args.arms, count, args.monot, args.claude)
    digest = pin_study(root, plan)
    study_id = read_manifest(root)["study_id"]
    claude = plan["claude"]["path"]
    # harness.plan_env looks `claude` up on PATH: the pinned one comes first, and no other has to be there.
    os.environ["PATH"] = os.path.dirname(claude) + os.pathsep + os.environ.get("PATH", "")
    for k in runs:
        again = False
        while True:  # again after children that ended for want of the service
            todo, worn = [], []
            for arm in args.arms:
                out = os.path.join(root, "run%d-%s" % (k, arm))
                with lock(lock_file(out)):
                    done = clear(out, k, arm, count, study_id, digest)
                if not done:
                    todo.append(arm)
                    if times_set_aside(out) >= args.set_aside_limit:
                        worn.append("run%d-%s" % (k, arm))
            if worn:
                print("not started again, set aside %d times or more: %s. Examine the cause and write it down; only a "
                      "higher --set-aside-limit goes on." % (args.set_aside_limit, ", ".join(worn)), flush=True)
                sys.exit(1)
            if not todo:
                break
            used = total_spend(root)
            if used >= limit:
                print("stopped before run %d: $%.2f spent, at --max-usd-total %.2f" % (k, used, limit))
                sys.exit(SPEND_EXIT)
            if again:  # the small check can pass while real calls fail: tries must not follow each other in minutes
                print("%s: run %d again in %d s" % (now(), k, SERVICE_WAIT), flush=True)
                time.sleep(SERVICE_WAIT)
            wait_for_service(root, claude)
            sys.stdout.flush()  # or each child prints what is still in the buffer
            # fork: a child holds the same code and settings as this process.
            fork = multiprocessing.get_context("fork")
            children = {arm: fork.Process(target=arm_run, args=(
                root, arm, k, digest, todo, times_set_aside(os.path.join(root, "run%d-%s" % (k, arm))) + 1,
                args.set_aside_limit)) for arm in todo}
            for child in children.values():
                child.start()
            for child in children.values():
                child.join()
            failed = {arm: child.exitcode for arm, child in children.items() if child.exitcode}
            if failed:
                print("run %d: %s" % (k, ", ".join("arm %s exit %d" % f for f in failed.items())), flush=True)
                if set(failed.values()) != {SERVICE_EXIT}:
                    sys.exit(1)
                again = True
    used = total_spend(root)
    if used >= limit:
        print("$%.2f spent, at --max-usd-total %.2f" % (used, limit))
        sys.exit(SPEND_EXIT)


def t_interval(means):
    """The two-sided 95% t-interval of the mean of one value per run index, or None with fewer than two."""
    n = len(means)
    if n < 2:
        return None
    mid, half = sum(means) / n, T975[min(n - 1, len(T975)) - 1] * statistics.stdev(means) / n ** 0.5
    return [mid - half, mid + half]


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


def contrast(x, y):
    """x minus y over the run indexes complete in both, paired by run index and question id. `x` and `y` map a run index
    to its question rows."""
    shared = sorted(set(x) & set(y))
    if not shared:
        return None
    by_run = [paired(x, y, k) for k in shared]
    pairs, means, diff = [p for run in by_run for p in run], [mean_difference(run) for run in by_run], mean_difference
    return dict(runs=shared, pairs=len(pairs), difference=diff(pairs), run_differences=means,
                t_interval=t_interval(means),
                first_half=diff([(a, b) for a, b in pairs if a["question_num"] <= PRE]),
                second_half=diff([(a, b) for a, b in pairs if a["question_num"] > PRE]),
                accuracy_difference=(sum(a["correct"] for a, _ in pairs) - sum(b["correct"] for _, b in pairs)) / len(pairs),
                only_first_right=sum(1 for a, b in pairs if a["correct"] and not b["correct"]),
                only_second_right=sum(1 for a, b in pairs if b["correct"] and not a["correct"]))


def verdict(interval, margin=MARGIN):
    """The c minus b decision from the primary interval, the rules in this order."""
    if interval:
        low, high = interval
        inside = -margin < low and high < margin
        also = " (the whole interval also lies inside the margin of %g)" % margin if inside else ""
        if low > 0:
            return "c above b" + also
        if high < 0:
            return "c below b" + also
        if inside:
            return "no difference at %g" % margin
    return "inconclusive at this sample size"


def monot_totals(per_run, runs):
    """A Monot arm's counters of summary() added over the run indexes, and what the question rows say. `runs` holds the
    question rows of each run index."""
    rows = [h for run in runs for h in run]
    out = {}
    for key in ("injections", "picks", "picks_with_memory", "delivered", "extract_attempted", "extract_skipped",
                "extract_done", "strikes", "rot_drops"):
        out[key] = sum(s.get(key, 0) for s in per_run)
    for key in ("pick_skips", "pick_drops", "facts"):
        out[key] = dict(sum((Counter(s.get(key, {})) for s in per_run), Counter()))
    out["mcp_calls_by_tool"] = dict(sum((Counter(h.get("monot_mcp", {})) for h in rows), Counter()))
    out["index_size_last"] = [s.get("index_size_last", 0) for s in per_run]
    out["first_question_at_index_%d" % INDEX_GATE] = [
        next((h["question_num"] for h in run if (h.get("index_size") or 0) >= INDEX_GATE), None) for run in runs]
    out["extraction_ends"] = dict(Counter(h.get("extract", "none") for h in rows))
    return out


def load_study(root):
    """The manifest of a study root, the question rows of each finished arm-run by (arm, run index), the run indexes
    that every planned arm finished, what is missing, unexpected or wrong, and the arm-runs that were set aside, by
    arm."""
    m = read_manifest(root)
    if m["margin"] != MARGIN:
        sys.exit("the manifest's margin %s differs from the fixed margin %g" % (m["margin"], MARGIN))
    if m["runs"] != sorted(set(m["runs"])):
        sys.exit("the manifest's run indexes are not unique and ascending")
    for name in (QUESTIONS, POST_QUESTIONS):
        if sha256(data_path(name)) != m["clone_sha256"][name]:
            sys.exit("%s differs from the study's manifest" % name)
    planned = [(k, arm) for k in m["runs"] for arm in m["arms"]]
    digest = sha256(manifest_path(root))
    problems, aside, seen = [], {arm: 0 for arm in m["arms"]}, {}
    for path, k, arm, failed in run_dirs(root):
        name = os.path.basename(path)
        for sid in (h.get("session") for h in parsed_lines(os.path.join(path, "questions.jsonl"))):
            if isinstance(sid, str) and seen.setdefault(sid, name) != name:
                sys.exit("one session is in %s and in %s" % (seen[sid], name))
        if failed:
            aside[arm] = aside.get(arm, 0) + 1
        elif (k, arm) not in planned or name != "run%d-%s" % (k, arm):
            problems.append("%s: not planned or not the canonical name" % name)
    done = {}
    for k, arm in planned:
        out = os.path.join(root, "run%d-%s" % (k, arm))
        sequence = study_sequence(k, m["questions"])
        why = "missing" if not os.path.isdir(out) else not_done(out, k, arm, sequence, m["study_id"], digest)
        if why:
            problems.append("run%d-%s: %s" % (k, arm, why))
        else:
            done.setdefault(arm, {})[k] = rows_of(out)
    complete = [k for k in m["runs"] if all(k in done.get(arm, {}) for arm in m["arms"])]
    return m, {arm: {k: runs[k] for k in complete} for arm, runs in done.items()}, complete, problems, aside


def export(root, path):
    """The rows of the complete run indexes with the fields of EXPORT only, one JSON object per line."""
    m, done, complete, _, _ = load_study(root)
    with open(path, "w") as fh:
        for arm in m["arms"]:
            for k in complete:
                for h in done[arm][k]:
                    row = {name: h.get(key) for name, key in EXPORT.items()}
                    row["plugin_fault"] = bool(row["plugin_fault"])  # the reason can name a file
                    fh.write(json.dumps(row) + "\n")


def stats(root, incomplete=False):
    """The numbers of a study root. Without `incomplete` every planned arm-run must be finished; with it only the run
    indexes that every planned arm finished are read. A verdict needs the finished study of the protocol's plan."""
    m, done, complete, problems, aside = load_study(root)
    if problems and not incomplete:
        sys.exit("the planned study is not complete (stats --incomplete reads the complete run indexes):\n  "
                 + "\n  ".join(problems))
    arms = {}
    for arm in m["arms"]:
        if not complete:
            break
        runs = [done[arm][k] for k in complete]
        dirs = [os.path.join(root, "run%d-%s" % (k, arm)) for k in complete]
        rows = [h for run in runs for h in run]
        scores = [metrics(run)["score"] for run in runs]
        # Arm a has a fresh home and folder per question: its memory is the sum of its questions, else the last row's.
        kept = lambda key: {str(k): sum(h.get(key, 0) for h in run) if ARMS[arm]["per_question"] else
                            run[-1].get(key, 0) for k, run in zip(complete, runs)}
        count = lambda key: sum(bool(h.get(key)) for h in rows)
        priced = [monot_cost(monot_log(d)) for d in dirs]
        total = lambda key: sum(h.get(key) or 0 for h in rows)
        audits = [os.path.join(d, "audit.jsonl") for d in dirs]
        arms[arm] = dict(runs=complete, questions=len(rows), accuracy=metrics(rows)["accuracy"],
                         mean_queries=metrics(rows)["avg_queries"],
                         mean_attempts=total("query_tool_calls") / len(rows),
                         score=sum(scores) / len(scores), run_scores=dict(zip(map(str, complete), scores)),
                         agent_usd=total("cost_usd"), monot_usd=None if None in priced else sum(priced),
                         accounting_faults=sum(bool(e.get("bad")) for d in dirs for e in monot_log(d)),
                         models=sorted({name for h in rows for name in h.get("models", [])}),
                         other_model=sum(bool(h.get("models")) and m["model"] not in h["models"] for h in rows),
                         timed_out=count("timed_out"), unparsed=count("unparsed"), out_of_scope=count("out_of_scope"),
                         null_device_calls=sum(bool(e.get("null_device")) for p in audits if os.path.exists(p)
                                               for e in read(p)),
                         unknown_paths=total("unknown_paths"), no_transcript=count("no_transcript"),
                         plugin_faults=count("plugin_fault"), memory_writes=total("memory_writes"),
                         memory_reads=total("memory_reads"), memory_files=kept("memory_files"),
                         memory_chars=kept("memory_chars"), project_files=kept("project_files"),
                         memory_run_share=sum(v > 0 for v in kept("memory_files").values()) / len(complete),
                         memory_chars_mean=sum(kept("memory_chars").values()) / len(complete),
                         ran_without_peers=[k for k, d in zip(complete, dirs) if read_meta(d).get("alone")])
        if ARMS[arm]["monot"]:
            arms[arm]["monot"] = monot_totals([summary(d) for d in dirs], runs)
    spend = {arm: dict(retained=0.0, set_aside=0.0) for arm in m["arms"]}
    reasons = {arm: [] for arm in m["arms"]}
    for path, k, arm, failed in run_dirs(root):
        if failed:
            try:
                with open(os.path.join(path, STOPPED)) as fh:
                    why = fh.read().strip()
            except OSError:
                why = "no reason recorded"
            reasons.setdefault(arm, []).append(dict(run=k, directory=os.path.basename(path), reason=why))
        spend.setdefault(arm, dict(retained=0.0, set_aside=0.0))["set_aside" if failed else "retained"] += spent(path)
    contrasts = {}
    for x, y in CONTRASTS:
        found = contrast(done.get(x, {}), done.get(y, {}))
        if found:
            contrasts["%s-%s" % (x, y)] = found
    share = {}
    history = contrasts.get("d-b", {}).get("difference")
    for arm in ("c", "f"):
        gained = contrast(done.get(arm, {}), done.get("b", {}))
        if gained and history is not None:
            share["(%s-b)/(d-b)" % arm] = gained["difference"] / history if history > 0 else "undefined"
    planned = as_planned(m)
    return dict(incomplete=incomplete, exploratory=not planned, problems=problems, set_aside=aside,
                set_aside_reasons=reasons, runs=m["runs"],
                complete_runs=complete, study_id=m["study_id"],
                questions=m["questions"], margin=m["margin"], model=m["model"], effort=m["effort"], pin=m["pin"],
                harness_commit=m["harness_commit"], plugin_sha256=m["plugin_sha256"],
                monot={k: m["monot"][k] for k in ("version", "sha256")},
                claude={k: m["claude"][k] for k in ("version", "sha256")},
                list_spend_all_directories=total_spend(root), spend=spend, arms=arms, contrasts=contrasts,
                history_share=share,
                verdict=None if incomplete or not planned or "c-b" not in contrasts
                else verdict(contrasts["c-b"]["t_interval"], m["margin"]))


def markdown(s):
    signed = lambda v: "-" if v is None else "%+.4f" % v
    span = lambda v: "-" if v is None else "%+.4f to %+.4f" % tuple(v)
    per_run = lambda v: " ".join(map(str, v.values()))
    listed = lambda v: ",".join(map(str, v)) or "none"
    table_of = lambda head, rows: ["| %s |" % " | ".join(head), "|%s" % ("---|" * len(head))] + [
        "| %s |" % " | ".join(map(str, r)) for r in rows]
    title = [t for t, on in (("INCOMPLETE - exploratory", s["incomplete"]),
                             ("EXPLORATORY: not the protocol's plan", s["exploratory"])) if on] or ["CL-Bench study"]
    out = ["# %s" % t for t in title] + [
        "",
        "Study %s. Model %s, effort %s, CL-Bench %s, %d questions per run index, harness commit %s." % (
            s["study_id"], s["model"], s["effort"], s["pin"][:7], s["questions"], s["harness_commit"][:7]),
        "Monot %s, SHA-256 %s." % (s["monot"]["version"], s["monot"]["sha256"]),
        "Claude Code %s, SHA-256 %s." % (s["claude"]["version"], s["claude"]["sha256"]),
        "Planned run indexes: %s. Complete: %s." % (listed(s["runs"]), listed(s["complete_runs"])),
        "Estimated list spend of every run directory, set-aside ones and the service checks included: $%.2f." % (
            s["list_spend_all_directories"]),
        "Arm-runs set aside: %s." % (", ".join("%s %d" % x for x in s["set_aside"].items()) or "none")]
    out += ["- %s" % p for p in s["problems"]]
    out += ["", "## Spend by arm (estimated list $)", ""] + table_of(
        ["Arm", "Retained arm-runs", "Set-aside arm-runs"],
        [[arm, "%.2f" % v["retained"], "%.2f" % v["set_aside"]] for arm, v in s["spend"].items()])
    stops = [[arm, x["run"], x["reason"].replace("|", "/")] for arm, list_ in s["set_aside_reasons"].items() for x in list_]
    if stops:
        out += ["", "## Set-aside arm-runs", ""] + table_of(["Arm", "Run index", "Reason"], stops)
    out += ["", "## Arms", ""] + table_of(
        ["Arm", "Questions", "Accuracy", "Mean queries (capped)", "Mean query attempts", "Score", "Score per run index",
         "Agent $", "Monot $", "Memory files per run", "Memory characters per run", "Project files per run",
         "Writes to memory files", "Reads of memory files", "Share of arm-runs with a memory file",
         "Mean memory characters at the end"],
        [[arm, a["questions"], "%.3f" % a["accuracy"], "%.2f" % a["mean_queries"], "%.2f" % a["mean_attempts"],
          "%.4f" % a["score"], " ".join("%.3f" % v for v in a["run_scores"].values()), "%.2f" % a["agent_usd"],
          "-" if a["monot_usd"] is None else "%.2f" % a["monot_usd"], per_run(a["memory_files"]), per_run(a["memory_chars"]), per_run(a["project_files"]),
          a["memory_writes"], a["memory_reads"], "%.2f" % a["memory_run_share"], "%.0f" % a["memory_chars_mean"]]
         for arm, a in s["arms"].items()])
    out += ["", "## Faults by arm", ""] + table_of(
        ["Arm", "Timed out", "Unparsed", "Out of scope", "Calls on the null device", "File calls with no path",
         "No transcript", "Plugin faults", "Accounting faults", "Models of the replies", "Rows without the study's model",
         "Run indexes that ran without all peers"],
        [[arm, a["timed_out"], a["unparsed"], a["out_of_scope"], a["null_device_calls"], a["unknown_paths"],
          a["no_transcript"],
          a["plugin_faults"], a["accounting_faults"], " ".join(a["models"]), a["other_model"],
          listed(a["ran_without_peers"])]
         for arm, a in s["arms"].items()])
    for arm, a in s["arms"].items():
        if "monot" in a:
            out += ["", "## Monot's counters (arm %s)" % arm, ""] + table_of(
                ["Counter", "Total"], [[k, json.dumps(v, sort_keys=True)] for k, v in a["monot"].items()])
    out += ["", "## Contrasts", "", "Score of the first arm minus the second. c-b is primary, f-e the key secondary.",
            ""] + table_of(
        ["Contrast", "Run indexes", "Difference", "95% t-interval", "Questions 1-20", "Questions 21-40",
         "Accuracy difference", "Only first right", "Only second right"],
        [[name, len(c["runs"]), signed(c["difference"]), span(c["t_interval"]), signed(c["first_half"]),
          signed(c["second_half"]), signed(c["accuracy_difference"]), c["only_first_right"], c["only_second_right"]]
         for name, c in s["contrasts"].items()])
    out += [""] + ["Share of the history gain %s: %s." % (name, v if isinstance(v, str) else "%.2f" % v)
                   for name, v in s["history_share"].items()]
    if s["verdict"]:
        out += ["", "**Verdict (c-b, margin %g): %s**" % (s["margin"], s["verdict"])]
    return "\n".join(out)


def parser():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("fetch")
    sub.add_parser("check-port")
    r = sub.add_parser("run")
    r.add_argument("--arm", choices=list(ARMS), required=True)
    r.add_argument("--run", type=int, default=0, help="run index: picks the question order")
    r.add_argument("--questions", type=int, default=PRE + POST)
    r.add_argument("--max-usd", type=money, default=15.0, help="stop before the next question at this list spend")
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
    st.add_argument("--root", required=True, help="holds one run<k>-<arm> directory per arm-run; a second call goes on with what is not complete")
    st.add_argument("--runs", type=run_range, required=True, help="the planned run indexes, as 0-4, 9 or 0,2")
    st.add_argument("--only", type=run_range, help="run only these run indexes of the plan in this call")
    st.add_argument("--arms", default="".join(ARMS))
    st.add_argument("--set-aside-limit", type=int, default=SET_ASIDE_LIMIT,
                    help="an arm-run that was set aside this often is not started again")
    st.add_argument("--max-usd-total", type=money, required=True, help="exit 3 at this list spend of the whole root")
    st.add_argument("--questions", type=int, default=PRE + POST)
    st.add_argument("--monot", required=True, help="absolute path of the pinned monot")
    st.add_argument("--claude", required=True, help="absolute path of the pinned claude executable")
    sm = sub.add_parser("stats")
    sm.add_argument("root")
    sm.add_argument("--json", dest="json_out", help="write the same numbers to this file")
    sm.add_argument("--incomplete", action="store_true", help="only the complete run indexes, and no verdict")
    sm.add_argument("--export", help="write the rows of the complete run indexes, allowlisted fields only, to this file")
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
        s = stats(a.root, a.incomplete)
        print(markdown(s))
        if a.json_out:
            write_json(a.json_out, s)
        if a.export:
            export(a.root, a.export)
    else:
        report(a.dirs)


if __name__ == "__main__":
    main()

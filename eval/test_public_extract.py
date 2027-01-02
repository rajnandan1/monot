#!/usr/bin/env python3
import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

import harness
import public
import public_extract
from test_public import said, user

BINARY = harness.BINARY
NEEDS_BINARY = unittest.skipUnless(os.path.exists(BINARY), "needs cargo build --release, or MONOT_BINARY")


def question(qid, kind, answer, wrong):
    return dict(id=qid, kind=kind, sessions=["one"], ask="What is %s?" % qid, answer=answer, wrong=wrong)


QUESTIONS = [
    question("seal-order", "detail", "before the batch seals", ["after the batch seals"]),
    question("delimiter", "subject", "a semicolon", ["a comma"]),
    question("review", "newest", "PR #345 is open", ["there is no PR"]),
    question("row-count", "leave_out", "812", ["57"]),
]


def fact(name, description, body):
    return dict(type="decision", name=name, description=description, body=body, scope="repo", said="", when=[],
                unchecked=False, directs=False)


FACTS = {
    "Build ABC-12": [fact("null-check-order", "ABC-12: the null check runs before the batch seals",
                          "The null check in src/export.py runs first, so an empty row never reaches the batch.")],
    "keep going on ABC-12": [fact("abc-12-review", "ABC-12 waits for review as PR #345",
                                  "PR #345 for ABC-12 is open and waits for a review.")],
}
RIGHT = {"seal-order": "before the batch seals", "delimiter": "a comma", "review": "PR #345 is open"}
NOTHING = [user("2026-01-04T09:00:00Z", "is my stash empty?", "main", "p1"),
           said("2026-01-04T09:00:30Z", "Yes.", "main", "m0")]
SESSIONS = {
    "one": [user("2026-01-05T10:00:00Z", "Build ABC-12 so exports stop failing on empty rows", "main", "p1"),
            said("2026-01-05T10:01:00Z", "Done.", "main", "m1")],
    "two": [user("2026-01-06T10:00:00Z", "keep going on ABC-12 and open the PR", "main", "p1"),
            said("2026-01-06T10:01:00Z", "Opened PR #345.", "main", "m2")],
}

# "made.json" holds the facts per prompt, the answers, and which calls fail.
FAKE = r'''#!%s
import json, os, re, sys
here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "made.json")) as fh:
    made = json.load(fh)
if sys.argv[1] == "auth":
    sys.exit(made["logged_out"])
system, text = sys.argv[sys.argv.index("--system-prompt") + 1], sys.stdin.read()
kind = "extract" if system.startswith("You extract") else "merge" if system.startswith("You keep") else "answer"
with open(os.path.join(here, "calls"), "a+") as fh:
    fh.write(kind + "\n")
    fh.seek(0)
    calls = fh.read().split().count(kind)
if made["replace"] and kind == "extract" and calls == 1:
    with open(made["replace"] + ".new", "w") as fh:
        fh.write("#!/bin/sh\nexit 1\n")
    os.chmod(made["replace"] + ".new", 0o755)
    os.replace(made["replace"] + ".new", made["replace"])
if kind == made["fail"] and calls <= made["times"]:
    sys.exit(1)
reply = dict(type="result", is_error=False, usage=dict(input_tokens=100, output_tokens=10))
if kind == "extract":
    facts = [f for prompt, listed in made["facts"].items() if prompt in text for f in listed]
    reply["result"] = json.dumps(dict(facts=facts)) if calls > made["garbled"] else "no JSON here"
elif kind == "merge":
    decisions = [dict(fact=n, action="new", address="", description="", body="") for n in range(1, 9)]
    reply["result"] = json.dumps(dict(decisions=decisions))
else:
    with open(os.path.join(here, "asked"), "a") as fh:
        fh.write(text)
    answers = made["no_notes" if text.startswith("Notes:\n(none)\n") else "answers"]
    given = []
    for block in text.split("\nQuestions:\n", 1)[1].split("\n\n"):
        qid, choices = block.split("\n")[0][4:], dict(re.findall(r"^([A-H])\. (.*)$", block, re.M))
        want = answers.get(qid, "The notes do not say.")
        given.append(dict(id=qid, choice=next(k for k, v in choices.items() if v == want)))
    if calls <= made["doubled"]:
        given.append(dict(given[0], choice="A" if given[0]["choice"] != "A" else "B"))
    reply["structured_output"] = dict(answers=given)
print(json.dumps(reply))
'''


def write_lines(path, lines):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.writelines(json.dumps(line) + "\n" for line in lines)


class Case(unittest.TestCase):
    def folder(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, folder)
        return folder

    def run_tiny(self, args=(), **made):
        """The runner over the tiny set with the made-up claude. Returns what stopped it, stdout and stderr."""
        root, fake = self.folder(), self.folder()
        for sid, lines in SESSIONS.items():
            write_lines(os.path.join(root, "sessions", "app", sid + ".jsonl"), lines)
            with open(os.path.join(root, "sessions", "app", sid + ".labels.json"), "w") as fh:
                json.dump(dict(prompts=dict(p1=dict(useful=[]))), fh)
        write_lines(os.path.join(root, "questions", "sessions", "app", "app-nothing.jsonl"), NOTHING)
        with open(os.path.join(root, "questions", "app.json"), "w") as fh:
            json.dump(QUESTIONS, fh)
        made = dict(dict(logged_out=0, fail=None, times=99, garbled=0, doubled=0, replace=None, facts=FACTS, answers=RIGHT,
                         no_notes={}), **made)
        with open(os.path.join(fake, "made.json"), "w") as fh:
            json.dump(made, fh)
        with open(os.path.join(fake, "claude"), "w") as fh:
            fh.write(FAKE % sys.executable)
        os.chmod(os.path.join(fake, "claude"), 0o755)
        printed, errors, stopped = io.StringIO(), io.StringIO(), None
        with unittest.mock.patch.dict(os.environ, PATH=fake + ":/usr/bin:/bin"), contextlib.redirect_stdout(printed), \
                contextlib.redirect_stderr(errors):
            try:
                public_extract.main(list(args), root)
            except SystemExit as stop:
                stopped = stop.code
        def noted(name):
            path = os.path.join(fake, name)
            if not os.path.exists(path):
                return ""
            with open(path) as fh:
                return fh.read()

        self.calls, self.asked = noted("calls").split(), noted("asked")
        return stopped, printed.getvalue(), errors.getvalue()


class QuestionsTest(unittest.TestCase):
    def test_the_committed_questions_are_valid(self):
        repos = public_extract.load()
        ids = [q["id"] for r in repos.values() for q in r["questions"]]
        self.assertEqual(sorted(repos), ["lanternfish", "quillcart", "tidepool"])
        self.assertEqual(len(ids), len(set(ids)))
        for repo, r in repos.items():
            sids = {s["sid"] for s in r["sessions"]}
            self.assertEqual([s["sid"] for s in r["nothing"]], [repo + "-nothing"])
            for q in r["questions"]:
                with self.subTest(q["id"]):
                    self.assertIn(q["kind"], public_extract.KINDS)
                    self.assertTrue(q["sessions"])
                    self.assertLessEqual(set(q["sessions"]), sids)
                    self.assertNotIn(q["answer"], q["wrong"])

    def test_the_published_table_is_the_table_of_the_published_numbers(self):
        with open(os.path.join(public.SET, "result-extraction.json")) as numbers, \
                open(os.path.join(public.SET, "RESULTS-extraction.md")) as table:
            self.assertEqual(public_extract.table(json.load(numbers)) + "\n", table.read())

    def test_two_equal_answers_of_three_win(self):
        q = question("q", "detail", "a", ["b", "c"])
        right = lambda *choices: public_extract.right(q, [dict(q=c) for c in choices])
        self.assertTrue(right("a", "b", "a"))
        self.assertFalse(right("b", "a", "b"))
        self.assertFalse(right("a", "b", "c"), "three different answers are a miss")

    def test_a_leave_out_question_is_right_only_when_the_notes_do_not_say(self):
        q = question("q", "leave_out", "812", ["57"])
        self.assertTrue(public_extract.right(q, [dict(q=public_extract.NOT_SAID)] * 3))
        self.assertFalse(public_extract.right(q, [dict(q="812")] * 3))


@NEEDS_BINARY
class RunnerTest(Case):
    def test_a_tiny_set_gives_the_score_and_the_size(self):
        out = os.path.join(self.folder(), "numbers.json")
        stopped, printed, _ = self.run_tiny(["--binary", BINARY, "--runs", "2", "--json", out])
        self.assertIsNone(stopped)
        characters = sum(len(f["description"] + "\n\n" + f["body"]) for listed in FACTS.values() for f in listed)
        with open(out) as fh:
            n = json.load(fh)
        self.assertEqual(n["right"], dict(numerator=6, denominator=8, lowest=3, highest=3, questions=4))
        self.assertEqual(n["kinds"]["subject"], dict(numerator=0, denominator=2))
        self.assertEqual(n["kinds"]["leave_out"], dict(numerator=2, denominator=2))
        self.assertEqual(n["nothing"], dict(numerator=2, denominator=2))
        self.assertEqual((n["facts"], n["characters"]), (2, characters))
        self.assertEqual(n["missed"], dict(delimiter=2))
        self.assertEqual(n["struck"], 0)
        self.assertNotIn("no usable reply", printed)
        for listed in FACTS.values():
            self.assertIn("decision: " + listed[0]["description"] + "\n\n" + listed[0]["body"], self.asked)
        self.assertEqual(n["answers"]["tokens_in"], 600, "two runs of three calls")
        self.assertEqual(n["extraction"]["tokens_out"], 10 * sum(c != "answer" for c in self.calls))
        self.assertEqual([run["right"] for run in n["runs"]], [3, 3])
        self.assertEqual(printed, public_extract.table(n) + "\n")
        self.assertIn("| Right answers | 75%, 6 of 8; lowest run 3 of 4, highest run 3 of 4 |", printed)
        self.assertIn("Missed questions: delimiter in 2 of 2 runs.", printed)

    def test_a_stored_fact_from_a_nothing_session_and_a_leaked_value_count_against_the_run(self):
        out = os.path.join(self.folder(), "numbers.json")
        facts = dict(FACTS, **{"is my stash empty?": [fact("stash-empty", "The stash is empty", "git stash list is empty.")]})
        stopped, _, _ = self.run_tiny(["--binary", BINARY, "--runs", "1", "--json", out], facts=facts,
                                      answers=dict(RIGHT, **{"row-count": "812"}))
        self.assertIsNone(stopped)
        with open(out) as fh:
            n = json.load(fh)
        self.assertEqual(n["nothing"], dict(numerator=0, denominator=1))
        self.assertEqual(n["kinds"]["leave_out"], dict(numerator=0, denominator=1))

    def test_a_failed_extraction_or_two_failed_answer_calls_fail_the_run(self):
        for fail, times in (("extract", 99), ("answer", 2)):
            with self.subTest(fail):
                out = os.path.join(self.folder(), "numbers.json")
                stopped, printed, errors = self.run_tiny(["--binary", BINARY, "--runs", "1", "--json", out],
                                                         fail=fail, times=times)
                self.assertEqual(stopped, "the run is not a result; wrote no file to " + out, "a text makes the exit code 1")
                self.assertFalse(os.path.exists(out))
                self.assertTrue(printed.startswith("FAILED RUN: "), printed)
                self.assertIn(" app: ", errors)
                self.assertNotIn(" app: ", printed, "error texts go to stderr only")
                self.assertEqual(self.calls.count(fail), 2, "two stops end the worker")

    def test_one_failed_answer_call_is_made_again(self):
        stopped, printed, _ = self.run_tiny(["--binary", BINARY, "--runs", "1"], fail="answer", times=1)
        self.assertIsNone(stopped)
        self.assertEqual(self.calls.count("answer"), 4)
        self.assertIn("3 of 4", printed)

    def test_a_struck_extraction_call_is_counted_and_said_under_the_table(self):
        out = os.path.join(self.folder(), "numbers.json")
        stopped, printed, _ = self.run_tiny(["--binary", BINARY, "--runs", "1", "--json", out], garbled=2)
        self.assertIsNone(stopped)
        with open(out) as fh:
            n = json.load(fh)
        self.assertEqual((n["struck"], n["runs"][0]["struck"], n["facts"]), (1, 1, 2))
        self.assertIn("\n\n1 extraction call gave no usable reply, so its session ran again after the other sessions of its "
                      "repo. The tokens of that call are not counted.\n\n", printed)

    def test_a_reply_with_two_choices_for_one_question_is_asked_again(self):
        stopped, printed, errors = self.run_tiny(["--binary", BINARY, "--runs", "1"], doubled=1)
        self.assertIsNone(stopped)
        self.assertEqual(self.calls.count("answer"), 4)
        self.assertIn("two choices", errors)
        self.assertIn("3 of 4", printed)

    def test_a_replaced_binary_neither_stops_nor_changes_a_run(self):
        folder = self.folder()
        named, out = os.path.join(folder, "monot"), os.path.join(folder, "numbers.json")
        shutil.copy(BINARY, named)
        version = subprocess.run([named, "version"], capture_output=True, text=True).stdout.strip()
        stopped, _, errors = self.run_tiny(["--binary", named, "--runs", "2", "--json", out], replace=named)
        self.assertEqual((stopped, errors), (None, ""))
        with open(named) as fh:
            self.assertEqual(fh.read(), "#!/bin/sh\nexit 1\n", "the made-up claude replaced the file")
        with open(out) as fh:
            n = json.load(fh)
        self.assertEqual((n["version"], [run["right"] for run in n["runs"]]), (version, [3, 3]))

    def test_check_passes_and_reports_a_question_that_needs_no_notes(self):
        everything = {q["id"]: q["answer"] for q in QUESTIONS}
        stopped, printed, _ = self.run_tiny(["--check"], answers=everything)
        self.assertEqual((stopped, printed), (None, "All 4 questions passed.\n"))
        stopped, printed, _ = self.run_tiny(["--check"], answers=everything, no_notes={"delimiter": "a semicolon"})
        self.assertEqual(stopped, 1)
        self.assertEqual(printed, 'app delimiter: with no notes the answer is "a semicolon", not "The notes do not say."\n'
                                  "1 of 4 questions failed.\n")

    def test_no_login_stops_the_run_before_any_call(self):
        for args in (["--binary", BINARY], ["--check"]):
            stopped, printed, _ = self.run_tiny(args, logged_out=1)
            self.assertIn("logged in", str(stopped))
            self.assertEqual((printed, self.calls), ("", []))


if __name__ == "__main__":
    unittest.main()

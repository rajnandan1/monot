#!/usr/bin/env python3
"""Jev, the eval judge (ticket 09): labels the level-2 candidates of each case, calibrated against spec Appendix A.

    python3 eval/judge.py calibrate    # Jev against the 14 hand labels, written to ~/.monot/eval/calibration.jsonl

Jev is reached only through the sensibility plugin's judge.py (MONOT_JUDGE overrides its path), never from the
binary. `harness.py report` calls `label_case` for every candidate that has no label yet; labels are keyed by case,
address and text hash in labels.jsonl, append-only, and reused until the memory's text changes (ticket 16).
"""
import glob
import json
import os
import subprocess
import sys
from datetime import datetime, timezone

import harness

LABELS = ("useful", "partly", "noise")
CRITERIA = {
    "useful": "it states a fact, decision, pointer or gotcha that the task in `prompt` needs and the prompt does not already contain",
    "partly": "it is about the subject of `prompt` but adds little the task needs, or only a part of it applies",
    "noise": "it is about something else, or only repeats what `prompt` already says",
}
JUDGE = [os.environ.get("MONOT_JUDGE", ""),
         os.path.expanduser("~/.claude/plugins/marketplaces/sensibility/skills/judge/scripts/judge.py"),
         os.path.expanduser("~/Code/sensibility/skills/judge/scripts/judge.py")]
MEMORY_CHARS = 1500
# What the index holds of a body (src/index.rs BODY_BYTES): a labeled memory and a dedupe candidate are read that far.
BODY_CHARS = 4096
CONTEXT_CHARS = 400
REPLY_CHARS = 4000


class JudgeError(Exception):
    pass


def ask(state, questions):
    """One Jev call; a second failure stops the run, as the build notes ask."""
    script = next((p for p in JUDGE if p and os.path.exists(p)), None)
    if not script:
        raise JudgeError("no judge.py: install the sensibility plugin or set MONOT_JUDGE")
    last = None
    for _ in range(2):
        run = subprocess.run([sys.executable, script, json.dumps(questions), "--state", json.dumps(state)],
                             capture_output=True, text=True)
        if run.returncode == 0:
            return json.loads(run.stdout)["answers"]
        last = (run.stdout or run.stderr).strip()
        if run.returncode == 2:
            break
    raise JudgeError("Jev failed twice: %s" % last)


def question(key):
    return dict(type="choice", criteria=CRITERIA,
                instructions="A coding assistant is about to answer `prompt`; `earlier_prompts` is what the user asked "
                             "before, and `last_reply` is the end of the assistant's last message before `prompt` (empty "
                             "when `prompt` opens the session). Would the memory `memories.%s` help it answer or act on "
                             "`prompt`?" % key)


def label_texts(prompt, earlier, texts, reply=""):
    """Labels {key: memory text} for one prompt in one call. Returns {key: (label, probabilities)}."""
    if not texts:
        return {}
    state = dict(prompt=prompt, earlier_prompts=[e[:CONTEXT_CHARS] for e in earlier], last_reply=reply[-REPLY_CHARS:],
                 memories={k: t[:BODY_CHARS] for k, t in texts.items()})
    answers = ask(state, {k: question(k) for k in texts})
    out = {}
    for k, a in answers.items():
        probs = a.get("probabilities") or {}
        out[k] = (a.get("choice") if a.get("choice") in LABELS else max(LABELS, key=lambda l: probs.get(l, 0)), probs)
    return out


def label_case(case, candidates, memories, earlier, reply):
    """Jev labels of a case's unlabeled candidates: rows for labels.jsonl."""
    keys = {"m%d" % i: c for i, c in enumerate(candidates, 1) if c["address"] in memories}
    got = label_texts(case["prompt"], earlier, {k: harness.memory_text(memories[c["address"]]) for k, c in keys.items()},
                      reply)
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    return [dict(case=case["id"], address=c["address"], text_hash=c["text_hash"], label=got[k][0], judge="jev", at=now,
                 note=got[k][1]) for k, c in keys.items() if k in got]


def dedupe_check(fact, candidates, old=None):
    """Ticket 26's questions for one written fact: per candidate, does it already state the fact (repeat) and does the
    fact make it out of date (supersede); for a replace, does the merged fact keep the old copy's detail."""
    repeat, supersede = [], []
    for at in range(0, len(candidates), 5):
        texts = {"c%d" % i: t[:BODY_CHARS] for i, t in enumerate(candidates[at:at + 5])}
        questions = {}
        for k in texts:
            questions["repeat_" + k] = dict(type="noul", instructions="Does `candidates.%s` already state what `fact` says, "
                                            "so a reader of it would learn nothing new from `fact`?" % k)
            questions["supersede_" + k] = dict(type="noul", instructions="Is `candidates.%s` about the same thing as `fact`, "
                                               "and does `fact` make it wrong or out of date?" % k)
        answers = ask(dict(fact=fact[:MEMORY_CHARS], candidates=texts), questions)
        repeat += [answers.get("repeat_" + k, {}).get("noul", 0.0) for k in texts]
        supersede += [answers.get("supersede_" + k, {}).get("noul", 0.0) for k in texts]
    kept = None
    if old is not None:
        kept = ask(dict(fact=fact[:MEMORY_CHARS], old=old[:MEMORY_CHARS]), dict(kept=dict(
            type="noul", instructions="`fact` replaced `old`. Does `fact` keep every detail of `old` that is still true?"
        ))).get("kept", {}).get("noul", 0.0)
    return dict(repeat=repeat, supersede=supersede, kept=kept)


def says(question, texts):
    """Spec 3.12's pass question over memories: Jev's yes probability that each memory text answers `question` yes."""
    out = []
    for at in range(0, len(texts), 5):
        memories = {"m%d" % i: t[:BODY_CHARS] for i, t in enumerate(texts[at:at + 5], 1)}
        answers = ask(dict(memories=memories), {k: dict(type="noul", instructions="Read `memories.%s`. %s" % (k, question))
                                                for k in memories})
        out += [answers.get(k, {}).get("noul", 0.0) for k in memories]
    return out


def openviking_block(session, at):
    """The digest lines OpenViking injected after the prompt at `at`, from the transcript."""
    for path in glob.glob(os.path.join(harness.PROJECTS, "*", session + ".jsonl")):
        seen = False
        with open(path, encoding="utf-8", errors="replace") as fh:
            for line in fh:
                try:
                    o = json.loads(line)
                except ValueError:
                    continue
                seen = seen or o.get("timestamp") == at
                a = o.get("attachment") or {}
                if seen and a.get("type") == "hook_additional_context":
                    c = a.get("content")
                    c = c if isinstance(c, str) else "\n".join(x if isinstance(x, str) else x.get("text", "") for x in c or [])
                    if "<openviking-context>" in c:
                        return "\n".join(l for l in c.splitlines()
                                         if l.strip() and not l.startswith(("<", "Relevant memory from OpenViking",
                                                                            "OpenViking memory digest")))
    return None


def calibrate():
    cases = [c for c in harness.read(os.path.join(harness.EVAL, "cases.jsonl")) if c["id"].startswith("A")]
    if len(cases) != len(harness.HAND):
        sys.exit("expected %d Appendix A cases, found %d" % (len(harness.HAND), len(cases)))
    rows = []
    for case, hand in zip(cases, harness.HAND):
        block = openviking_block(case["session"], case["at"])
        if block is None:
            rows.append(dict(case=case["id"], hand=hand, jev=None, note="OpenViking block not found"))
            continue
        s = harness.scan(glob.glob(os.path.join(harness.PROJECTS, "*", case["session"] + ".jsonl"))[0])
        earlier = [t["ask"] for t in s["turns"] if t["real"] and t["at"] < case["at"]][-2:]
        got = label_texts(case["prompt"], earlier, {"m1": block}, harness.reply_before(s, case["at"]))["m1"]
        rows.append(dict(case=case["id"], hand=hand, jev=got[0], note=got[1]))
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    with open(os.path.join(harness.EVAL, "calibration.jsonl"), "a") as fh:
        fh.writelines(json.dumps(dict(r, at=now)) + "\n" for r in rows)
    print(harness.agreement(rows))
    return rows


if __name__ == "__main__":
    if sys.argv[1:] == ["calibrate"]:
        calibrate()
    else:
        sys.exit(__doc__)

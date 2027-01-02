#!/usr/bin/env python3
"""Cross-check of the daily stats and uses.jsonl by a second count from the log and the transcripts.

    cp -R the home without eval/ to COPY, delete COPY/stats/state.json, then
    MONOT_HOME=COPY monot stats --job
    python3 eval/stats_check.py --home COPY [--days 3] [--sample 10] [--seed 0]

The count follows the GLOSSARY.md definitions ("Cached input share", "Split by model", "Uses file", "Used signal"),
not src/stats.rs. It takes from harness.py only the reader of the live log, the match of a recall line to its turn, the
address-to-file path and the identifiers of a recall line logged without them. It counts Claude Code sessions: the log
lines without a "coding_agent", against the row minus its codex and opencode blocks, without the memories that a Codex
or OpenCode session got. Writes report.md under ~/.monot/eval/stats-check/ (--out).
"""
import argparse
import glob
import json
import os
import random
import re
from collections import Counter, defaultdict
from datetime import datetime, timezone

import harness

NOT_PROMPTS = ("<local-command-stdout>", "<local-command-caveat>", "<system-reminder>", "<bash-input>",
               "This session is being continued from a previous conversation")


def jsonl(path):
    out = []
    with open(path, encoding="utf-8", errors="replace") as fh:
        for line in fh:
            try:
                o = json.loads(line)
            except ValueError:
                continue
            if isinstance(o, dict):
                out.append(o)
    return out


def ms_of(stamp):
    return int(datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp() * 1000) if stamp else 0


def day_of(ms):
    return datetime.fromtimestamp(ms / 1000).date().isoformat()


def prompt_text(line):
    """The prompt a transcript line opens a turn with, or None. A task notification opens a turn too."""
    if line.get("type") != "user" or line.get("isMeta"):
        return None
    content = (line.get("message") or {}).get("content")
    if isinstance(content, list):
        if any(b.get("type") == "tool_result" for b in content):
            return None
        content = "\n".join(b.get("text", "") for b in content if b.get("type") == "text")
    if not isinstance(content, str) or not content.strip():
        return None
    if "<command-name>" in content:
        parts = [re.search(r"<%s>(.*?)</%s>" % (tag, tag), content, re.S) for tag in ("command-name", "command-args")]
        return " ".join(m.group(1).strip() for m in parts if m).strip()
    start = content.lstrip()
    # A task notification starts with a tag. A text that only names that tag is no notification.
    if start.startswith(NOT_PROMPTS) and not (start.startswith("<") and "<task-notification>" in content):
        return None
    return content


def turns_of(lines, until, odd):
    """A transcript's turns up to `until` (ms). `odd` counts the lines that the definitions do not clearly cover."""
    turns = []
    for line in lines:
        at = ms_of(line.get("timestamp"))
        if at > until:
            continue
        usage = line.get("type") == "assistant" and (line.get("message") or {}).get("usage")
        if line.get("isSidechain"):
            odd["usage lines on a sidechain"] += bool(usage)
            continue
        text = prompt_text(line)
        if text is not None:
            turns.append(dict(at=at, ask=text, start=datetime.fromtimestamp(at / 1000, timezone.utc),
                              prompt_id=line.get("promptId"), messages={}, said=[]))
            odd["turns whose prompt has no timestamp"] += not at
            continue
        if line.get("type") != "assistant":
            continue
        if not turns:
            odd["usage lines before the first prompt"] += bool(usage)
            continue
        message = line.get("message") or {}
        mid = message.get("id") or line.get("requestId") or line.get("uuid")
        seen = turns[-1]["messages"].get(mid)
        if seen and seen["usage"] != (message.get("usage") or {}):
            keys = ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens")
            odd["messages whose input usage differs between lines"] += any(
                seen["usage"].get(k) != (message.get("usage") or {}).get(k) for k in keys)
        turns[-1]["messages"][mid] = dict(usage=message.get("usage") or {}, model=seen["model"] if seen else message.get("model"))
        odd["usage lines of an API error"] += bool(line.get("isApiErrorMessage") and any((message.get("usage") or {}).values()))
        if line.get("isApiErrorMessage"):
            continue
        content = message.get("content")
        for block in content if isinstance(content, list) else []:
            if block.get("type") == "text":
                turns[-1]["said"].append(block.get("text") or "")
            elif block.get("type") == "tool_use":
                turns[-1]["said"].append(json.dumps(block.get("input"), ensure_ascii=False, separators=(",", ":")))
    return turns


def model_of(turn):
    return next((m["model"] for m in turn["messages"].values() if m["model"] not in (None, "", "<synthetic>")), None)


def shares(log, transcripts, days):
    """Per day: cache read and all input tokens, each message id once over every session, and sessions per model."""
    out = {}
    for day in days:
        sids = {e["session"] for e in log if e.get("session") and day_of(e["at"]) == day}
        seen, read, total, models, repeats = {}, 0, 0, defaultdict(set), Counter()
        for sid in sorted(sids & set(transcripts)):
            for turn in transcripts[sid]:
                if not turn["at"] or day_of(turn["at"]) != day:
                    continue
                if model_of(turn):
                    models[model_of(turn)].add(sid)
                for mid, m in turn["messages"].items():
                    u = m["usage"]
                    hit = u.get("cache_read_input_tokens") or 0
                    size = hit + (u.get("input_tokens") or 0) + (u.get("cache_creation_input_tokens") or 0)
                    if mid in seen:
                        repeats["same session" if seen[mid] == sid else "another session"] += 1
                        continue
                    seen[mid] = sid
                    read += hit
                    total += size
        out[day] = dict(read=read, total=total, models={m: len(s) for m, s in sorted(models.items())},
                        sessions_without_transcript=len(sids - set(transcripts)), repeats=dict(repeats))
    return out


def queued_of(lines):
    """(ms, prompt hash) of each prompt queued while a turn ran; such a prompt has no line of its own."""
    return [(ms_of(line.get("timestamp")), harness.fnv(line.get("content") or "")) for line in lines
            if line.get("type") == "queue-operation" and line.get("operation") == "enqueue"]


def was_used(turn, address, idents):
    """The used signal: Claude's text or tool inputs quote the address or its file name, or repeat an identifier of
    the memory that the prompt lacks. The prompt lacks it unless its text holds it, without its backticks and last dot,
    with no letter, digit, _ or - right after it. None, so not judged, when the prompt lacks no identifier of the memory."""
    held = lambda i: re.search(re.escape(i.strip("`").rstrip(".")) + r"(?![A-Za-z0-9_-])", turn["ask"])
    lacked = [i for i in idents if not held(i)]
    if not lacked:
        return None
    after = "\n".join(turn["said"])
    stem = re.escape(address.rsplit("/", 1)[-1])
    if re.search(r"(?<![A-Za-z0-9_-])%s(?![A-Za-z0-9_-])" % stem, after):
        return True
    return any(re.search(r"[^\W_]", i) and i in after for i in (i.rstrip(".") for i in lacked))


def logged_idents(listed, address, home):
    if listed is not None:
        return listed
    path = harness.address_path(address, home)
    return harness.line_idents(path) if path and os.path.exists(path) else None


def given_of(e):
    """The memories a log line says reached Claude: a gate's injections, or a delivered pick."""
    if e.get("event") == "recall":
        candidates = {c["address"] for c in e.get("candidates") or []}
        return [a for a in e.get("injected") or [] if a in candidates]
    return [e["memory"]] if e.get("event") == "deliver" and e.get("memory") else []


def claude_of(row):
    """A daily row minus its codex and opencode blocks: what the day's Claude Code sessions gave."""
    blocks = [row[k] for k in ("codex", "opencode") if row.get(k)]
    if not blocks:
        return row
    none = dict(read=0, total=0)
    cached = row.get("cached_input") or none
    theirs = [b.get("cached_input") or none for b in blocks]
    models = {m: v.get("sessions", 0) - sum((b.get("models") or {}).get(m, {}).get("sessions", 0) for b in blocks)
              for m, v in (row.get("models") or {}).items()}
    return dict(row, cached_input={k: cached[k] - sum(t[k] for t in theirs) for k in none},
                models={m: dict(sessions=n) for m, n in models.items() if n})


def uses(log, transcripts, queued, home, odd, guard=True):
    """address -> delivered, judged, used, sessions_used over the whole log: the gate's injections and the delivered
    picks. Without `guard`, a queued prompt's recall line takes the nearest turn."""
    picks = {(e.get("prompt_id"), e.get("memory")): e for e in log if e.get("event") == "pick"}
    count = defaultdict(lambda: dict(delivered=0, judged=0, used=0, sessions=set()))
    for e in log:
        turns = transcripts.get(e.get("session"), [])
        given = given_of(e)
        if e.get("event") == "recall":
            turn = None
            if given:
                turn = harness.turn_of(e, turns, queued=queued.get(e.get("session"), []) if guard else [])
                if turn and harness.fnv(turn["ask"]) != e.get("prompt_hash"):
                    odd["recall lines matched to a turn by time, not by prompt hash"] += 1
            listed = {a: e["identifiers"].get(a, []) for a in given} if "identifiers" in e else {}
        elif e.get("event") == "deliver" and e.get("memory"):
            same = [t for t in turns if e.get("prompt_id") and t["prompt_id"] == e["prompt_id"]]
            odd["delivered picks whose prompt id opens more than one turn"] += len(same) > 1
            # the pick reaches Claude inside the prompt's turns, so each of them can show the use
            turn = dict(ask=same[0]["ask"], messages=[m for t in same for m in t["messages"]],
                        said=[s for t in same for s in t["said"]]) if same else None
            listed = {e["memory"]: picks.get((e.get("prompt_id"), e["memory"]), {}).get("identifiers")}
        else:
            continue
        for address in given:
            c = count[address]
            c["delivered"] += 1
            if not (turn and turn["messages"]):
                continue
            used = was_used(turn, address, logged_idents(listed.get(address), address, home) or [])
            c["judged"] += used is not None
            if used:
                c["used"] += 1
                c["sessions"].add(e.get("session"))
    return {a: dict(delivered=c["delivered"], judged=c["judged"], used=c["used"], sessions_used=len(c["sessions"]))
            for a, c in count.items()}


def differs(mine, theirs, count):
    """A count off by more than 1, or a share or token sum off by more than 1%."""
    if count:
        return abs(mine - theirs) > 1
    return abs(mine - theirs) > 0.01 * max(abs(mine), abs(theirs))


CAUSES = (
    ("the binary gives a queued prompt's recall line the nearest turn, which the harness does not", dict(guard=False)),
)


def cause_of(address, theirs, variants):
    return next((why for why, counts in variants if counts.get(address) == theirs), "unexplained")


def compare(rows, uses_lines, mine_days, mine_uses, variants, sample, seed):
    """(table, rows over the limit, every uses.jsonl difference with its cause); a row is (where, field, binary, check)."""
    table = []
    pct = lambda read, total: 100 * read / total if total else 0.0
    for day, m in mine_days.items():
        row = claude_of(rows.get(day, {}))
        c = row.get("cached_input") or dict(read=0, total=0)
        table.append((day, "cache_read tokens", c["read"], m["read"], False))
        table.append((day, "all input tokens", c["total"], m["total"], False))
        table.append((day, "cached input share %", round(pct(c["read"], c["total"]), 3),
                      round(pct(m["read"], m["total"]), 3), False))
        theirs = row.get("models") or {}
        for model in sorted(set(theirs) | set(m["models"])):
            table.append((day, "sessions of " + model, theirs.get(model, {}).get("sessions", 0),
                          m["models"].get(model, 0), True))
    addresses = sorted(uses_lines)
    sampled = random.Random(seed).sample(addresses, min(sample, len(addresses)))
    every, over = [], [t for t in table if differs(t[3], t[2], t[4])]
    for address in sampled:
        for field in ("delivered", "sessions_used"):
            table.append((address, field, uses_lines[address][field], mine_uses.get(address, {}).get(field, 0), True))
    for address in sorted(set(uses_lines) | set(mine_uses)):
        a, b = ({k: u.get(address, {}).get(k, 0) for k in ("delivered", "judged", "used", "sessions_used")}
                for u in (uses_lines, mine_uses))
        for field in a:
            if a[field] != b[field]:
                every.append((address, field, a[field], b[field], cause_of(address, a, variants)))
                if differs(b[field], a[field], True):
                    over.append((address, field, a[field], b[field], True))
    return [t[:4] for t in table], [t[:4] for t in over], every


def run(home, projects, days=3, sample=10, seed=0):
    rows = {r["day"]: r for r in jsonl(os.path.join(home, "stats", "daily.jsonl"))}
    until = max(r["written_at"] for r in rows.values())
    others = []
    log = [e for e in harness.live_log(home, others)[0] if e.get("at") and e["at"] <= until]
    others = [e for e in others if e.get("at") and e["at"] <= until]
    complete = [d for d in sorted(rows) if d < day_of(until)][-days:]
    paths = defaultdict(list)
    for path in sorted(glob.glob(os.path.join(projects, "*", "*.jsonl"))):
        paths[os.path.basename(path)[:-6]].append(path)
    odd, transcripts, queued = Counter(), {}, {}
    for sid in {e.get("session") for e in log} & set(paths):
        odd["sessions with a transcript in two project folders"] += len(paths[sid]) > 1
        lines = jsonl(paths[sid][-1])
        transcripts[sid], queued[sid] = turns_of(lines, until, odd), queued_of(lines)
    uses_lines = {u["address"]: {k: u.get(k, 0) for k in ("delivered", "judged", "used", "sessions_used")}
                  for u in jsonl(os.path.join(home, "uses.jsonl"))}
    mine_days = shares(log, transcripts, complete)
    mine = uses(log, transcripts, queued, home, odd)
    variants = [(why, uses(log, transcripts, queued, home, Counter(), **rule)) for why, rule in CAUSES]
    got = {a for e in others for a in given_of(e)} & (set(uses_lines) | set(mine))
    for counts in (uses_lines, mine, *(v for _, v in variants)):
        for address in got:
            counts.pop(address, None)
    left_out = dict(sessions=len({e["session"] for e in others if e.get("session")}), lines=len(others),
                    memories=len(got))
    table, over, every = compare(rows, uses_lines, mine_days, mine, variants, sample, seed)
    return dict(until=until, days=complete, per_day=mine_days, table=table, over=over,
                uses_differences=every, addresses=len(uses_lines), odd=dict(odd), left_out=left_out)


def render(r, seed):
    grid = lambda head, rows: ["| " + " | ".join(head) + " |", "|" + "---|" * len(head)] + [
        "| " + " | ".join(map(str, row)) + " |" for row in rows]
    head = ("day or address", "field", "binary", "check")
    out = ["# Stats check", "", "Days %s. Log and transcripts cut at %s. Sample seed %s." % (
        ", ".join(r["days"]), datetime.fromtimestamp(r["until"] / 1000).isoformat(timespec="seconds"), seed), ""]
    if r["left_out"]["lines"]:
        out += ["Left out %(sessions)d Codex and OpenCode sessions (%(lines)d log lines), and %(memories)d memories "
                "that they got from the uses check." % r["left_out"], ""]
    out += grid(head, r["table"])
    out += ["", "## Over the limit, over every day and address (count off by more than 1, else more than 1%%): %d"
            % len(r["over"]), ""]
    out += grid(head, r["over"])
    out += ["", "## Every difference over all %d addresses of uses.jsonl: %d" % (r["addresses"], len(r["uses_differences"])), ""]
    out += grid(("address", "field", "binary", "check", "cause"), r["uses_differences"])
    out += ["", "## Cases the definitions do not clearly cover", ""]
    out += ["- %s: %s" % kv for kv in sorted(r["odd"].items())]
    out += ["- %s: repeated message ids %s, sessions without a transcript %d" % (
        d, m["repeats"], m["sessions_without_transcript"]) for d, m in r["per_day"].items()]
    return "\n".join(out) + "\n"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--home", required=True, help="the copy of the home that `monot stats --job` ran on")
    p.add_argument("--projects", default=harness.PROJECTS)
    p.add_argument("--out", default=os.path.expanduser("~/.monot/eval/stats-check"))
    p.add_argument("--days", type=int, default=3)
    p.add_argument("--sample", type=int, default=10)
    p.add_argument("--seed", type=int, default=0)
    a = p.parse_args()
    text = render(run(a.home, a.projects, a.days, a.sample, a.seed), a.seed)
    os.makedirs(a.out, exist_ok=True)
    with open(os.path.join(a.out, "report.md"), "w") as fh:
        fh.write(text)
    print(text)


if __name__ == "__main__":
    main()

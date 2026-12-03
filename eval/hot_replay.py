#!/usr/bin/env python3
"""Hot cache replay (0.17.0): would the session-start hot cache hand sessions memories they then use, at least as often
as the gate's injections get used? Read-only over the live home, the log and the transcripts.

    python3 eval/hot_replay.py [--jev N] [--seed S]

For each session in the log, the hot set it would have got: up to 3 memories of its scopes that the used signal said
yes to in 3 or more sessions on local days before the session's day, ranked by sessions_used then last_used, without
rotted pointers, expired facts, flagged memories and handoff records, in a 1,500-character block. Each hot delivery is
checked against every answered turn of the session with the used signal of src/stats.rs. The report goes to
~/.monot/eval/hot-cache/report.md; Jev labels a seeded sample through judge.py.
"""
import json
import os
import random
import re
import statistics
import sys
from collections import Counter, defaultdict
from datetime import datetime, timezone

import harness
import judge

HOME_DIR = os.environ.get("MONOT_HOME") or os.path.expanduser("~/.monot")
OUT = os.path.join(HOME_DIR, "eval", "hot-cache")
# src/index.rs on the 0.17.0 branch: HOT_FRAME, HOT_CHARS, HOT_SESSIONS, MAX_LINES, LINE_TEXT.
HOT_FRAME = ("Memories that Claude used in the most earlier sessions (Monot). They reflect what was true when written. "
             "Full text: mcp__plugin_monot_monot__recall with the address.")
HOT_CHARS = 1500
HOT_SESSIONS = 3
MAX_LINES = 3
LINE_TEXT = 200
FLAG_MS = 14 * 24 * 3600 * 1000
URL = re.compile(r"https?://\S+")
JEV_YES = 0.7
JEV_QUESTION = ("A coding assistant starts a new session with `memory` already in context, and `prompt` is the user's "
                "first real prompt. Given this session's first real prompt and this memory, would the memory help at "
                "session start?")


def local_day(ms):
    return datetime.fromtimestamp(ms / 1000).date().isoformat()


def ms(dt):
    return dt.timestamp() * 1000


def read_log(home=HOME_DIR):
    """Every log line with an `at`, oldest file first (monot.jsonl and any rotated copy beside it)."""
    folder = os.path.join(home, "log")
    names = sorted((n for n in os.listdir(folder) if n.startswith("monot.jsonl")), key=lambda n: (n != "monot.jsonl", n),
                   reverse=True)
    out = []
    for n in names:
        with open(os.path.join(folder, n), encoding="utf-8", errors="replace") as fh:
            for line in fh:
                try:
                    e = json.loads(line)
                except ValueError:
                    continue
                if isinstance(e, dict) and isinstance(e.get("at"), int):
                    out.append(e)
    return sorted(out, key=lambda e: e["at"])


def answered(t):
    return bool(t["groups"])


def used(t, ids, address):
    """src/stats.rs `used`: the turn's assistant text or tool inputs name the memory's file name as a whole word, or
    hold an identifier of the line that the turn's prompt does not hold."""
    asked = set(harness.IDENT.findall(t["ask"]))
    texts = [x for g in t["groups"] for x in g["text"]]
    inputs = [json.dumps(i, separators=(",", ":"), ensure_ascii=False, sort_keys=True) for _, i in t["tools"]]
    after = "\n".join(texts) + "\n" + "\n".join(inputs)
    stem = address.rsplit("/", 1)[-1]
    named = bool(stem) and re.search(r"(?<![A-Za-z0-9_-])%s(?![A-Za-z0-9_-])" % re.escape(stem), after)
    return bool(named) or any(i not in asked and i in after for i in ids)


def gate_injections(e):
    cands = {c.get("address") for c in e.get("candidates") or [] if isinstance(c, dict)}
    return [a for a in e.get("injected") or [] if isinstance(a, str) and a in cands]


def memory_idents(address, home=HOME_DIR):
    path = harness.address_path(address, home)
    return harness.line_idents(path) if os.path.exists(path) else None


def injection_verdicts(turns, e, home=HOME_DIR):
    """src/stats.rs `injections_used`: (turn, [(address, yes/no/None)]), or None without an answered turn."""
    t = harness.turn_of(e, turns)
    if not t or not answered(t):
        return None
    out = []
    for a in gate_injections(e):
        ids = (e["identifiers"].get(a) or []) if isinstance(e.get("identifiers"), dict) else memory_idents(a, home)
        out.append((a, None if ids is None else used(t, ids, a)))
    return t, out


def pick_verdict(turns, e, picks, home=HOME_DIR):
    """src/stats.rs `pick_used`: the delivered pick's turn by prompt id, its identifiers from its pick line."""
    pid, memory = e.get("prompt_id") or "", e.get("memory") or ""
    t = next((t for t in turns if pid and t.get("prompt_id") == pid), None)
    if not t or not answered(t):
        return None
    p = picks.get((pid, memory))
    ids = p["identifiers"] if p and isinstance(p.get("identifiers"), list) else memory_idents(memory, home)
    return None if ids is None else (t, used(t, ids, memory))


def cumulative(uses_by_day, day):
    """Each memory's (sessions_used, last_used) from days strictly before `day`."""
    sessions, last = defaultdict(set), {}
    for d, counts in uses_by_day.items():
        if d >= day:
            continue
        for address, c in counts.items():
            if c["sessions"]:
                sessions[address] |= c["sessions"]
                last[address] = max(last.get(address, ""), d)
    return {a: (len(s), last[a]) for a, s in sessions.items()}


def ranked(cum):
    """src/index.rs `hot`: sessions_used >= HOT_SESSIONS, most sessions first, then the latest yes, then the address."""
    hot = [(a, n, last) for a, (n, last) in cum.items() if n >= HOT_SESSIONS]
    hot.sort(key=lambda x: x[0])
    hot.sort(key=lambda x: (x[1], x[2]), reverse=True)
    return hot


def squash(s):
    return " ".join(s.split())


def cut(s, n):
    return s if len(s) <= n else s[:n - 1] + "…"


def line(c, room):
    """src/index.rs `line`: the prefix, then the body when it fits, else the description and the identifiers it lacks."""
    prefix = "- %s %s %s: " % (c["kind"], c["date"], c["address"])
    body = squash(c["body"])
    if len(body) <= max(LINE_TEXT, room - len(prefix)):
        text = body
    elif not c["description"].strip():
        text = cut(body, LINE_TEXT)
    else:
        desc, extra = cut(squash(c["description"]), LINE_TEXT), []
        # shortcut: harness IDENT stands in for src/index.rs `idents`; it moves only the "(also names: …)" mark.
        for i in harness.IDENT.findall(URL.sub(" ", c["body"])):
            if i in c["description"] or i in extra:
                continue
            if len(desc) + sum(len(e) + 2 for e in extra) + len(i) + 3 > LINE_TEXT:
                break
            extra.append(i)
        text = "%s (also names: %s)" % (desc, ", ".join(extra)) if extra else desc
    return prefix + text


def fit(cands, chars=len(HOT_FRAME), max_chars=HOT_CHARS):
    """src/index.rs `fit`: short lines while they fit, then each, best first, its whole memory if that fits."""
    lines = []
    for c in cands[:MAX_LINES]:
        short = line(c, 0)
        if chars + len(short) + 1 > max_chars:
            break
        chars += len(short) + 1
        lines.append([c, short])
    for pair in lines:
        whole = line(pair[0], max_chars - chars + len(pair[1]))
        chars += len(whole) - len(pair[1])
        pair[1] = whole
    return [(c, l) for c, l in lines]


def block_chars(lines):
    return len(HOT_FRAME + "\n" + "\n".join(l for _, l in lines)) if lines else 0


def outcome(use_turns, given_turn):
    """A hot delivery's class from the indexes of the turns that used it and of the first turn the gate injected it or a
    pick delivered it (None when neither did): hit, overlap_hit, overlap, or miss."""
    if given_turn is None:
        return "hit" if use_turns else "miss"
    return "hit" if any(i < given_turn for i in use_turns) else "overlap_hit" if use_turns else "overlap"


def front_of(text):
    m = {}
    if text.startswith("---\n") and "\n---" in text[4:]:
        front, body = text[4:].split("\n---", 1)
        for raw in front.splitlines():
            k, sep, v = raw.partition(":")
            if sep:
                m[k.strip()] = v.strip().strip("\"'")
        return m, body.strip()
    return m, text.strip()


def candidate(address, path, at, builtin):
    """The memory as the index held it at `at`: None when it did not exist yet. A Monot fact takes its text at `at`."""
    if builtin:
        if harness.born(path) >= at:
            return None
        version = path
    else:
        version = harness.fact_at(path, at)
        d = harness.fact_date(version)
        if not d or d >= at:
            return None
    with open(version, encoding="utf-8", errors="replace") as fh:
        m, body = front_of(fh.read())
    if builtin:
        date = datetime.fromtimestamp(os.stat(version).st_mtime, timezone.utc).date().isoformat()
    else:
        date = next((s.split()[1][:10] for s in (m.get("updated", ""), m.get("source", "")) if len(s.split()) > 1), "")
    return dict(address=address, path=version, kind=m.get("type") or "memory", date=date, body=body,
                description=m.get("description", ""), expires=m.get("expires", ""))


def rotted(body, folder):
    """src/index.rs `rotted`, paths only: a cited path that does not exist today."""
    for raw in harness.PATH.findall(URL.sub(" ", body)):
        p = harness.norm_path(raw, folder or "")
        if not p:
            continue
        full = (os.path.join(harness.HOME, p[2:]) if p.startswith("~/") else p if p.startswith("/")
                else os.path.join(folder, p) if folder else None)
        if full and not os.path.exists(full):
            return True
    return False


def main_of(cwd, identity):
    gd = harness.git_dirs(cwd)[1] if cwd and os.path.isdir(cwd) else None
    if gd:
        return os.path.dirname(gd)
    gone = re.search(r"/orca/workspaces/([^/]+)/", (cwd or "") + "/")
    code = os.path.join(harness.HOME, "Code", gone.group(1)) if gone else None
    return code if code and identity and harness.identity(code)[1] == identity else None


def transcripts():
    out = {}
    for d in sorted(os.listdir(harness.PROJECTS)):
        folder = os.path.join(harness.PROJECTS, d)
        for n in os.listdir(folder) if os.path.isdir(folder) else []:
            if n.endswith(".jsonl"):
                out[n[:-6]] = os.path.join(folder, n)
    return out


def replay(home=HOME_DIR):
    log = read_log(home)
    files = transcripts()
    picks = {(e.get("prompt_id") or "", e.get("memory") or ""): e for e in log if e.get("event") == "pick"}
    by_sid = defaultdict(list)
    for e in log:
        if e.get("session"):
            by_sid[e["session"]].append(e)
    scans = {}

    def scan(sid):
        if sid not in scans:
            scans[sid] = harness.scan(files[sid]) if sid in files else None
        return scans[sid]

    uses = defaultdict(lambda: defaultdict(lambda: dict(delivered=0, used=0, sessions=set())))
    bar = dict(injections=Counter(), picks=Counter())
    bar_days = defaultdict(Counter)
    given = defaultdict(dict)
    for sid, lines in by_sid.items():
        s = scan(sid)
        turns = s["turns"] if s else []
        for e in lines:
            if e.get("event") == "recall":
                memories = gate_injections(e)
            elif e.get("event") == "deliver" and e.get("memory"):
                memories = [e["memory"]]
            else:
                continue
            day = local_day(e["at"])
            for a in memories:
                uses[day][a]["delivered"] += 1
            kind = "injections" if e["event"] == "recall" else "picks"
            bar[kind]["delivered"] += len(memories)
            if e["event"] == "recall":
                got = injection_verdicts(turns, e, home) if s else None
                t, verdicts = got if got else (None, [])
            else:
                got = pick_verdict(turns, e, picks, home) if s else None
                t, verdicts = (got[0], [(e["memory"], got[1])]) if got else (None, [])
            ti = turns.index(t) if t is not None else None
            for a in memories:
                at = given[sid].get(a)
                if ti is not None and (at is None or at[0] is None or ti < at[0]):
                    given[sid][a] = (ti, e["at"])
                elif ti is None and at is None:
                    given[sid][a] = (None, e["at"])
            for a, v in verdicts:
                if v is None:
                    continue
                bar[kind]["judged"] += 1
                bar_days[day][kind + "_judged"] += 1
                if v:
                    bar[kind]["yes"] += 1
                    bar_days[day][kind + "_yes"] += 1
                    uses[day][a]["used"] += 1
                    uses[day][a]["sessions"].add(sid)

    starts = []
    for sid, lines in by_sid.items():
        if not any(e.get("event") in ("recall", "skipped") for e in lines):
            continue
        s = scan(sid)
        start = s["first"] if s and s["first"] else datetime.fromtimestamp(lines[0]["at"] / 1000, timezone.utc)
        starts.append((start, sid))
    starts.sort()

    deliveries, sessions, drops = [], [], Counter()
    scope_cache = {}
    for start, sid in starts:
        s = scan(sid)
        cwd = s["cwd"] if s else None
        if cwd not in scope_cache:
            root, identity = harness.identity(cwd) if cwd else (None, None)
            main = main_of(cwd, identity) if identity else None
            prefixes = ([identity + "/"] if identity else []) + (["builtin/%s/" % harness.slug(main)] if main else [])
            folder = root if root and os.path.isdir(root) else main
            scope_cache[cwd] = (prefixes + ["global/"], folder)
        prefixes, folder = scope_cache[cwd]
        day = local_day(ms(start))
        cands = []
        for address, n, last in ranked(cumulative(uses, day)):
            if not any(address.startswith(p) and "/" not in address[len(p):] for p in prefixes):
                continue
            builtin = address.startswith("builtin/")
            path = harness.address_path(address, home)
            if not os.path.exists(path):
                drops["file gone today"] += 1
                continue
            c = candidate(address, path, start, builtin)
            if c is None:
                drops["not written yet"] += 1
                continue
            if c["expires"] and c["expires"] <= day:
                drops["expired"] += 1
                continue
            if c["kind"] == "pointer" and rotted(c["body"], folder):
                drops["rot"] += 1
                continue
            c.update(sessions_used=n, last_used=last)
            cands.append(c)
        lines = fit(cands)
        turns = [t for t in (s["turns"] if s else []) if answered(t)]
        all_turns = s["turns"] if s else []
        sessions.append(dict(session=sid, day=day, transcript=bool(s), answered=len(turns), hot=len(lines),
                             chars=block_chars(lines)))
        for c, text in lines:
            prefix_len = len("- %s %s %s: " % (c["kind"], c["date"], c["address"]))
            ids = list(dict.fromkeys(harness.IDENT.findall(text[prefix_len:])))
            use_turns = [all_turns.index(t) for t in turns if used(t, ids, c["address"])]
            g = given[sid].get(c["address"])
            gi = g[0] if g and g[0] is not None else (
                next((i for i, t in enumerate(all_turns) if ms(t["start"]) >= g[1] - 15000), len(all_turns)) if g else None)
            deliveries.append(dict(session=sid, day=day, address=c["address"], path=c["path"], sessions_used=c["sessions_used"],
                                   chars=len(text), judged=bool(turns), outcome=outcome(use_turns, gi)))
    return dict(log=log, sessions=sessions, deliveries=deliveries, drops=drops, bar=bar, bar_days=bar_days, scans=scans)


def share(k, n):
    return "%d/%d (%s)" % (k, n, "%.1f%%" % (100 * k / n) if n else "-")


def check_bar(bar_days, home=HOME_DIR):
    """Days where this port's injection and pick counts differ from the binary's daily.jsonl."""
    path = os.path.join(home, "stats", "daily.jsonl")
    rows = [json.loads(l) for l in open(path)] if os.path.exists(path) else []
    off = []
    for r in rows:
        mine = bar_days.get(r["day"], Counter())
        theirs = (r.get("used_signal", {}).get("yes", 0), r.get("used_signal", {}).get("judged", 0),
                  r.get("picks_used", {}).get("yes", 0), r.get("picks_used", {}).get("judged", 0))
        ours = (mine["injections_yes"], mine["injections_judged"], mine["picks_yes"], mine["picks_judged"])
        if theirs != ours:
            off.append((r["day"], theirs, ours))
    return len(rows), off


def jev_sample(r, n, seed):
    pool = [d for d in r["deliveries"] if d["judged"]]
    sample = random.Random(seed).sample(pool, min(n, len(pool)))
    rows = []
    for d in sample:
        s = r["scans"][d["session"]]
        first = next((t["ask"] for t in s["turns"] if t["real"]), "")
        got = judge.ask(dict(prompt=first[:judge.MEMORY_CHARS], memory=harness.memory_text(d["path"])[:judge.BODY_CHARS]),
                        dict(help=dict(type="noul", instructions=JEV_QUESTION)))
        p = got.get("help", {}).get("noul", 0.0)
        rows.append(dict(session=d["session"], address=d["address"], outcome=d["outcome"], p_yes=p, yes=p >= JEV_YES))
    return rows


def report(r, jev, now):
    S, D = r["sessions"], r["deliveries"]
    hot_sessions = [s for s in S if s["hot"]]
    judged = [d for d in D if d["judged"]]
    oc = Counter(d["outcome"] for d in judged)
    overlap = oc["overlap"] + oc["overlap_hit"]
    chars = [s["chars"] for s in hot_sessions]
    inj, pk = r["bar"]["injections"], r["bar"]["picks"]
    inj_share = inj["yes"] / inj["judged"] if inj["judged"] else 0
    hit = oc["hit"] / len(judged) if judged else 0
    med = statistics.median(chars) if chars else 0
    passed = hit >= inj_share and med <= HOT_CHARS
    days = sorted({s["day"] for s in S})
    rows_n, off = check_bar(r["bar_days"])
    out = ["# Hot cache replay", "",
           "Written %s by eval/hot_replay.py. Window: local days %s to %s (the whole log)." % (now, days[0], days[-1]), "",
           "## Numbers", "",
           "| Measure | Value |", "|---|---|",
           "| Sessions in the window (a recall or skipped line) | %d |" % len(S),
           "| Sessions with a transcript | %d |" % sum(s["transcript"] for s in S),
           "| Sessions with a non-empty hot set | %d |" % len(hot_sessions),
           "| Hot deliveries | %d (%d with an answered turn to judge) |" % (len(D), len(judged)),
           "| Hot hit rate: used before any injection or pick of it in the session | %s |" % share(oc["hit"], len(judged)),
           "| Overlap: injected or picked in the session anyway | %s |" % share(overlap, len(judged)),
           "| Overlap and used after the injection or pick | %s |" % share(oc["overlap_hit"], len(judged)),
           "| Neither used nor injected or picked | %s |" % share(oc["miss"], len(judged)),
           "| Characters added per session with a hot set: median / p95 / max | %d / %d / %d |" % (
               med, harness.pct(chars, 0.95), max(chars or [0])),
           "| Bar: used-signal share of the gate's injections | %s of %d injected |" % (share(inj["yes"], inj["judged"]), inj["delivered"]),
           "| Used-signal share of delivered picks | %s of %d delivered |" % (share(pk["yes"], pk["judged"]), pk["delivered"]),
           "| Injections and picks together | %s |" % share(inj["yes"] + pk["yes"], inj["judged"] + pk["judged"]),
           "",
           "**Pass bar** (hot hit rate >= the injection share, and median added characters <= %d): %s." % (
               HOT_CHARS, "PASS" if passed else "FAIL"),
           "",
           "Port check against stats/daily.jsonl: %d of %d rows match on injection and pick yes/judged; the %d that "
           "differ run up to %s, rows an older binary froze under an older used-signal rule." % (
               rows_n - len(off), rows_n, len(off), off[-1][0] if off else "-")]
    out += ["- %s: daily.jsonl %s, this port %s (injection yes, judged, pick yes, judged)" % o for o in off]
    out += ["", "Candidates dropped before the fit: %s." % (", ".join("%s %d" % kv for kv in r["drops"].most_common()) or "none"),
            "", "## Most often in hot sets", "", "| Address | Hot deliveries | Hits | Hit rate |", "|---|---|---|---|"]
    top = Counter(d["address"] for d in judged)
    for a, n in top.most_common(10):
        h = sum(1 for d in judged if d["address"] == a and d["outcome"] == "hit")
        out.append("| %s | %d | %d | %.0f%% |" % (a, n, h, 100 * h / n))
    builtin = [d for d in judged if d["address"].startswith("builtin/")]
    out += ["", "Hit rate of built-in memories: %s; of Monot facts: %s." % (
        share(sum(d["outcome"] == "hit" for d in builtin), len(builtin)),
        share(sum(d["outcome"] == "hit" for d in judged if not d["address"].startswith("builtin/")), len(judged) - len(builtin)))]
    if jev:
        out += ["", "## Jev sample", "",
                "Jev answered for %d hot deliveries drawn at random: \"%s\" Yes (p >= %.1f): %d of %d; at p >= 0.5: %d. "
                "Jev's labels are a second signal only." % (len(jev), JEV_QUESTION, JEV_YES, sum(j["yes"] for j in jev), len(jev),
                                                            sum(j["p_yes"] >= 0.5 for j in jev)),
                "", "| Address | Replay outcome | Jev p(yes) |", "|---|---|---|"]
        out += ["| %s | %s | %.2f |" % (j["address"], j["outcome"], j["p_yes"]) for j in jev]
    out += ["", "## Limits", "",
            "- The hot check reads every answered turn of the session; the bar reads only the turn that got the injection, "
            "which favours the hot cache.",
            "- An identifier of the hot line, such as a path, can show up in a turn because the work touches it, without "
            "the memory being read. A built-in memory can be read by Claude Code's own memory.",
            "- Rot is checked against today's files and by paths only; flags come from the log, which has no flag call.",
            "- Hot deliveries after compact and clear inside one session id are not simulated.",
            "- The median added characters stays at or under %d by construction of the fit." % HOT_CHARS]
    return "\n".join(out) + "\n", passed


def main(argv):
    n, seed = 20, 17
    if "--jev" in argv:
        n = int(argv[argv.index("--jev") + 1])
    if "--seed" in argv:
        seed = int(argv[argv.index("--seed") + 1])
    r = replay()
    jev = jev_sample(r, n, seed) if n else []
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    text, passed = report(r, jev, now)
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, "report.md"), "w") as fh:
        fh.write(text)
    with open(os.path.join(OUT, "deliveries.jsonl"), "w") as fh:
        fh.writelines(json.dumps({k: v for k, v in d.items() if k != "path"}) + "\n" for d in r["deliveries"])
    with open(os.path.join(OUT, "jev.jsonl"), "w") as fh:
        fh.writelines(json.dumps(dict(j, at=now)) + "\n" for j in jev)
    print(text)
    print(os.path.join(OUT, "report.md"))


if __name__ == "__main__":
    main(sys.argv[1:])

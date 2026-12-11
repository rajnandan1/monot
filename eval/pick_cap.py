#!/usr/bin/env python3
"""Pick cap measurement: would a higher pick_cap bring right memories? Writes only under ~/.monot/eval/pick-cap/.

    python3 eval/pick_cap.py counts                 # step 1: per-session calls and capped prompts, from the log alone
    python3 eval/pick_cap.py sample                 # cases.jsonl: 40 capped, 5 sanity, 40 baseline prompts
    python3 eval/pick_cap.py replay [--jobs N]      # each capped and sanity case through the installed pick job
    python3 eval/pick_cap.py sheet                  # blind.jsonl: the items to label by hand, group hidden
    python3 eval/pick_cap.py jev                    # Jev labels through judge.py
    python3 eval/pick_cap.py report                 # report.md (hand labels in hand.jsonl: {"item", "label"})

A replay runs `monot pick --job` in a scratch world built the way harness.replay_cases builds one: a stand-in
folder for the repo, a scratch HOME and MONOT_HOME holding the memories as they stood at the prompt
(harness.memories_at), the session ledger rebuilt from the log up to the prompt, and the transcript cut before the prompt.
"""
import glob
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import time
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone

import harness

ORHOME = os.path.dirname(harness.EVAL)
OUT = os.path.join(harness.EVAL, "pick-cap")
LOG = os.path.join(ORHOME, "log", "monot.jsonl")
BINARY = shutil.which("monot") or os.path.expanduser("~/.local/bin/monot")
DAY_MS = 86400 * 1000
CAPS = (15, 20, 30, None)
NO_CALL = ("cap", "running", "too_big")
# The prompt hook logs the cap line before the same prompt's recall line (src/main.rs), so that line is up to 5 s later.
RECALL_MS = 5000


def made_call(e):
    """A pick line whose job counted a call in the session state: it got past the too_big and cap checks."""
    return e.get("skip") not in NO_CALL and (e.get("skip") != "error" or e.get("tokens_in", 0) > 0)


def windows(events):
    """Each session's pick windows, split where the ledger and the pick count reset (compact): the calls made, the
    capped prompts, and the calls made when the first cap line came, which is the cap that window ran under."""
    out, cur = [], {}
    for e in sorted(events, key=lambda e: e.get("at", 0)):
        sid = e.get("session")
        if e.get("event") == "ledger_cleared" and sid in cur:
            out.append(cur.pop(sid))
        if e.get("event") != "pick":
            continue
        w = cur.setdefault(sid, dict(session=sid, calls=0, capped=[], cap=None, start=e["at"]))
        if e.get("skip") == "cap":
            w["capped"].append(e["at"])
            w["cap"] = w["cap"] if w["cap"] is not None else w["calls"]
        elif made_call(e):
            w["calls"] += 1
    return out + list(cur.values())


def let_through(ws, n, since=0):
    """Capped prompts since `since` that a cap of n (None: no cap) lets through, one call each and the earliest first,
    and calls a lower cap takes away from windows that started since then."""
    gained = sum(sum(1 for at in w["capped"][:None if n is None else max(0, n - w["calls"])] if at >= since) for w in ws)
    lost = 0 if n is None else sum(max(0, w["calls"] - n) for w in ws if w["start"] >= since)
    return gained, lost


def pct(values, q):
    v = sorted(values)
    return v[min(len(v) - 1, int(q * len(v)))] if v else None


def counts(events, now_ms, days):
    since = now_ms - days * DAY_MS
    ev = [e for e in events if e.get("at", 0) >= since]
    picks = [e for e in ev if e.get("event") == "pick"]
    jobs = [e for e in picks if e.get("skip") not in ("cap", "running")]
    called = [e for e in picks if made_call(e) and e.get("tokens_in", 0) > 0]
    ws = windows([e for e in events if e.get("at", 0) < now_ms])
    capped_ws = [dict(w, capped=sum(1 for at in w["capped"] if at >= since)) for w in ws if w["capped"]]
    capped_ws = [w for w in capped_ws if w["capped"]]
    return dict(
        days=days, pick_lines=len(picks), capped=sum(1 for e in picks if e.get("skip") == "cap"),
        sessions=len({e["session"] for e in picks}), windows=sum(1 for w in ws if w["start"] >= since),
        capped_windows=len(capped_ws),
        caps_seen=sorted({w["cap"] for w in capped_ws}),
        capped_per_capped_window=dict(median=pct([w["capped"] for w in capped_ws], 0.5),
                                      p90=pct([w["capped"] for w in capped_ws], 0.9),
                                      max=max([w["capped"] for w in capped_ws], default=0)),
        let_through={str(n): let_through(ws, n, since) for n in CAPS},
        jobs=len(jobs), chose=sum(1 for e in jobs if e.get("memory")),
        published=sum(1 for e in jobs if e.get("memory") and e.get("skip") is None),
        delivered=sum(1 for e in ev if e.get("event") == "deliver"),
        tokens_in=dict(mean=round(statistics.mean([e["tokens_in"] for e in called]), 0) if called else None,
                       p50=pct([e["tokens_in"] for e in called], 0.5), p90=pct([e["tokens_in"] for e in called], 0.9)),
        tokens_out=dict(mean=round(statistics.mean([e["tokens_out"] for e in called]), 1) if called else None,
                        p50=pct([e["tokens_out"] for e in called], 0.5)),
        seconds=dict(p50=(pct([e["ms"] for e in called if "ms" in e], 0.5) or 0) / 1000,
                     p90=(pct([e["ms"] for e in called if "ms" in e], 0.9) or 0) / 1000),
        cost=round(sum(e.get("cost", 0) for e in called), 4), called=len(called))


def ledger_at(events, sid, at_ms):
    """The session ledger at a prompt: what the log shows pushed, injected, delivered or hot-listed in the session up to
    the prompt's pick line and its recall line, after the last reset before it."""
    ledger = []
    cut = lambda e: e.get("at", 0) <= at_ms or (e.get("event") == "recall" and e.get("at", 0) <= at_ms + RECALL_MS)
    for e in sorted((e for e in events if e.get("session") == sid and cut(e)), key=lambda e: e["at"]):
        kind = e.get("event")
        if kind == "ledger_cleared":
            ledger = []
        elif kind == "recall":
            ledger += e.get("injected") or []
        elif kind in ("pushed", "deliver", "hot") and (e.get("address") or e.get("memory")):
            ledger.append(e.get("address") or e.get("memory"))
    return list(dict.fromkeys(ledger))


def draw(lines, k, per_session, rng):
    """k lines, at most per_session from one session, round-robin over local days so the draw spreads over them."""
    by_day = defaultdict(list)
    for e in lines:
        by_day[datetime.fromtimestamp(e["at"] / 1000).date()].append(e)
    for day in by_day.values():
        rng.shuffle(day)
    taken, per = [], defaultdict(int)
    while len(taken) < k and any(by_day.values()):
        for day in sorted(by_day):
            while by_day[day]:
                e = by_day[day].pop()
                if per[e["session"]] < per_session:
                    per[e["session"]] += 1
                    taken.append(e)
                    break
            if len(taken) == k:
                break
    return taken


def transcript_line(sid, prompt_id):
    """The transcript path, line number and line of the prompt with this prompt id, or None."""
    for path in glob.glob(os.path.join(harness.PROJECTS, "*", sid + ".jsonl")):
        with open(path, encoding="utf-8", errors="replace") as fh:
            for n, line in enumerate(fh):
                if prompt_id not in line:
                    continue
                try:
                    o = json.loads(line)
                except ValueError:
                    continue
                if o.get("type") == "user" and o.get("promptId") == prompt_id and harness.prompt_of(o) is not None:
                    return path, n, o
    return None


def case_of(e, group):
    found = transcript_line(e["session"], e["prompt_id"])
    if not found:
        return None
    path, n, o = found
    folder = o.get("cwd") or ""
    return dict(id=e["prompt_id"], group=group, session=e["session"], pick_at=e["at"], at=o["timestamp"],
                prompt=harness.prompt_of(o), folder=folder, repo=harness.identity(folder)[1] if folder else None,
                branch=o.get("gitBranch") or "", transcript=path, line=n, live_memory=e.get("memory"))


def sample(events, now_ms, seed=7, days=14, want=None, per_session=3, skip=()):
    since = now_ms - days * DAY_MS
    picks = [e for e in events if e.get("event") == "pick" and e.get("at", 0) >= since and e.get("prompt_id")
             and e["prompt_id"] not in skip]
    delivered = {(e["session"], e["prompt_id"]): e["memory"] for e in events
                 if e.get("event") == "deliver" and e.get("at", 0) >= since}
    rng = random.Random(seed)
    pools = dict(
        capped=[e for e in picks if e.get("skip") == "cap"],
        sanity=[e for e in picks if e.get("skip") is None and e.get("memory")],
        baseline=[dict(e, memory=delivered[(e["session"], e["prompt_id"])]) for e in picks
                  if e.get("skip") is None and (e["session"], e["prompt_id"]) in delivered])
    want = want or dict(capped=40, sanity=5, baseline=40)
    cases = []
    for group, pool in pools.items():
        got, ids = [], set()
        for e in draw(pool, len(pool), per_session, rng) if want.get(group) else []:
            c = case_of(e, group) if e["prompt_id"] not in ids else None
            if c and c["prompt"] and len(got) < want[group]:
                ids.add(c["id"])
                got.append(c)
        cases += got
    return cases


def world(c, tmp, i):
    """A case's scratch world: the stand-in folder, the scratch HOME with the memories at the prompt, the ledger, the
    extract.toml with picks on and no cap, and the cut transcript. Returns (env, input, memories, fix)."""
    folder, home = os.path.join(tmp, "w%d" % i), os.path.join(tmp, "h%d" % i)
    os.makedirs(folder)
    os.makedirs(home)
    at = harness.ts_of(c["at"])
    main = harness.mains_of([c]).get(c["id"]) if c["repo"] else None
    if c["repo"]:
        os.makedirs(os.path.join(folder, ".git", "refs", "heads"))
        with open(os.path.join(folder, ".git", "config"), "w") as fh:
            fh.write('[remote "origin"]\n\turl = https://%s\n' % re.sub(r"^local/", "local.invalid/", c["repo"]))
        harness.checkout(folder, c["branch"])
    tree = c["folder"] if c["repo"] and os.path.isdir(c["folder"]) else main
    if tree and os.path.isdir(tree):
        for entry in os.listdir(tree):
            if entry != ".git":
                os.symlink(os.path.join(tree, entry), os.path.join(folder, entry))
    memories = harness.memories_at(c, main, at, ORHOME)
    for address, src in memories.items():
        dst = os.path.join(home, harness.home_path(address, folder))
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copyfile(src, dst)
        os.utime(dst, (os.stat(src).st_mtime,) * 2)
        if not address.startswith("builtin/"):
            harness.unexpired(dst, at)
    stand_in, real = "builtin/%s/" % harness.slug(folder), "builtin/%s/" % harness.slug(main or "")
    orhome = os.path.join(home, ".monot")
    os.makedirs(os.path.join(orhome, "sessions"))
    ledger = [a.replace(real, stand_in) if main else a for a in c["ledger"]]
    with open(os.path.join(orhome, "sessions", c["session"] + ".json"), "w") as fh:
        json.dump(dict(branch=c["branch"], repo=c["repo"] or "", ledger=ledger, picks=0, source="startup"), fh)
    with open(os.path.join(ORHOME, "extract.toml")) as fh:
        toml = "\n".join(l for l in fh.read().splitlines() if l.partition("=")[0].strip() != "pick_cap")
    harness.pick_home(orhome, toml + "\npick_cap = 1000000")
    transcript = os.path.join(tmp, "t%d.jsonl" % i)
    harness.copy_turns(dict(path=c["transcript"]), dict(copy=transcript, pos=0, done=0), c["line"], [])
    env = harness.plan_env(dict(HOME=home, MONOT_HOME=orhome, CLAUDE_CODE_ENTRYPOINT="cli", CLAUDE_PROJECT_DIR=folder,
                                PATH="/usr/bin:/bin"), toml)
    ask = dict(session_id=c["session"], prompt_id=c["id"], prompt=c["prompt"], cwd=folder, transcript_path=transcript,
               hook_event_name="UserPromptSubmit")
    fix = lambda a: a.replace(stand_in, real) if a and main else a
    return env, ask, memories, fix


def replay_one(c, tmp, i):
    env, ask, memories, fix = world(c, tmp, i)
    began = time.monotonic()
    run = subprocess.run([BINARY, "pick", "--job"], env=env, input=json.dumps(ask).encode(), capture_output=True)
    log = os.path.join(env["MONOT_HOME"], "log", "monot.jsonl")
    lines = [e for e in harness.read(log) if e.get("event") == "pick"] if os.path.exists(log) else []
    line = lines[-1] if lines else dict(skip="error", error=run.stderr.decode()[-300:])
    memory = fix(line.get("memory"))
    return dict(id=c["id"], group=c["group"], memory=memory, skip=line.get("skip"), error=line.get("error"),
                published=memory is not None and line.get("skip") is None, listed=line.get("listed"),
                memories=line.get("memories"), tokens_in=line.get("tokens_in"), tokens_out=line.get("tokens_out"),
                ms=line.get("ms"), wall=round(time.monotonic() - began, 1), live_memory=c["live_memory"],
                path=memories.get(memory) if memory else None)


def replay(cases, jobs):
    tmp = harness.scratch()
    try:
        todo = [c for c in cases if c["group"] in ("capped", "sanity")]
        with ThreadPoolExecutor(jobs) as pool:
            return list(pool.map(lambda ic: replay_one(ic[1], tmp, ic[0]), enumerate(todo)))
    finally:
        shutil.rmtree(tmp)


def context(c):
    """Earlier prompts and the last reply before the prompt, as judge.label_case gets them."""
    s = harness.scan(c["transcript"])
    earlier = [t["ask"] for t in s["turns"] if t["real"] and t["at"] < c["at"]][-2:]
    return earlier, harness.reply_before(s, c["at"])


def items(cases, replays):
    """One item per memory to label: each capped replay that published a memory, and each baseline delivery."""
    by_id = {r["id"]: r for r in replays}
    out = []
    for c in cases:
        if c["group"] == "capped" and by_id.get(c["id"], {}).get("published"):
            out.append(dict(id=c["id"], group="capped", address=by_id[c["id"]]["memory"], path=by_id[c["id"]]["path"]))
        elif c["group"] == "baseline":
            path = harness.address_path(c["live_memory"], ORHOME)
            if not c["live_memory"].startswith("builtin/"):
                path = harness.fact_at(path, harness.ts_of(c["at"]))
            out.append(dict(id=c["id"], group="baseline", address=c["live_memory"], path=path))
    return [x for x in out if x["path"] and os.path.exists(x["path"])]


def rate(rows, label="useful"):
    k = sum(1 for r in rows if r == label)
    return "%d of %d (%.0f%%)" % (k, len(rows), 100 * k / len(rows)) if rows else "0 of 0"


def write(name, rows):
    with open(os.path.join(OUT, name), "w") as fh:
        fh.writelines(json.dumps(r) + "\n" for r in rows)


def opt(argv, name, default):
    return type(default)(argv[argv.index(name) + 1]) if name in argv else default


def main(argv):
    os.makedirs(OUT, exist_ok=True)
    cmd = argv[0] if argv else ""
    tag = opt(argv, "--set", "")
    name = lambda base: base + ("-" + tag if tag else "") + ".jsonl"
    events = harness.read(LOG)
    now_ms = int(time.time() * 1000)
    if cmd == "counts":
        result = {str(d): counts(events, now_ms, d) for d in (1, 14, 30)}
        with open(os.path.join(OUT, "counts.json"), "w") as fh:
            json.dump(result, fh, indent=1)
        print(json.dumps(result, indent=1))
    elif cmd == "sample":
        skip = set()
        for f in glob.glob(os.path.join(OUT, "cases*.jsonl")) if tag else []:
            skip |= {c["id"] for c in harness.read(f)}
        want = dict(capped=opt(argv, "--capped", 40), sanity=opt(argv, "--sanity", 5), baseline=opt(argv, "--baseline", 40))
        cases = sample(events, now_ms, days=opt(argv, "--days", 14), want=want,
                       per_session=opt(argv, "--per-session", 3), skip=skip)
        for c in cases:
            c["ledger"] = ledger_at(events, c["session"], c["pick_at"])
        write(name("cases"), cases)
        print({g: sum(1 for c in cases if c["group"] == g) for g in ("capped", "sanity", "baseline")})
    elif cmd == "replay":
        jobs = int(argv[argv.index("--jobs") + 1]) if "--jobs" in argv else 4
        rows = replay(harness.read(os.path.join(OUT, name("cases"))), jobs)
        write(name("replays"), rows)
        print(json.dumps([{k: r[k] for k in ("group", "skip", "published", "wall")} for r in rows]))
    elif cmd == "sheet":
        cases = {(c["group"], c["id"]): c for c in harness.read(os.path.join(OUT, name("cases")))}
        xs = items(list(cases.values()), harness.read(os.path.join(OUT, name("replays"))))
        random.Random(11).shuffle(xs)
        sheet, key = [], []
        for n, x in enumerate(xs, 1):
            c = cases[(x["group"], x["id"])]
            earlier, reply = context(c)
            item = "%s%02d" % (tag[:1] or "h", n)
            sheet.append(dict(item=item, prompt=c["prompt"], earlier=earlier, last_reply=reply[-1500:],
                              memory=harness.memory_text(x["path"])))
            key.append(dict(x, item=item))
        write(name("blind"), sheet)
        write(name("key"), key)
        print(len(sheet))
    elif cmd == "jev":
        import judge
        sheet = harness.read(os.path.join(OUT, name("blind")))
        rows = []
        for s in sheet:
            got = judge.label_texts(s["prompt"], s["earlier"], {"m1": s["memory"]}, s["last_reply"])["m1"]
            rows.append(dict(item=s["item"], label=got[0], note=got[1]))
        write(name("jev"), rows)
        print(len(rows))
    elif cmd == "report":
        print(json.dumps(summary(OUT, [t for t in opt(argv, "--sets", "").split(",")]), indent=1))
    else:
        sys.exit(__doc__)


def summary(out, tags=("",)):
    """Useful rates by group, by Jev and by hand, and Jev-hand agreement, from the key, jev and hand labels of the sets."""
    rows = lambda base: [r for t in tags for r in harness.read(os.path.join(out, base + ("-" + t if t else "") + ".jsonl"))]
    key = {k["item"]: k for k in rows("key")}
    jev = {r["item"]: r["label"] for r in rows("jev")}
    hand = {r["item"]: r["label"] for r in rows("hand")}
    res = {}
    for g in ("capped", "baseline"):
        ids = [i for i, k in key.items() if k["group"] == g]
        res[g] = dict(n=len(ids), jev=rate([jev.get(i) for i in ids]), hand=rate([hand.get(i) for i in ids]),
                      jev_labels={l: sum(1 for i in ids if jev.get(i) == l) for l in ("useful", "partly", "noise")},
                      hand_labels={l: sum(1 for i in ids if hand.get(i) == l) for l in ("useful", "partly", "noise")})
    both = [i for i in key if i in jev and i in hand]
    res["agreement"] = dict(n=len(both), exact=sum(jev[i] == hand[i] for i in both),
                            useful_or_not=sum((jev[i] == "useful") == (hand[i] == "useful") for i in both))
    return res


if __name__ == "__main__":
    main(sys.argv[1:])

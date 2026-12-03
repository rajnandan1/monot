#!/usr/bin/env python3
"""Hot boost replay (0.17.0): would a gate that lets a below-threshold candidate through on a strong use record raise
misses caught without hurting precision? Read-only over the case sets, the live log and the transcripts.

    python3 eval/hot_boost.py --held-out SET:RUN [--dev SET:RUN ...] [--jev N] [--seed S] [--fresh]

SET is a case set folder under ~/.monot/eval/ and RUN a reference run in its runs/. A case's sessions_used counts the
sessions where the used signal said yes on local days strictly before the case's day (hot_replay.py's way). Arms, gate
only (picks left out): A the reference run; B for each (K, f) one boosted candidate a prompt, the best-scored of those
the gate dropped for score with sessions_used >= K and score >= f x threshold, once a session; C the scope's top hot
memory on every prompt, once a session. Jev labels a seeded sample of C's unlabeled memories on the held-out set. The
report goes to ~/.monot/eval/hot-boost/report.md.
"""
import json
import os
import random
import sys
from collections import defaultdict
from datetime import datetime, timezone

import harness
import hot_replay as h
import judge

OUT = os.path.join(h.HOME_DIR, "eval", "hot-boost")
GRID = ((3, 0.5), (3, 0.75), (5, 0.5), (5, 0.75))
FALLBACK = (3, 0.75)
# hot-cache report.md, 2026-12-03: the used-signal share of the gate's injections.
USED_SHARE = (457, 739)
MAX_LINES = 3


def use_days(home=h.HOME_DIR):
    """{local day: {address: set of sessions}}: the used signal's yeses on gate injections and delivered picks, as the
    first loop of hot_replay.replay counts them."""
    log, files = h.read_log(home), h.transcripts()
    picks = {(e.get("prompt_id") or "", e.get("memory") or ""): e for e in log if e.get("event") == "pick"}
    by_sid = defaultdict(list)
    for e in log:
        if e.get("session"):
            by_sid[e["session"]].append(e)
    days = defaultdict(lambda: defaultdict(set))
    for sid, lines in by_sid.items():
        s = harness.scan(files[sid]) if sid in files else None
        if not s:
            continue
        for e in lines:
            if e.get("event") == "recall":
                got = h.injection_verdicts(s["turns"], e, home)
                verdicts = got[1] if got else []
            elif e.get("event") == "deliver" and e.get("memory"):
                got = h.pick_verdict(s["turns"], e, picks, home)
                verdicts = [(e["memory"], got[1])] if got else []
            else:
                continue
            for a, v in verdicts:
                if v:
                    days[h.local_day(e["at"])][a].add(sid)
    return days


def as_uses(days):
    """use_days in the shape hot_replay.cumulative reads."""
    return {d: {a: dict(sessions=set(s)) for a, s in m.items()} for d, m in days.items()}


def counts_before(uses):
    """A case's {address: sessions_used} from days strictly before its local day, one cumulative per day."""
    memo = {}

    def of(case):
        day = h.local_day(harness.ts_of(case["at"]).timestamp() * 1000)
        if day not in memo:
            memo[day] = {a: n for a, (n, _) in h.cumulative(uses, day).items()}
        return memo[day]
    return of


def boost(cases, results, sessions_of, threshold, min_rows, k, f):
    """Arm B: results with at most one boosted candidate appended to injected, and [(case id, address, text_hash)]."""
    shown, out, boosted = defaultdict(set), [], []
    for c, r in zip(cases, results):
        used = sessions_of(c)
        ok = [x for x in r["candidates"]
              if x["address"] not in r["injected"] and f * threshold <= x["score"] < threshold
              and used.get(x["address"], 0) >= k and x["address"] not in shown[c["session"]]]
        r = dict(r, picked=[])
        if ok and r.get("index_size", 0) >= min_rows and len(r["injected"]) < MAX_LINES:
            x = max(ok, key=lambda x: x["score"])
            shown[c["session"]].add(x["address"])
            r["injected"] = r["injected"] + [x["address"]]
            boosted.append((c["id"], x["address"], x["text_hash"]))
        out.append(r)
    return out, boosted


def control(cases, results, sessions_of, expired=lambda c, a: False):
    """Arm C: the scope's top hot memory (h.ranked over the case's own memories) as a pick on every prompt the binary
    searched, unless the session was shown it already."""
    shown, out, added = defaultdict(set), [], []
    for c, r in zip(cases, results):
        r = dict(r, picked=[])
        if not r.get("skipped"):
            cum = {a: (n, "") for a, n in sessions_of(c).items() if a in c["memories"] and not expired(c, a)}
            top = next((a for a, _, _ in h.ranked(cum)), None)
            if top and top not in r["injected"] and top not in c["state"]["ledger"] and top not in shown[c["session"]]:
                shown[c["session"]].add(top)
                r["picked"] = [dict(address=top, text_hash=c["memories"][top][0])]
                added.append((c["id"], top, c["memories"][top][0]))
        out.append(r)
    return out, added


def bands(cases, results, labels, sessions_of, threshold, f):
    """Useful share of the candidates the gate dropped for score at f x threshold or above, by sessions_used bucket:
    {bucket: (useful, labeled)}. A use record that adds trust would raise the share in the higher buckets."""
    out = defaultdict(lambda: [0, 0])
    for c, r in zip(cases, results):
        used = sessions_of(c)
        for x in r["candidates"]:
            if x["address"] in r["injected"] or not f * threshold <= x["score"] < threshold:
                continue
            n = used.get(x["address"], 0)
            label = labels.get((c["id"], x["address"], x["text_hash"]))
            if label is None:
                continue
            for bucket in ("0", "1-2", ">=3", ">=5"):
                if bucket == {0: "0", 1: "1-2", 2: "1-2"}.get(n, ">=3") or (bucket == ">=5" and n >= 5):
                    out[bucket][0] += label == "useful"
                    out[bucket][1] += 1
    return {b: tuple(v) for b, v in out.items()}


def metrics(cases, results, labels):
    return harness.gate_metrics(cases, [dict(r, picked=r.get("picked", [])) for r in results], labels, picks=True)


def own(items, labels):
    """(useful, labeled, all) of the arm's own added memories."""
    got = [labels.get(i) for i in items]
    return sum(g == "useful" for g in got), sum(g is not None for g in got), len(items)


def passes(a, b, own_b, share=USED_SHARE[0] / USED_SHARE[1]):
    """The build bar: precision not lower, misses lower, false injections not higher, boosted precision >= share."""
    prec = lambda m: m["useful"] / m["injections"] if m["injections"] else 0.0
    return (prec(b) >= prec(a) and b["misses"] < a["misses"] and b["false"] <= a["false"]
            and own_b[2] > 0 and own_b[0] / own_b[2] >= share)


def choose(dev):
    """The (K, f) to try on the held-out set, fixed before it is read: of the configs that pass the bar on the pooled
    dev sets, the most useful boosted injections, then fewer false injections, then the higher f, then the higher K.
    FALLBACK when none passes or dev holds fewer than 5 boosted injections in every config."""
    ok = [(kf, own_b) for kf, (a, b, own_b) in dev.items() if passes(a, b, own_b)]
    if not ok or all(own_b[2] < 5 for _, (_, _, own_b) in dev.items()):
        return FALLBACK, False
    return max(ok, key=lambda x: (x[1][0], -dev[x[0]][1]["false"], x[0][1], x[0][0]))[0], True


def remap(folder, results):
    """Memory paths of a run frozen under the old home, read from the set's own blobs."""
    for r in results:
        r["memories"] = {a: p if os.path.exists(p) else os.path.join(folder, "blobs", os.path.basename(p))
                         for a, p in r["memories"].items()}
    return results


def load_set(spec):
    name, run = spec.split(":")
    folder = os.path.join(harness.EVAL, name)
    cases = harness.read(os.path.join(folder, "cases.jsonl"))
    results = remap(folder, harness.read(os.path.join(folder, "runs", run, "results.jsonl")))
    assert [c["id"] for c in cases] == [r["case"] for r in results], spec
    return dict(name=name, run=run, folder=folder, cases=cases, results=results,
                labels=harness.load_labels(os.path.join(folder, "labels.jsonl")))


def expired_in(folder):
    memo = {}

    def expired(c, a):
        path = os.path.join(folder, "blobs", c["memories"][a][0])
        if path not in memo:
            memo[path] = harness.front(path, "expires") if os.path.exists(path) else ""
        return bool(memo[path]) and memo[path] <= c["at"][:10]
    return expired


def jev_label(s, added, n, seed, path):
    """Jev labels of a seeded sample of n of arm C's unlabeled memories, kept in path and reused."""
    have = harness.load_labels(path)
    todo = [i for i in added if i not in s["labels"]]
    by_id = {c["id"]: c for c in s["cases"]}
    calls = 0
    with open(path, "a") as fh:
        for cid, address, th in random.Random(seed).sample(todo, min(n, len(todo))):
            if (cid, address, th) in have:
                continue
            c = by_id[cid]
            t = os.path.join(s["folder"], "transcripts", c["session"] + ".jsonl")
            reply = harness.reply_before(harness.scan(t) if os.path.exists(t) else None, c["at"])
            text = harness.memory_text(os.path.join(s["folder"], "blobs", th))
            got = judge.label_texts(c["prompt"], c.get("earlier", []), {"m1": text}, reply)
            calls += 1
            row = dict(case=cid, address=address, text_hash=th, label=got["m1"][0], judge="jev",
                       at=datetime.now(timezone.utc).isoformat(timespec="seconds"), note=got["m1"][1])
            have[(cid, address, th)] = row["label"]
            fh.write(json.dumps(row) + "\n")
    return have, calls


def run_set(s, sessions_of, threshold, min_rows, extra=None):
    labels = {**s["labels"], **(extra or {})}
    a = metrics(s["cases"], [dict(r, picked=[]) for r in s["results"]], labels)
    assert a == harness.gate_metrics(s["cases"], s["results"], labels), "arm A differs from the reference run"
    arms = {"A": (a, None)}
    for k, f in GRID:
        res, items = boost(s["cases"], s["results"], sessions_of, threshold, min_rows, k, f)
        arms[(k, f)] = (metrics(s["cases"], res, labels), own(items, labels))
    res, added = control(s["cases"], s["results"], sessions_of, expired_in(s["folder"]))
    arms["C"] = (metrics(s["cases"], res, labels), own(added, labels))
    return arms, added


def rows(arms):
    out = ["| Arm | Injections | Useful | Precision | Misses | False injections | Added | Added useful (precision) |",
           "|---|---|---|---|---|---|---|---|"]
    for name, (m, o) in arms.items():
        arm = ("B K=%d f=%.2f" % name) if isinstance(name, tuple) else ("A reference run" if name == "A" else "C hot on every prompt")
        known = m["injections"] - m["unlabeled"]
        prec = harness.rate(m["useful"], known) + (" of %d labeled" % known if m["unlabeled"] else "")
        added = "-" if o is None else "%d" % o[2]
        added_p = "-" if o is None else harness.rate(o[0], o[1]) + (" (%d labeled)" % o[1] if o[1] != o[2] else "")
        out.append("| %s | %d | %d | %s | %d | %d | %s | %s |" % (arm, m["injections"], m["useful"], prec, m["misses"],
                                                                  m["false"], added, added_p))
    return out


def main(argv):
    held = argv[argv.index("--held-out") + 1]
    dev = [argv[i + 1] for i, x in enumerate(argv) if x == "--dev"]
    n = int(argv[argv.index("--jev") + 1]) if "--jev" in argv else 60
    seed = int(argv[argv.index("--seed") + 1]) if "--seed" in argv else 17
    threshold, min_rows = harness.binary_gate()
    os.makedirs(OUT, exist_ok=True)
    cache = os.path.join(OUT, "use-days.json")
    if "--fresh" in argv or not os.path.exists(cache):
        with open(cache, "w") as fh:
            json.dump({d: {a: sorted(s) for a, s in m.items()} for d, m in use_days().items()}, fh)
    with open(cache) as fh:
        uses = as_uses(json.load(fh))
    sessions_of = counts_before(uses)
    known = {a for m in uses.values() for a in m}
    lines, pooled = [], {}
    for spec in dev:
        s = load_set(spec)
        cands = {x["address"] for r in s["results"] for x in r["candidates"]}
        arms, _ = run_set(s, sessions_of, threshold, min_rows)
        lines += ["", "### Develop set %s (run %s, %d cases, %s to %s)" % (s["name"], s["run"], len(s["cases"]),
                  s["cases"][0]["at"][:10], s["cases"][-1]["at"][:10]), "",
                  "%d of %d candidate addresses have a use record." % (len(cands & known), len(cands)), ""] + rows(arms)
        for kf in GRID:
            a, (b, o) = pooled.get(kf, (None, (None, (0, 0, 0))))
            m_a, (m_b, o_b) = arms["A"][0], arms[kf]
            add = lambda x, y: y if x is None else {k: x[k] + y[k] for k in ("injections", "useful", "unlabeled", "misses", "false")}
            pooled[kf] = (add(a, m_a), (add(b, m_b), tuple(p + q for p, q in zip(o, o_b))))
    dev_view = {kf: (a, b, o) for kf, (a, (b, o)) in pooled.items()}
    pick, chosen = choose(dev_view) if dev_view else (FALLBACK, False)
    s = load_set(held)
    arms, added = run_set(s, sessions_of, threshold, min_rows)
    extra, calls = jev_label(s, added, n, seed, os.path.join(OUT, "jev-%s.jsonl" % s["name"].replace("/", "-")))
    arms, _ = run_set(s, sessions_of, threshold, min_rows, extra)
    a, (b, o) = arms["A"][0], arms[pick]
    verdict = passes(a, b, o)
    band_lines = ["", "Useful share of the candidates dropped for score, by sessions_used before the case:", "",
                  "| Score band | 0 sessions | 1-2 sessions | 3+ sessions | 5+ sessions |", "|---|---|---|---|---|"]
    for f in sorted({f for _, f in GRID}):
        got = bands(s["cases"], s["results"], s["labels"], sessions_of, threshold, f)
        band_lines.append("| %.2f to %.2f | %s |" % (f * threshold, threshold, " | ".join(
            harness.rate(*got.get(b, (0, 0))) for b in ("0", "1-2", ">=3", ">=5"))))
    cands = {x["address"] for r in s["results"] for x in r["candidates"]}
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    text = "\n".join(["# Hot boost replay", "", "Written %s by eval/hot_boost.py. Threshold %.2f, gate closed below %d rows "
                      "(src/index.rs). Use records: %d local days, %d addresses." % (now, threshold, min_rows, len(uses), len(known)),
                      "", "## Held-out set", "",
                      "%s (run %s, %d cases, %s to %s). %d of %d candidate addresses have a use record. Jev calls: %d." % (
                          s["name"], s["run"], len(s["cases"]), s["cases"][0]["at"][:10], s["cases"][-1]["at"][:10],
                          len(cands & known), len(cands), calls), ""] + rows(arms) +
                     ["", "Config chosen on the develop sets: K=%d f=%.2f (%s). Bar on the held-out set: %s." % (
                         pick[0], pick[1], "by the rule" if chosen else "the fallback named in advance",
                         "PASS" if verdict else "FAIL")] + band_lines + ["", "## Develop sets"] + lines) + "\n"
    with open(os.path.join(OUT, "numbers.md"), "w") as fh:
        fh.write(text)
    print(text)


if __name__ == "__main__":
    main(sys.argv[1:])

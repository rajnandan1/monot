#!/usr/bin/env python3
"""Demotion replay: should `demote = true` be turned on? Read-only over the case sets, the live log and the transcripts.

    python3 eval/demote_replay.py --held-out SET:RUN [--dev SET:RUN ...]

SET and RUN are as in hot_boost.py. Arm A is the reference run's gate, picks left out. Arm D removes from A's
injections each memory that, on local days strictly before the case's day, the gate and the picks delivered D or more
times and the used signal never said yes to, unless the identifier rule passes it (src/index.rs `gate`). The report
goes to ~/.monot/eval/demote/report.md.
"""
import os
import re
import sys
from collections import Counter, defaultdict
from datetime import datetime, timezone

import harness
import hot_boost as b
import hot_replay as h

OUT = os.path.join(h.HOME_DIR, "eval", "demote")
BARS = (3, 5, 10)
SHIPPED = 5
USEFUL_MAX = 0.20


def delivered_days(log):
    """{local day: {address: deliveries}}, as src/stats.rs `write_uses` counts them: with or without a transcript."""
    days = defaultdict(Counter)
    for e in log:
        if e.get("event") == "recall":
            got = h.gate_injections(e)
        elif e.get("event") == "deliver" and e.get("memory"):
            got = [e["memory"]]
        else:
            continue
        days[h.local_day(e["at"])].update(got)
    return days


def totals(delivered, day):
    """{address: deliveries} on days strictly before `day`."""
    out = Counter()
    for d, counts in delivered.items():
        if d < day:
            out.update(counts)
    return out


def never_used_of(delivered, sessions_of, d):
    """case -> the addresses demotion at `d` holds as never used when the case's prompt arrives."""
    memo = {}

    def of(case):
        day = h.local_day(h.ms(harness.ts_of(case["at"])))
        if day not in memo:
            used = sessions_of(case)
            memo[day] = {a for a, n in totals(delivered, day).items() if n >= d and not used.get(a)}
        return memo[day]
    return of


def rule_identifiers(text):
    """src/index.rs `rule_identifiers`: ticket IDs, PR numbers of 3 to 6 digits, paths without line suffix or `./`."""
    prs = [p for p in harness.PR.findall(text) + harness.GH_PR.findall(text) if 3 <= len(p) <= 6]
    paths = [re.sub(r":\d+(?:-\d+)?$", "", p.removeprefix("@")).removeprefix("./") for p in harness.PATH.findall(text)]
    return harness.TICKET.findall(text) + prs + paths


def shares_identifier(prompt, address, memory):
    """The identifier rule over the prompt's query (src/index.rs `query_of`) and the memory's file name, name and
    description."""
    query = (prompt.split(None, 1) + [""])[1] if prompt.startswith("/") else prompt
    front = h.front_of(memory)[0]
    theirs = rule_identifiers("%s %s %s" % (address.rsplit("/", 1)[-1], front.get("name", ""), front.get("description", "")))
    return any(x == y or x.endswith("/" + y) or y.endswith("/" + x)
               for x in rule_identifiers(query.strip()) for y in theirs)


def demote(cases, results, never_of, passes_by_identifier, threshold):
    """(results with the demoted injections removed, [(case, candidate)] dropped, injections the identifier rule saved,
    cases with a drop where a candidate over the threshold was waiting for the free line)."""
    out, dropped, saved, waiting = [], [], 0, 0
    for c, r in zip(cases, results):
        never, gone = never_of(c), []
        for x in r["candidates"]:
            if x["address"] not in r["injected"] or x["address"] not in never or x["score"] < threshold:
                continue
            if passes_by_identifier(c, x):
                saved += 1
            else:
                gone.append(x)
        names = {x["address"] for x in gone}
        out.append(dict(r, picked=[], injected=[a for a in r["injected"] if a not in names]))
        dropped += [(c, x) for x in gone]
        waiting += bool(gone) and any(x["score"] >= threshold and x["address"] not in r["injected"]
                                      and x["address"] not in never for x in r["candidates"])
    return out, dropped, saved, waiting


def funnel(cases, results, never_of, threshold):
    """(times a never-used memory was a candidate, of those at or over the threshold, of those injected by arm A)."""
    met = [(x, r) for c, r in zip(cases, results) for x in r["candidates"] if x["address"] in never_of(c)]
    over = [(x, r) for x, r in met if x["score"] >= threshold]
    return len(met), len(over), sum(x["address"] in r["injected"] for x, r in over)


def live(log, delivered, sessions_of, threshold):
    """{D: (gate injections of the live log, those passed by score that D held as never used, of those with a
    used-signal verdict, of those yes)}. A line's `via` says how each passed, else its score against the threshold. A
    demote-off gate logs "score" for a memory the identifier rule would also pass, so the second number is a ceiling."""
    files, scans = h.transcripts(), {}
    never = {d: never_used_of(delivered, sessions_of, d) for d in BARS}
    out = {d: [0, 0, 0, 0] for d in BARS}
    for e in log:
        if e.get("event") != "recall" or not h.gate_injections(e):
            continue
        sid = e.get("session")
        if sid not in scans:
            scans[sid] = harness.scan(files[sid]) if sid in files else None
        got = h.injection_verdicts(scans[sid]["turns"], e) if scans[sid] else None
        verdicts = dict(got[1]) if got else {}
        scores = {x.get("address"): x.get("score", 0) for x in e["candidates"] if isinstance(x, dict)}
        via = e.get("via") or {}
        case = dict(at=datetime.fromtimestamp(e["at"] / 1000, timezone.utc).isoformat())
        for d in BARS:
            for a in h.gate_injections(e):
                by_score = via[a] == "score" if a in via else scores.get(a, 0) >= threshold
                hit = by_score and a in never[d](case)
                out[d][0] += 1
                out[d][1] += hit
                out[d][2] += hit and verdicts.get(a) is not None
                out[d][3] += hit and verdicts.get(a) is True
    return {d: tuple(v) for d, v in out.items()}


def precision(m):
    return m["useful"] / m["injections"] if m["injections"] else 0.0


def passes(a, d, mix):
    """The bar to turn demotion on: precision higher, misses not higher, false injections lower, and at most
    USEFUL_MAX of the dropped injections useful."""
    n = sum(mix.values())
    return bool(precision(d) > precision(a) and d["misses"] <= a["misses"] and d["false"] < a["false"]
                and n and mix["useful"] / n <= USEFUL_MAX)


def run_set(s, delivered, sessions_of, threshold):
    """{D or "A": (metrics, label mix of the drops, drops, saved, waiting)} for one case set."""
    labels, cases = s["labels"], s["cases"]
    a = b.metrics(cases, [dict(r, picked=[]) for r in s["results"]], labels)
    assert a == harness.gate_metrics(cases, s["results"], labels), "arm A differs from the reference run"
    assert not a["unlabeled"], "%s holds unlabeled injections; label them before a replay" % s["name"]

    paths = {r["case"]: r["memories"] for r in s["results"]}

    def by_identifier(c, x):
        with open(paths[c["id"]][x["address"]], encoding="utf-8", errors="replace") as fh:
            return shares_identifier(c["prompt"], x["address"], fh.read())

    arms = {"A": (a, Counter(), [], 0, 0)}
    for d in BARS:
        res, dropped, saved, waiting = demote(cases, s["results"], never_used_of(delivered, sessions_of, d),
                                              by_identifier, threshold)
        mix = Counter(labels[(c["id"], x["address"], x["text_hash"])] for c, x in dropped)
        arms[d] = (b.metrics(cases, res, labels), mix, dropped, saved, waiting)
    # The binary passed these below the threshold, so only its identifier rule can have; the port must agree.
    under = [(c, x) for c, r in zip(cases, s["results"]) for x in r["candidates"]
             if x["address"] in r["injected"] and x["score"] < threshold]
    met = {d: funnel(cases, s["results"], never_used_of(delivered, sessions_of, d), threshold) for d in BARS}
    return arms, (sum(by_identifier(c, x) for c, x in under), len(under)), met


def rows(arms):
    out = ["| Arm | Injections | Useful | Precision | Misses | False injections | Dropped | useful | partly | noise "
           "| Dropped useful share | Saved by identifier | Bar |", "|" + "---|" * 13]
    a = arms["A"][0]
    for name, (m, mix, dropped, saved, _) in arms.items():
        arm = "A reference run" if name == "A" else "D=%d%s" % (name, " (shipped)" if name == SHIPPED else "")
        tail = ["-"] * 7 if name == "A" else [
            str(len(dropped)), str(mix["useful"]), str(mix["partly"]), str(mix["noise"]),
            harness.rate(mix["useful"], len(dropped)), str(saved), "PASS" if passes(a, m, mix) else "FAIL"]
        out.append("| %s |" % " | ".join([arm, str(m["injections"]), str(m["useful"]),
                                          harness.rate(m["useful"], m["injections"]), str(m["misses"]),
                                          str(m["false"])] + tail))
    return out


def section(title, s, delivered, sessions_of, arms, port, met):
    cases = s["cases"]
    first, last = (h.local_day(h.ms(harness.ts_of(c["at"]))) for c in (cases[0], cases[-1]))
    cands = {x["address"] for r in s["results"] for x in r["candidates"]}
    reach = []
    for d in BARS:
        never = never_used_of(delivered, sessions_of, d)(cases[-1])
        reach.append("D=%d: %d (%d of them candidates in this set)" % (d, len(never), len(never & cands)))
    out = ["", "## %s: %s" % (title, s["name"]), "",
           "Run %s, %d cases, %s to %s. Log days with a delivery before the first case: %d." % (
               s["run"], len(cases), first, last, sum(d < first for d in delivered)), ""] + rows(arms)
    out += ["", "Never-used addresses by the last case day: %s." % "; ".join(reach),
            "Never-used memories as candidates (times met / over the threshold / injected by arm A): %s." % "; ".join(
                "D=%d: %d / %d / %d" % ((d,) + met[d]) for d in BARS),
            "Identifier port check: %d of %d reference injections under the threshold pass it." % port,
            "Cases with a drop where a candidate over the threshold was waiting for the line: %s." % ", ".join(
                "D=%d: %d" % (d, arms[d][4]) for d in BARS)]
    return out


def dropped_list(s, arms):
    out = ["", "### Drops in %s" % s["name"], "", "| D | Case | Address | Score | Label |", "|---|---|---|---|---|"]
    for d in BARS:
        out += ["| %d | %s | %s | %.3f | %s |" % (d, c["id"], x["address"], x["score"],
                                                s["labels"][(c["id"], x["address"], x["text_hash"])])
                for c, x in arms[d][2]]
    return out


def main(argv):
    held = argv[argv.index("--held-out") + 1]
    dev = [argv[i + 1] for i, x in enumerate(argv) if x == "--dev"]
    threshold = harness.binary_gate()[0]
    log = h.read_log()
    delivered = delivered_days(log)
    sessions_of = b.counts_before(b.as_uses(b.use_days()))
    body, drops, verdicts, held_drops = [], [], {}, 0
    for title, spec in [("Held-out set", held)] + [("Develop set", x) for x in dev]:
        s = b.load_set(spec)
        arms, port, met = run_set(s, delivered, sessions_of, threshold)
        body += section(title, s, delivered, sessions_of, arms, port, met)
        drops += dropped_list(s, arms)
        if spec == held:
            verdicts = {d: passes(arms["A"][0], arms[d][0], arms[d][1]) for d in BARS}
            held_drops = len(arms[SHIPPED][2])
    body += ["", "## Live log (a second look, not part of the bar)", "",
             "Every gate injection of the whole log, with the same day-before use counts and the used signal's verdict.",
             "", "| D | Gate injections | Passed by score and never used (at most this many drops) | With a verdict "
             "| Used |", "|---|---|---|---|---|"]
    body += ["| %d | %d | %d | %d | %s |" % (d, n, hit, judged, harness.rate(yes, judged))
             for d, (n, hit, judged, yes) in live(log, delivered, sessions_of, threshold).items()]
    passing = [d for d in BARS if verdicts[d]]
    effect = "On the held-out set the shipped D=%d drops %d injections." % (SHIPPED, held_drops)
    verdict = ("Turn demotion on at D=%d." % SHIPPED if verdicts[SHIPPED]
               else "Keep demotion off: the shipped D=%d fails the bar on the held-out set.%s" % (
                   SHIPPED, " D=%s passes, but choosing it would be a choice made on the held-out set." % passing
                   if passing else " No D passes."))
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    text = "\n".join(["# Demotion replay", "", "Written %s by eval/demote_replay.py. Gate threshold %.2f." % (now, threshold),
                      "", "A memory is never used at D, for one case, when on local days before the case's day the gate "
                      "and the picks delivered it D or more times and the used signal never said yes. Arm D=n drops such "
                      "injections unless the identifier rule passes them. Rerun: python3 eval/demote_replay.py %s" % " ".join(argv),
                      "", "## Verdict", "", verdict + " " + effect, "",
                      "The bar on the held-out set: precision higher, misses not higher, false injections lower, and the "
                      "dropped injections useful at most %.0f%% of the time. A dropped useful injection is also a new miss, "
                      "so \"misses not higher\" allows no useful drop at all." % (100 * USEFUL_MAX),
                      "Jev calls: 0, $0: every injection of every set already has a label."] + body +
                     ["", "## Limits", "",
                      "- The arm only removes injections. The binary would give a freed line to the next passing candidate "
                      "(the waiting counts above bound how often).",
                      "- A drop stays out of the session ledger, which can let a later prompt get the memory; not simulated.",
                      "- Use counts come from this Python port of the used signal over the whole live log, not from a "
                      "binary's uses.jsonl, and start at the log's first day.",
                      "- The reference runs come from older binaries, gate only, picks left out.",
                      "- Pushed records, the hot cache and the pick are not affected by this replay.",
                      "", "## Dropped injections"] + drops) + "\n"
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, "report.md"), "w") as fh:
        fh.write(text)
    print(text)


if __name__ == "__main__":
    main(sys.argv[1:])

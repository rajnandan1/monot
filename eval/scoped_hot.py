#!/usr/bin/env python3
"""Scoped hot replay (0.17.0): would a hot set keyed to the place a session works in, handed over on the prompt path,
give Claude memories it then uses as often as the gate's injections get used? Read-only over the live home, the log,
the extraction queue entries and the transcripts.

    python3 eval/scoped_hot.py [--jev N] [--seed S]

On each real prompt (a recall line, or a prompt skipped as short, that maps to a real turn), each level's hot set is
the memories the used signal said yes to in other sessions before this session started: sessions of the same task
(repo identity and branch; a trunk branch is never a task), of the same folder, of the same repo identity, or any
session for global memories. Each set ranks by using sessions, then the latest yes. Arms: each level alone, and a
cascade (task, folder, repo, global until 3 are found); triggers: the first real prompt of a context window, or every
real prompt. A delivery skips the window's session ledger (injections, delivered picks, pushes, earlier hot lines and
the prompt's own injections), handoff records, rotted pointers, expired facts and flagged memories, and holds at most
3 lines in 1,500 characters. The used signal checks each delivery against the answered turns of its context window
from its own turn on. Numbers go to ~/.monot/eval/scoped-hot/numbers.md; Jev labels a seeded sample of the best arm.
"""
import glob
import json
import os
import random
import re
import statistics
import sys
from bisect import bisect_left
from collections import Counter, defaultdict, namedtuple
from datetime import datetime, timezone

import harness
import hot_boost
import hot_replay as h
import judge

OUT = os.path.join(h.HOME_DIR, "eval", "scoped-hot")
LEVELS = ("task", "folder", "repo", "global")
ARMS = LEVELS + ("cascade",)
TRIGGERS = ("first", "every")
# src/git.rs is_task: an empty branch, main and master are trunk; HEAD is a detached checkout.
TRUNK = {"", "main", "master", "HEAD"}
FRAME = ("Memories that Claude used in earlier sessions of this task, folder or repo (Monot). They reflect what was true "
         "when written. Full text: mcp__plugin_monot_monot__recall with the address.")
BAR = hot_boost.USED_SHARE[0] / hot_boost.USED_SHARE[1]
MIN_NET, MIN_TASKS = 100, 20
JEV_YES = 0.7
JEV_QUESTION = ("A coding assistant is about to answer `prompt` with `memory` in its context. Given this prompt, would "
                "this memory help now?")

Use = namedtuple("Use", "at session address task folder identity")


def task_of(identity, branch, alias=None):
    """The task key of a turn: repo identity and branch, the branch followed through renames; None on a trunk branch
    or outside a repo."""
    if not identity or (branch or "") in TRUNK:
        return None
    seen = set()
    while alias and (identity, branch) in alias and branch not in seen:
        seen.add(branch)
        branch = alias[(identity, branch)]
    return "%s@%s" % (identity, branch)


def worktree(cwd):
    """The folder of a working directory whose worktree is gone: an Orca worktree root, else the directory itself."""
    m = re.match(r"(.*/orca/workspaces/[^/]+/[^/]+)", cwd or "")
    return m.group(1) if m else cwd


def window_of(at_ms, compacts_ms):
    """The context window of a moment in a session: the number of compactions before it."""
    return sum(1 for c in compacts_ms if c <= at_ms)


def rank(uses):
    """Addresses by using sessions, then the latest yes, then the address."""
    sessions, last = defaultdict(set), {}
    for u in uses:
        sessions[u.address].add(u.session)
        last[u.address] = max(last.get(u.address, 0), u.at)
    return sorted(sessions, key=lambda a: (-len(sessions[a]), -last[a], a))


def earlier(uses, sid, start_ms):
    """The yeses of other sessions strictly before start_ms; uses sorted by time."""
    return [u for u in uses[:bisect_left([u.at for u in uses], start_ms)] if u.session != sid]


def levels(uses, task, folder, identity):
    """Each level's ranked hot set from the given (already cut) uses."""
    return dict(task=rank(u for u in uses if task and u.task == task),
                folder=rank(u for u in uses if folder and u.folder == folder),
                repo=rank(u for u in uses if identity and u.identity == identity),
                **{"global": rank(u for u in uses if u.address.startswith("global/"))})


def in_scope(address, prefixes):
    return "/handoffs/" not in address and any(address.startswith(p) and "/" not in address[len(p):] for p in prefixes)


def choose(ranked, arm, skip, ok, n=h.MAX_LINES):
    """Up to n usable memories of the arm, each with the level it came from: ok(address) returns the candidate or None."""
    order = [(l, a) for l in LEVELS for a in ranked[l]] if arm == "cascade" else [(arm, a) for a in ranked[arm]]
    out, taken = [], set()
    for level, a in order:
        if a in taken or a in skip:
            continue
        taken.add(a)
        c = ok(a)
        if c is not None:
            out.append(dict(c, level=level))
            if len(out) == n:
                break
    return out


def no_gain(address, at_ms, window, given, pushed_text):
    """Recall or a pick delivered the memory later in the window, or a handoff record pushed in the window names its
    file name. given: [(ms, window, address)] of injections and delivered picks; pushed_text: the window's records."""
    stem = address.rsplit("/", 1)[-1]
    later = any(w == window and a == address and t > at_ms for t, w, a in given)
    named = any(re.search(r"(?<![A-Za-z0-9_-])%s(?![A-Za-z0-9_-])" % re.escape(stem), x) for x in pushed_text)
    return later or named


def summarize(ds):
    """One arm's numbers over its deliveries (each a dict with prompt, block, task, judged, used, strict, no_gain)."""
    prompts = {}
    for d in ds:
        prompts[d["prompt"]] = d["block"]
    judged = [d for d in ds if d["judged"]]
    net = [d for d in judged if not d["no_gain"]]
    hits = [d for d in net if d["used"]]
    tasks = Counter(d["task"] for d in net if d["task"])
    hit_tasks = Counter(d["task"] for d in hits if d["task"])
    top = max(hit_tasks, key=lambda k: (hit_tasks[k], k)) if hit_tasks else None
    return dict(prompts=len(prompts), deliveries=len(ds), judged=len(judged), used=sum(d["used"] for d in judged),
                no_gain=sum(d["no_gain"] for d in judged), net=len(net), net_used=len(hits),
                strict=sum(d["strict"] for d in net), median=statistics.median(prompts.values()) if prompts else 0,
                tasks=len(tasks), untasked=sum(1 for d in net if not d["task"]),
                sessions=len({d["session"] for d in net}),
                top_task=hit_tasks[top] if top else 0, rest=(len(hits) - hit_tasks[top], len(net) - tasks[top]) if top
                else (len(hits), len(net)), named=sum(d["named"] for d in net))


def passes(m):
    return (m["net"] >= MIN_NET and m["tasks"] >= MIN_TASKS and m["net_used"] / m["net"] >= BAR
            and m["median"] <= h.HOT_CHARS)


def best(rows):
    """The arm that passes the bar with the most net hits; else the best net hit rate among arms with MIN_NET net
    deliveries; else the best net hit rate."""
    ok = [k for k, m in rows.items() if passes(m)]
    if ok:
        return max(ok, key=lambda k: rows[k]["net_used"])
    rate = lambda k: rows[k]["net_used"] / rows[k]["net"] if rows[k]["net"] else 0
    big = [k for k, m in rows.items() if m["net"] >= MIN_NET]
    return max(big or rows, key=rate)


def read_flags(home):
    path = os.path.join(home, "flags.jsonl")
    out = defaultdict(list)
    for line in open(path) if os.path.exists(path) else []:
        try:
            e = json.loads(line)
            out[e["address"]].append(int(e["at"]))
        except (ValueError, KeyError, TypeError):
            continue
    return out


def named(after, address):
    """The turn names the memory's file name as a whole word (an expansion quotes the address)."""
    stem = address.rsplit("/", 1)[-1]
    return bool(stem) and stem in after and bool(
        re.search(r"(?<![A-Za-z0-9_-])%s(?![A-Za-z0-9_-])" % re.escape(stem), after))


def used(after, ask, ids, address):
    """hot_replay.used over a turn's text built once (texts, then tool inputs as the binary serializes them)."""
    return named(after, address) or any(i in after for i in harness.lacked(ids, ask))


def after_of(t):
    texts = [x for g in t["groups"] for x in g["text"]]
    inputs = [json.dumps(i, separators=(",", ":"), ensure_ascii=False, sort_keys=True) for _, i in t["tools"]]
    return "\n".join(texts) + "\n" + "\n".join(inputs)


def flagged(flags, address, at_ms, changed_ms):
    """src/index.rs flag_note: a flag hides the memory until the file changes after it or 14 days pass."""
    return any(f <= at_ms < f + h.FLAG_MS and changed_ms <= f for f in flags.get(address, []))


class Replay:
    def __init__(self, home=h.HOME_DIR):
        self.home = home
        self.log = h.read_log(home)
        self.files = h.transcripts()
        self.scans, self.places, self.texts, self.cands, self.rot, self.copies, self.births = {}, {}, {}, {}, {}, {}, {}
        self.flags = read_flags(home)
        self.drops = Counter()
        self.gate = Counter()
        self.by_sid = defaultdict(list)
        for e in self.log:
            if e.get("session"):
                self.by_sid[e["session"]].append(e)
        self.alias = {}
        for sid, lines in self.by_sid.items():
            for e in lines:
                if e.get("event") == "hop" and e.get("renamed") and e.get("from") and e.get("to"):
                    ident = self.place(sid)["identity"]
                    if ident:
                        self.alias[(ident, e["from"])] = e["to"]

    def scan(self, sid):
        if sid not in self.scans:
            self.scans[sid] = harness.scan(self.files[sid]) if sid in self.files else None
        return self.scans[sid]

    def place(self, sid):
        """Repo identity, folder and scope prefixes from the extraction queue entry, else from the working directory."""
        if sid not in self.places:
            path = os.path.join(self.home, "extract", sid + ".json")
            try:
                with open(path) as fh:
                    entry = json.load(fh)
            except (OSError, ValueError):
                entry = {}
            s = self.scan(sid)
            cwd = s["cwd"] if s else None
            root, ident = harness.identity(cwd) if cwd else (None, None)
            identity = entry.get("identity") or ident
            main = entry.get("main") or (h.main_of(cwd, identity) if identity else None)
            folder = entry.get("folder") or root or worktree(cwd)
            prefixes = ([identity + "/"] if identity else []) + (["builtin/%s/" % harness.slug(main)] if main else [])
            self.places[sid] = dict(identity=identity, folder=folder, main=main, prefixes=prefixes + ["global/"],
                                    check=folder if folder and os.path.isdir(folder) else main)
        return self.places[sid]

    def task(self, sid, t):
        return task_of(self.place(sid)["identity"], t["branch_start"] or t["branch_end"], self.alias) if t else None

    def uses(self):
        """Every used-signal yes on a gate injection or a delivered pick, as hot_boost.use_days finds them, with the
        task, folder and repo identity of the turn that used it."""
        picks = {(e.get("prompt_id") or "", e.get("memory") or ""): e for e in self.log if e.get("event") == "pick"}
        out = []
        for sid, lines in self.by_sid.items():
            s = self.scan(sid)
            if not s:
                continue
            p = self.place(sid)
            for e in lines:
                if e.get("event") == "recall":
                    got = h.injection_verdicts(s["turns"], e, self.home)
                    t, verdicts = got if got else (None, [])
                    for a, v in verdicts:
                        if v is not None:
                            self.gate["judged"] += 1
                            self.gate["yes"] += v
                            self.gate["named"] += named(after_of(t), a)
                elif e.get("event") == "deliver" and e.get("memory"):
                    got = h.pick_verdict(s["turns"], e, picks, self.home)
                    t, verdicts = (got[0], [(e["memory"], got[1])]) if got else (None, [])
                else:
                    continue
                out += [Use(e["at"], sid, a, self.task(sid, t), p["folder"], p["identity"]) for a, v in verdicts if v]
        return sorted(out)

    def version(self, path, at):
        """harness.fact_at with the replaced copies listed once per file."""
        if path not in self.copies:
            stem = os.path.basename(path)[:-3]
            found = glob.glob(os.path.join(os.path.dirname(path), "replaced", glob.escape(stem) + ".*.md"))
            self.copies[path] = sorted((os.path.basename(f)[len(stem) + 1:-3], f) for f in found
                                       if harness.STAMP.fullmatch(os.path.basename(f)[len(stem) + 1:-3]))
        cut = at.strftime("%Y-%m-%dT%H%M%SZ")
        return next((f for s, f in self.copies[path] if s > cut), path)

    def text(self, address):
        if address not in self.texts:
            path = harness.address_path(address, self.home)
            self.texts[address] = harness.memory_text(path) if os.path.exists(path) else ""
        return self.texts[address]

    def usable(self, address, at_ms, sid):
        """The memory as hot candidate at at_ms, or None when the hot set must skip it (counted in drops)."""
        p = self.place(sid)
        if not in_scope(address, p["prefixes"]):
            self.drops["out of scope"] += 1
            return None
        path = harness.address_path(address, self.home)
        if not os.path.exists(path):
            self.drops["file gone today"] += 1
            return None
        at = datetime.fromtimestamp(at_ms / 1000, timezone.utc)
        builtin = address.startswith("builtin/")
        version = path if builtin else self.version(path, at)
        if version not in self.births:
            self.births[version] = harness.born(path) if builtin else harness.fact_date(version)
        if self.births[version] is None or self.births[version] >= at:
            self.drops["not written yet"] += 1
            return None
        if version not in self.cands:
            self.cands[version] = h.candidate(address, path, at, builtin)
        c = self.cands[version]
        if c["expires"] and c["expires"] <= h.local_day(at_ms):
            self.drops["expired"] += 1
            return None
        if c["kind"] == "pointer":
            rk = (c["path"], p["check"])
            if rk not in self.rot:
                self.rot[rk] = h.rotted(c["body"], p["check"])
            if self.rot[rk]:
                self.drops["rot"] += 1
                return None
        if flagged(self.flags, address, at_ms, os.stat(c["path"]).st_mtime * 1000):
            self.drops["flagged"] += 1
            return None
        return c

    def sessions(self):
        """Per session with a real prompt: its scan, its prompts (log line, turn), the windows' injections and picks
        (given), the ledger lines, the pushed records by window and the compaction times."""
        out, cover = [], Counter()
        for sid, lines in self.by_sid.items():
            s = self.scan(sid)
            if not s or not s["first"]:
                continue
            compacts = [h.ms(c) for c in s["compacts"]]
            prompts, seen = [], set()
            for e in lines:
                if e.get("event") == "recall" or (e.get("event") == "skipped" and e.get("reason") == "short"):
                    t = harness.turn_of(e, s["turns"], queued=s["queued"])
                    if t and t["real"] and t["line"] not in seen:
                        seen.add(t["line"])
                        prompts.append((e, t))
            if not prompts:
                continue
            given, ledger, pushed = [], [], defaultdict(list)
            for e in lines:
                w = window_of(e["at"], compacts)
                got = (e.get("injected") or [] if e.get("event") == "recall" else
                       [e["memory"]] if e.get("event") == "deliver" and e.get("memory") else [])
                given += [(e["at"], w, a) for a in got]
                ledger += [(e["at"], w, a) for a in got]
                if e.get("event") == "pushed" and e.get("address"):
                    ledger.append((e["at"], w, e["address"]))
                    pushed[w].append(e["address"])
                    cover["pushed"] += 1
                    cover["pushed_found"] += bool(self.text(e["address"]))
            out.append((sid, s, prompts, given, ledger, pushed, compacts))
            p = self.place(sid)
            for _, t in prompts:
                cover["prompts"] += 1
                cover["task"] += bool(self.task(sid, t))
                cover["folder"] += bool(p["folder"])
                cover["repo"] += bool(p["identity"])
        return out, cover

    def run(self):
        uses = self.uses()
        sessions, cover = self.sessions()
        deliveries = {(arm, tr): [] for arm in ARMS for tr in TRIGGERS}
        for sid, s, prompts, given, ledger, pushed, compacts in sessions:
            p = self.place(sid)
            before = earlier(uses, sid, h.ms(s["first"]))
            sets = {}
            pushed_text = {w: [self.text(a) for a in addrs] for w, addrs in pushed.items()}
            turns = s["turns"]
            wins = [window_of(h.ms(t["start"]), compacts) for t in turns]
            index = {t["line"]: i for i, t in enumerate(turns)}
            afters = [after_of(t) for t in turns]
            for arm in ARMS:
                for trigger in TRIGGERS:
                    hot, opened = defaultdict(set), set()
                    for e, t in prompts:
                        at, ti = e["at"], index[t["line"]]
                        w = wins[ti]
                        if trigger == "first" and w in opened:
                            continue
                        opened.add(w)
                        task = self.task(sid, t)
                        if task not in sets:
                            sets[task] = levels(before, task, p["folder"], p["identity"])
                        own = set(e.get("injected") or []) if e.get("event") == "recall" else set()
                        skip = {a for tt, ww, a in ledger if ww == w and tt < at} | own | hot[w]
                        lines = h.fit(choose(sets[task], arm, skip, lambda a: self.usable(a, at, sid)), chars=len(FRAME))
                        if not lines:
                            continue
                        block = len(FRAME + "\n" + "\n".join(l for _, l in lines))
                        ahead = [i for i, x in enumerate(turns) if i >= ti and wins[i] == w and h.answered(x)]
                        back = [x for i, x in enumerate(turns) if i < ti and wins[i] == w]
                        seen_text = "\n".join([x["ask"] for x in back] + [y for x in back for g in x["groups"]
                                                                          for y in g["text"]] + pushed_text.get(w, []))
                        for c, text in lines:
                            hot[w].add(c["address"])
                            prefix = len("- %s %s %s: " % (c["kind"], c["date"], c["address"]))
                            ids = list(dict.fromkeys(harness.IDENT.findall(text[prefix:])))
                            fresh = harness.lacked(ids, seen_text)
                            deliveries[(arm, trigger)].append(dict(
                                session=sid, prompt=(sid, t["line"]), at=at, ask=t["ask"], window=w,
                                address=c["address"], path=c["path"], level=c["level"], chars=len(text), block=block,
                                task=task, judged=bool(ahead),
                                used=any(used(afters[i], turns[i]["ask"], ids, c["address"]) for i in ahead),
                                strict=any(used(afters[i], turns[i]["ask"], fresh, c["address"]) for i in ahead),
                                named=any(named(afters[i], c["address"]) for i in ahead),
                                no_gain=no_gain(c["address"], at, w, given, pushed_text.get(w, []))))
        return dict(uses=uses, cover=cover, deliveries=deliveries, sessions=len(sessions))


def share(k, n):
    return "%d/%d (%s)" % (k, n, "%.1f%%" % (100 * k / n) if n else "-")


def table(rows):
    out = ["| Arm | Trigger | Prompts with a hot set | Deliveries | Hit rate (used / judged) | No gain | Net deliveries | "
           "Net hit rate (95%) | "
           "Strict net hit rate | Named net hit rate | Net hit rate without the top task | Median chars | Tasks (net) | "
           "Net with no task | Sessions (net) | Most net hits in one task |",
           "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for (arm, tr), m in rows.items():
        out.append("| %s | %s | %d | %d | %s | %s | %d | %s | %s | %s | %s | %d | %d | %d | %d | %d |" % (
            arm, tr, m["prompts"], m["deliveries"], share(m["used"], m["judged"]), share(m["no_gain"], m["judged"]), m["net"],
            harness.rate(m["net_used"], m["net"]), share(m["strict"], m["net"]), share(m["named"], m["net"]),
            share(*m["rest"]), m["median"], m["tasks"], m["untasked"], m["sessions"], m["top_task"]))
    return out


def jev_sample(ds, n, seed, path):
    """Jev's yes probability for a seeded sample of n net deliveries, cached in path by (session, at, address)."""
    have = {}
    if os.path.exists(path):
        with open(path) as fh:
            for line in fh:
                r = json.loads(line)
                have[(r["session"], r["at"], r["address"])] = r
    pool = [d for d in ds if d["judged"] and not d["no_gain"]]
    rows, calls = [], 0
    with open(path, "a") as fh:
        for d in random.Random(seed).sample(pool, min(n, len(pool))):
            key = (d["session"], d["at"], d["address"])
            if key not in have:
                got = judge.ask(dict(prompt=d["ask"][:judge.MEMORY_CHARS],
                                     memory=harness.memory_text(d["path"])[:judge.BODY_CHARS]),
                                dict(help=dict(type="noul", instructions=JEV_QUESTION)))
                calls += 1
                have[key] = dict(session=d["session"], at=d["at"], address=d["address"], used=d["used"],
                                 strict=d["strict"], p_yes=got.get("help", {}).get("noul", 0.0))
                fh.write(json.dumps(have[key]) + "\n")
            rows.append(have[key])
    return rows, calls


def main(argv):
    n = int(argv[argv.index("--jev") + 1]) if "--jev" in argv else 20
    seed = int(argv[argv.index("--seed") + 1]) if "--seed" in argv else 17
    rp = Replay()
    r = rp.run()
    rows = {k: summarize(v) for k, v in r["deliveries"].items()}
    top = best(rows)
    os.makedirs(OUT, exist_ok=True)
    jev, calls = jev_sample(r["deliveries"][top], n, seed, os.path.join(OUT, "jev.jsonl")) if n else ([], 0)
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    cv = r["cover"]
    days = sorted({h.local_day(e["at"]) for e in rp.log})
    net = [d for d in r["deliveries"][("cascade", "every")] if d["judged"] and not d["no_gain"]]
    lvl, lvl_hit = Counter(d["level"] for d in net), Counter(d["level"] for d in net if d["used"])
    out = ["# Scoped hot replay", "",
           "Written %s by eval/scoped_hot.py. Window: local days %s to %s (the whole log). %d sessions with a real "
           "prompt; %d used-signal yeses." % (now, days[0], days[-1], r["sessions"], len(r["uses"])), "",
           "Real prompts: %d. With a task key: %s. With a folder: %s. With a repo identity: %s." % (
               cv["prompts"], share(cv["task"], cv["prompts"]), share(cv["folder"], cv["prompts"]),
               share(cv["repo"], cv["prompts"])), "",
           "Bar: net hit rate >= %.1f%% with >= %d net deliveries across >= %d tasks, median chars <= %d." % (
               100 * BAR, MIN_NET, MIN_TASKS, h.HOT_CHARS), "",
           "Gate injections under this replay's used signal: %s used, %s used by name. Pushed handoff records whose "
           "file still exists: %s." % (share(rp.gate["yes"], rp.gate["judged"]), share(rp.gate["named"], rp.gate["judged"]),
                                       share(cv["pushed_found"], cv["pushed"])), ""] + table(rows) + [
           "", "Passes the bar: %s. Best arm: %s %s." % (
               ", ".join("%s %s" % k for k, m in rows.items() if passes(m)) or "none", *top),
           "", "Cascade, every prompt, net deliveries by level (hits/net): %s." % ", ".join(
               "%s %s" % (l, share(lvl_hit[l], lvl[l])) for l in LEVELS),
           "", "Candidates dropped (all arms): %s." % ", ".join("%s %d" % kv for kv in rp.drops.most_common())]
    if jev:
        out += ["", "## Jev sample (%s %s)" % top, "",
                "\"%s\" %d net deliveries, seed %d, %d new calls. Yes (p >= %.1f): %d of %d; at p >= 0.5: %d. "
                "Used signal yes on the same rows: %d." % (JEV_QUESTION, len(jev), seed, calls, JEV_YES,
                                                            sum(j["p_yes"] >= JEV_YES for j in jev), len(jev),
                                                            sum(j["p_yes"] >= 0.5 for j in jev), sum(j["used"] for j in jev)),
                "", "| Address | Used | Strict | Jev p(yes) |", "|---|---|---|---|"]
        out += ["| %s | %s | %s | %.2f |" % (j["address"], j["used"], j["strict"], j["p_yes"]) for j in jev]
    text = "\n".join(out) + "\n"
    with open(os.path.join(OUT, "numbers.md"), "w") as fh:
        fh.write(text)
    with open(os.path.join(OUT, "deliveries.jsonl"), "w") as fh:
        for (arm, tr), ds in r["deliveries"].items():
            fh.writelines(json.dumps(dict({k: v for k, v in d.items() if k not in ("ask", "path", "prompt")},
                                          arm=arm, trigger=tr)) + "\n" for d in ds)
    print(text)


if __name__ == "__main__":
    main(sys.argv[1:])

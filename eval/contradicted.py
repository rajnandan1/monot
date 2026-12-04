#!/usr/bin/env python3
"""Contradicted memories: does a delivered memory turn out wrong later, and does Monot fix it before it is delivered again?

    python3 eval/contradicted.py candidates [--renamed OLD=NEW ...]   # no model calls
    python3 eval/contradicted.py label [--cap 500] [--misses 60]      # Jev, through judge.ask
    python3 eval/contradicted.py hand-set [--n 20]                    # blind items for the hand check
    python3 eval/contradicted.py report [--renamed OLD=NEW ...]       # numbers.json from the files above

A delivery is a memory that reached Claude: a gate injection or route line (recall.injected), a delivered pick
(deliver), a hot-cache line (hot) or a recall MCP result (mcp recall). Handoff records are left out. The window after a
delivery is the rest of its session plus the next 2 sessions of the same repo (harness.repo_of) that start within 7
days. A candidate is a (memory, delivering session) pair whose window holds a cheap signal tied to the memory:
- correction: a user turn with a correction word that names the memory (its file name or an identifier, harness.IDENT)
  in the turn or in Claude's reply before it, or the first turn after a delivery turn whose reply used the memory;
- tool_error: a failing tool result (is_error, [exit N], <error>, a traceback) whose call or output names the memory;
- forget, flag: an MCP call on the memory; rewrite: a dedupe replace or reconcile of the memory.
Every file goes to ~/.monot/eval/contradicted/; the real data is only read.
"""
import argparse
import functools
import glob
import json
import os
import random
import re
from collections import Counter, defaultdict
from datetime import datetime, timezone

import harness as h
from secret_scan import Scanner

scanner = functools.lru_cache(None)(Scanner)


def scrub(value):
    """value with every secret in its strings redacted, before it goes to Jev or into a file."""
    return scanner().scrub(value)

FROM, TO = "2026-11-04T00:00:00Z", "2026-12-03T23:59:59Z"
NEXT_SESSIONS = 2
NEXT_DAYS = 7
OUT = os.path.join(h.EVAL, "contradicted")
LOG = os.path.join(os.path.dirname(h.EVAL), "log", "monot.jsonl")
ORHOME = os.path.dirname(h.EVAL)
CENT = 0.01  # the sensibility judge skill: one Jev call "costs a fraction of a cent"; judge.py returns no price
MAX_EVIDENCE = 6
CHARS = 700
CORRECTION = re.compile(
    r"^\s*(?:no|nope|nah)\b|\b(?:wrong|incorrect|mistaken?|outdated|out of date|stale|no longer|not anymore|"
    r"not (?:right|correct|true|what i)|that(?:'s| is) not|(?:does|did|do)(?:n't| not) (?:work|exist)|"
    r"you (?:said|assumed)|why did you|still (?:fails|failing|broken)|is broken|was renamed|moved to)\b", re.I)
FAILED = re.compile(r"\[exit [1-9]\d*\]|<error>|Traceback \(most recent call last\)|Exit code [1-9]")
VERDICTS = {
    "contradicted": "the evidence shows the memory's advice or fact was wrong or out of date when it was used: the user "
                    "corrects it, a command or test fails because Claude followed it, code or output Claude reads "
                    "disagrees with it, or Claude removes or rewrites it because it was wrong",
    "confirmed": "the evidence shows the memory's advice or fact held: Claude followed it and it worked, or what Claude "
                 "read agrees with it",
    "not_tested": "the evidence is about something else, or does not show whether the memory was right",
}
KINDS = {
    "user_correction": "the user says the memory's advice or fact is wrong",
    "failed_command": "a command, test or query fails because the memory's advice was followed",
    "code_disagrees": "code, files or output Claude reads disagree with the memory",
    "removed": "Claude forgets, flags or rewrites the memory because it was wrong",
    "none": "none of these",
}


def ms(iso):
    return h.ts_of(iso).timestamp() * 1000


def when(t):
    return datetime.fromtimestamp(t / 1000, timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def deliveries(events, lo, hi):
    """Every memory that reached Claude between lo and hi (ms): dicts with kind, session, at and address."""
    out = []
    for e in events:
        at, ev = e.get("at") or 0, e.get("event")
        if not lo <= at <= hi:
            continue
        if ev == "recall":
            addrs, kind = e.get("injected") or [], "gate"
        elif ev in ("deliver", "hot"):
            addrs, kind = [e.get("memory")], "pick" if ev == "deliver" else "hot"
        elif ev == "mcp" and e.get("tool") == "recall":
            addrs, kind = e.get("addresses") or [], "mcp"
        else:
            continue
        out += [dict(kind=kind, session=e.get("session"), at=at, address=a, prompt_id=e.get("prompt_id"),
                     prompt_hash=e.get("prompt_hash"), started_at=e.get("started_at"))
                for a in addrs if a and "/handoffs/" not in a]
    return out


def changes(events):
    """address -> sorted [(at, how)]: what Monot or Claude did to a memory (rewrite, forget, flag, rot pass)."""
    out = defaultdict(list)
    for e in events:
        ev = e.get("event")
        how = ("rewrite" if ev == "dedupe" and e.get("action") in ("replace", "reconcile") else
               e.get("tool") if ev == "mcp" and e.get("tool") in ("forget", "flag") else
               "rot_pass" if ev == "rot_pass" else None)
        if how and e.get("address"):
            out[e["address"]].append((e["at"], how))
    return {a: sorted(v) for a, v in out.items()}


def renamed_path(address, renamed):
    for old, new in renamed.items():
        if address.startswith(old + "/"):
            return new + address[len(old):]
    return address


def renamed_log(events, renamed):
    """Deliveries and changes from the log, each address under the repo name it has on disk now."""
    every = [dict(d, address=renamed_path(d["address"], renamed)) for d in deliveries(events, 0, float("inf"))]
    changed = defaultdict(list)
    for a, v in changes(events).items():
        changed[renamed_path(a, renamed)] += v
    return every, {a: sorted(v) for a, v in changed.items()}


NONCES = re.compile(r"^<system>authentic event nonces.*?</system>\s*", re.S)


def around(text, tie, width=CHARS // 2):
    """The text near the identifier that tied it to the memory, without a Code Mode nonce header."""
    text = NONCES.sub("", text)
    m = re.search(r"(?<![A-Za-z0-9_-])%s(?![A-Za-z0-9_-])" % re.escape(tie), text)
    if not m:
        return text[:2 * width]
    lo = max(0, m.start() - width)
    return ("..." if lo else "") + text[lo:m.end() + width] + ("..." if m.end() + width < len(text) else "")


def version_at(address, at, renamed=None):
    """The memory file as it stood at 'at' (ms): harness.fact_at for Monot's facts, today's file for a built-in one.
    None when no version exists."""
    path = h.address_path(renamed_path(address, renamed or {}), ORHOME)
    if not address.startswith("builtin/") and at != float("inf"):
        path = h.fact_at(path, datetime.fromtimestamp(at / 1000, timezone.utc))
    return path if os.path.exists(path) else None


def raw_idents(path):
    out = []
    for i in h.IDENT.findall(h.memory_text(path)):
        i = i.strip("\x60").rstrip(".,;:)")
        if len(i) >= 4 and i not in out:
            out.append(i)
    return out


def idents_of(path, address, common=frozenset()):
    """The memory's file name and its distinctive identifiers (harness.IDENT, backticks dropped): 4 characters or
    more, not a plain word, not a home or worktree path, and not in 'common' (the ones many memories share)."""
    keep = lambda i: (re.search(r"[^A-Za-z]", i) and not re.search(r"Users/|workspaces/|^/", i) and i not in common)
    return [address.rsplit("/", 1)[-1]] + [i for i in raw_idents(path) if keep(i)]


def common_idents(paths, share=0.01):
    """Identifiers found in more than 'share' of the memories (at least 3)."""
    df = Counter(i for p in set(paths) for i in raw_idents(p))
    return frozenset(i for i, n in df.items() if n > max(2, share * len(set(paths))))


def names(text, idents):
    """The first identifier the text holds as a whole token, or None."""
    for i in idents:
        if re.search(r"(?<![A-Za-z0-9_-])%s(?![A-Za-z0-9_-])" % re.escape(i), text):
            return i
    return None


def tool_errors(path):
    """Failing tool results of a transcript's main thread: [(ms, tool, call, output)]. harness.scan keeps only Bash
    stdout, and REPL calls carry their exit in the result text."""
    calls, out = {}, []
    with open(path, encoding="utf-8", errors="replace") as fh:
        for line in fh:
            if '"tool_' not in line:
                continue
            try:
                o = json.loads(line)
            except ValueError:
                continue
            if o.get("isSidechain") or not o.get("timestamp"):
                continue
            content = (o.get("message") or {}).get("content")
            for b in content if isinstance(content, list) else []:
                if not isinstance(b, dict):
                    continue
                if b.get("type") == "tool_use":
                    calls[b.get("id")] = (b.get("name"), json.dumps(b.get("input") or {}))
                elif b.get("type") == "tool_result" and b.get("tool_use_id") in calls:
                    c = b.get("content")
                    text = c if isinstance(c, str) else "\n".join(
                        x.get("text", "") for x in c or [] if isinstance(x, dict))
                    if b.get("is_error") or FAILED.search(text):
                        name, call = calls[b["tool_use_id"]]
                        out.append((ms(o["timestamp"]), name, scrub(call)[:2000], scrub(text)[:4000]))
    return out


def follow_ups(s, sessions_by_repo, at):
    """The next NEXT_SESSIONS sessions of the repo of s that start after 'at' and within NEXT_DAYS days of it."""
    hi = at + NEXT_DAYS * 86400000
    later = [x for x in sessions_by_repo.get(s["repo"], ()) if x["sid"] != s["sid"] and at < x["t0"] <= hi]
    return sorted(later, key=lambda x: x["t0"])[:NEXT_SESSIONS]


def turn_at(s, d):
    """The turn a delivery belongs to."""
    if d["kind"] == "gate":
        return h.turn_of(d, s["turns"], queued=s.get("queued", ()))
    if d["kind"] == "pick" and d.get("prompt_id"):
        t = next((t for t in s["turns"] if t.get("prompt_id") == d["prompt_id"]), None)
        if t:
            return t
    before = [t for t in s["turns"] if t["start"].timestamp() * 1000 <= d["at"] + 1000]
    return before[-1] if before else None


def reply_of(t):
    return "\n".join(x for g in t["groups"] for x in g["text"]) + "\n" + "\n".join(json.dumps(i) for _, i in t["tools"])


def signals(d, s, later, idents, changed, errors, version_after=lambda at: None):
    """The cheap signals in a delivery's window, oldest first: dicts with at, where, kind and the excerpt."""
    at, out, t = d["at"], [], turn_at(s, d)
    used = t is not None and names(reply_of(t), idents) is not None
    for rank, x in enumerate([s] + later):
        where = "same session" if rank == 0 else "next session %d" % rank
        real = [u for u in x["turns"] if u["real"]]
        first_after = next((u for u in real if u["start"].timestamp() * 1000 > at), None) if rank == 0 else None
        for u in real:
            u_at = u["start"].timestamp() * 1000
            if u_at <= at or not CORRECTION.search(u["ask"][:2000]):
                continue
            before = h.reply_before(x, u["at"])
            hit = names(u["ask"], idents) or names(before, idents)
            if hit or (u is first_after and used):
                out.append(dict(at=u_at, where=where, kind="correction", session=x["sid"], tie=hit or "used",
                                user=scrub(u["ask"])[:CHARS], assistant_before=scrub(before)[-CHARS:]))
        for e_at, tool, call, text in errors(x):
            hit = e_at > at and (names(call, idents) or names(text, idents))
            if hit:
                out.append(dict(at=e_at, where=where, kind="tool_error", session=x["sid"], tie=hit, tool=tool,
                                call=around(call, hit), result=around(text, hit)))
    end = max([at] + [x["t1"] for x in [s] + later])
    for c_at, how in changed:
        if at < c_at <= end:
            newer = version_after(c_at) if how == "rewrite" else None
            out.append(dict(at=c_at, where="log", kind=how, session=None, tie="address",
                            **({"newer_version": scrub(h.memory_text(newer))[:CHARS]} if newer else {})))
    return sorted(out, key=lambda x: x["at"])


def prune(rows, max_sessions=8):
    """Drops tool_error signals tied by an identifier that ties failing results in more than max_sessions sessions
    (a shared org path, a tool name): it names no one memory. Returns those identifiers."""
    seen = defaultdict(set)
    for r in rows:
        for x in r["signals"]:
            if x["kind"] == "tool_error":
                seen[x["tie"]].add(x["session"])
    generic = {i for i, s in seen.items() if len(s) > max_sessions}
    for r in rows:
        r["signals"] = [x for x in r["signals"] if not (x["kind"] == "tool_error" and x["tie"] in generic)]
    return generic


def fix_after(address, tc, changed, path_now):
    """The first fix after the contradiction time tc: (ms or None, how), or (None, None) when there is none. A
    memory whose file is gone was deleted at an unknown time; a built-in file edited after tc counts at its mtime."""
    for c_at, how in changed:
        if c_at > tc:
            return c_at, how
    if path_now is None:
        return None, "deleted"
    if address.startswith("builtin/"):
        m = os.path.getmtime(path_now) * 1000
        if m > tc:
            return m, "edited"
    else:
        upd = h.front(path_now, "updated").split()
        if len(upd) > 1 and ms(upd[1]) > tc:
            return ms(upd[1]), "updated"
    return None, None


def repeats(address, tc, fix_at, all_deliveries):
    """Deliveries of the memory after tc and before its fix: (count, sessions)."""
    hit = [d for d in all_deliveries if d["address"] == address and d["at"] > tc and (fix_at is None or d["at"] < fix_at)]
    return len(hit), len({d["session"] for d in hit})


def agreement(pairs):
    """pairs of (hand, jev): exact agreement, and agreement on contradicted-or-not."""
    return dict(n=len(pairs), exact=sum(a == b for a, b in pairs),
                contradicted_or_not=sum((a == "contradicted") == (b == "contradicted") for a, b in pairs))


def skip_reason(path, s):
    folder = os.path.basename(os.path.dirname(path))
    cwd = s.get("cwd") or ""
    if folder.startswith("-private-tmp-claude") or cwd.startswith(("/private/tmp/claude-", "/tmp/claude-")):
        return "tmp_claude"
    if "/.monot/eval/" in cwd + "/" or "-monot-eval" in folder:
        return "eval_run"
    if (s.get("entrypoint") or "").startswith("sdk-"):
        return "sdk"
    if h.is_scratch(cwd):
        return "scratch"
    if not [t for t in s["turns"] if t["real"]]:
        return "no_prompt"
    return None


def load_sessions(since_ms):
    """Every transcript touched since since_ms, scanned, with the reason it is left out (or None)."""
    out = {}
    for path in glob.glob(os.path.join(h.PROJECTS, "*", "*.jsonl")):
        if os.path.getmtime(path) * 1000 < since_ms:
            continue
        s = h.scan(path)
        if not s["first"]:
            continue
        s.update(repo=h.repo_of(s["cwd"] or ""), t0=s["first"].timestamp() * 1000, t1=s["last"].timestamp() * 1000,
                 skip=skip_reason(path, s))
        out[s["sid"]] = s
    return out


def write_jsonl(path, rows):
    with open(path, "w") as fh:
        fh.writelines(json.dumps(scrub(r)) + "\n" for r in rows)


def cmd_candidates(args):
    renamed = dict(r.split("=", 1) for r in args.renamed)
    os.makedirs(OUT, exist_ok=True)
    lo, hi = ms(FROM), ms(TO)
    every, changed = renamed_log(h.read(LOG), renamed)
    window = [d for d in every if lo <= d["at"] <= hi]
    sessions = load_sessions(lo - 86400000)
    by_repo = defaultdict(list)
    for s in sessions.values():
        if not s["skip"]:
            by_repo[s["repo"]].append(s)
    err_cache = {}
    errors = lambda x: err_cache.setdefault(x["sid"], tool_errors(x["path"]))
    counts = Counter(deliveries=len(window))
    counts.update("kind_" + d["kind"] for d in window)
    counts.update("scope_" + d["address"].split("/")[0] for d in window)
    first, rows, misses = {}, [], []
    for d in window:
        s = sessions.get(d["session"])
        why = "no_transcript" if s is None else s["skip"]
        if why:
            counts["dropped_" + why] += 1
            continue
        path = version_at(d["address"], d["at"], renamed)
        if path is None:
            counts["dropped_memory_gone"] += 1
            continue
        counts["kept"] += 1
        first.setdefault((d["address"], d["session"]), (d, path))
    common = common_idents([p for _, p in first.values()])
    counts["common_idents"] = len(common)
    counts["pairs"] = len(first)
    counts["memories"] = len({a for a, _ in first})
    every_row = []
    for (address, sid), (d, path) in first.items():
        s = sessions[sid]
        sig = signals(d, s, follow_ups(s, by_repo, d["at"]), idents_of(path, address, common), changed.get(address, ()),
                      errors, lambda at, a=address: version_at(a, at + 1000, renamed))
        every_row.append(dict(id="c" + h.fnv(address + " " + sid)[:10], address=address, session=sid, kind=d["kind"], at=d["at"], version=path,
                              memory=scrub(h.memory_text(path))[:1500], source=h.front(path, "source"), repo=s["repo"],
                              signals=sig))
    generic = prune(every_row)
    counts["generic_ties"] = len(generic)
    for row in every_row:
        (rows if row["signals"] else misses).append(row)
        counts.update("signal_" + k for k in {x["kind"] for x in row["signals"]})
    counts["candidates"] = len(rows)
    counts["candidate_memories"] = len({r["address"] for r in rows})
    write_jsonl(os.path.join(OUT, "candidates.jsonl"), rows)
    write_jsonl(os.path.join(OUT, "no-signal.jsonl"), [dict(r, window=loose_window(r, sessions, by_repo)) for r in
                                                       random.Random(7).sample(misses, min(len(misses), 200))])
    write_jsonl(os.path.join(OUT, "deliveries.jsonl"), every)
    with open(os.path.join(OUT, "counts.json"), "w") as fh:
        json.dump(dict(counts), fh, indent=1, sort_keys=True)
    print(json.dumps(dict(counts), indent=1, sort_keys=True))


def loose_window(r, sessions, by_repo):
    """For the filter's miss rate: the delivery turn's reply and the next 3 user turns of each window session."""
    s = sessions[r["session"]]
    t = turn_at(s, dict(kind=r["kind"], at=r["at"], prompt_id=None, session=r["session"]))
    out = [dict(where="delivery turn", assistant=scrub(reply_of(t))[-CHARS:])] if t else []
    for rank, x in enumerate([s] + follow_ups(s, by_repo, r["at"])):
        real = [u for u in x["turns"] if u["real"] and u["start"].timestamp() * 1000 > r["at"]][:3]
        out += [dict(where="same session" if rank == 0 else "next session %d" % rank, user=scrub(u["ask"])[:CHARS // 2],
                     assistant_before=scrub(h.reply_before(x, u["at"]))[-CHARS // 2:]) for u in real]
    return out[:MAX_EVIDENCE + 1]


def evidence(row):
    if "window" in row:
        return row["window"]
    keep = ("where", "kind", "tie", "user", "assistant_before", "tool", "call", "result", "newer_version")
    out = []
    for x in row["signals"][:MAX_EVIDENCE]:
        e = {k: x[k] for k in keep if k in x}
        if x["kind"] in ("forget", "flag"):
            e["note"] = "Claude called %s on this memory" % x["kind"]
        elif x["kind"] in ("rewrite", "rot_pass"):
            e["note"] = "Monot rewrote this memory (%s)" % x["kind"]
        e["hours_after_delivery"] = round((x["at"] - row["at"]) / 3600000, 1)
        out.append(e)
    return out


def jev_label(row):
    """Jev's verdict and evidence kind for one item. A state the API's firewall refuses is sent once more without
    the tool calls; a second failure is recorded as verdict 'error'."""
    import judge
    try:
        return jev_ask(row, evidence(row))
    except judge.JudgeError:
        try:
            return jev_ask(row, [{k: v for k, v in e.items() if k != "call"} for e in evidence(row)])
        except judge.JudgeError as err:
            return dict(id=row["id"], verdict="error", kind="none", probs=None, error=str(err)[:300])


def jev_ask(row, ev):
    import judge
    state = dict(memory=row["memory"], delivered=dict(at=when(row["at"]), how=row["kind"]), evidence=ev)
    lead = ("A coding assistant received 'memory' at 'delivered.at'. 'evidence' holds excerpts from the rest of that "
            "session and from the next sessions in the same repo, oldest first. ")
    a = judge.ask(scrub(state), dict(
        verdict=dict(type="choice", criteria=VERDICTS, instructions=lead + "What does the evidence show about the "
                     "memory's advice or fact?"),
        kind=dict(type="choice", criteria=KINDS, instructions=lead + "Which kind of evidence bears most on whether the "
                  "memory was right?")))
    pick = lambda q, opts: a[q].get("choice") if a[q].get("choice") in opts else max(
        opts, key=lambda o: (a[q].get("probabilities") or {}).get(o, 0))
    return dict(id=row["id"], verdict=pick("verdict", VERDICTS), kind=pick("kind", KINDS),
                probs=a["verdict"].get("probabilities"))


def cmd_label(args):
    from concurrent.futures import ThreadPoolExecutor
    rows = h.read(os.path.join(OUT, "candidates.jsonl"))
    misses = h.read(os.path.join(OUT, "no-signal.jsonl"))[:args.misses]
    path = os.path.join(OUT, "jev.jsonl")
    done = {r["id"] for r in h.read(path)} if os.path.exists(path) else set()
    todo = [r for r in rows if r["id"] not in done]
    room = args.cap - len(done) - len([r for r in misses if r["id"] not in done])
    sampled = len(todo) > room
    if sampled:
        todo = random.Random(11).sample(todo, max(room, 0))
    todo += [r for r in misses if r["id"] not in done]
    print("labeling %d (sampled: %s), %d done" % (len(todo), sampled, len(done)), flush=True)
    with open(path, "a") as fh, ThreadPoolExecutor(6) as pool:
        for row, got in zip(todo, pool.map(jev_label, todo)):
            fh.write(json.dumps(dict(got, set="no_signal" if "window" in row else "candidate")) + "\n")
            fh.flush()
    with open(os.path.join(OUT, "jev-run.json"), "w") as fh:
        json.dump(dict(calls=len(h.read(path)), sampled=sampled, cap_calls=args.cap), fh)


def contradiction_time(row):
    """When the evidence turned up: the first transcript signal (a correction, a failing result, a forget or flag
    call). Evidence that is only a rewrite surfaced between the delivery and that rewrite, so the delivery."""
    first = next((x for x in row.get("signals") or [] if x["kind"] not in ("rewrite", "rot_pass")), None)
    return first["at"] if first else row["at"]


def status(row, tc, changed, every, renamed):
    """A contradicted memory's fix (ms, how) and its repeats (deliveries, sessions) after tc."""
    fix_at, how = fix_after(row["address"], tc, changed.get(row["address"], ()),
                            version_at(row["address"], float("inf"), renamed))
    n, sessions = repeats(row["address"], tc, fix_at, every)
    return fix_at, how, n, sessions


def cmd_hand_set(args):
    """Blind items: no Jev label in the file. The random agreement sample, the items the bar can count (Jev says
    contradicted, and the memory had no fix and a repeat after the evidence) and the no-signal items Jev says
    contradicted, shuffled together."""
    rows = {r["id"]: r for r in h.read(os.path.join(OUT, "candidates.jsonl")) + h.read(os.path.join(OUT, "no-signal.jsonl"))}
    jev = {r["id"]: r for r in h.read(os.path.join(OUT, "jev.jsonl"))}
    renamed = dict(r.split("=", 1) for r in args.renamed)
    every, changed = renamed_log(h.read(LOG), renamed)
    rng = random.Random(5)
    pool = sorted(i for i in jev if jev[i]["set"] == "candidate")
    agree = rng.sample(pool, min(args.n, len(pool)))
    said = sorted(i for i in jev if jev[i]["verdict"] == "contradicted")
    bar = [i for i in said if jev[i]["set"] == "candidate" and
           (lambda st: st[1] is None and st[2] > 0)(status(rows[i], contradiction_time(rows[i]), changed, every, renamed))]
    missed = [i for i in said if jev[i]["set"] == "no_signal"]
    ids = sorted(set(agree) | set(bar) | set(missed))
    rng.shuffle(ids)
    write_jsonl(os.path.join(OUT, "hand-todo.jsonl"),
                [dict(id=i, memory=rows[i]["memory"], delivered=when(rows[i]["at"]), how=rows[i]["kind"],
                      evidence=evidence(rows[i])) for i in ids])
    with open(os.path.join(OUT, "hand-set.json"), "w") as fh:
        json.dump(dict(agreement_sample=agree, bar=bar, no_signal=missed), fh)
    print("%d items" % len(ids))


def cmd_report(args):
    rows = {r["id"]: r for r in h.read(os.path.join(OUT, "candidates.jsonl")) + h.read(os.path.join(OUT, "no-signal.jsonl"))}
    jev = {r["id"]: r for r in h.read(os.path.join(OUT, "jev.jsonl"))}
    hand = {r["id"]: r for r in h.read(os.path.join(OUT, "hand.jsonl"))}
    hs = json.load(open(os.path.join(OUT, "hand-set.json")))
    counts = json.load(open(os.path.join(OUT, "counts.json")))
    renamed = dict(r.split("=", 1) for r in args.renamed)
    every, changed = renamed_log(h.read(LOG), renamed)
    sample = [(hand[i]["verdict"], jev[i]["verdict"]) for i in hs["agreement_sample"] if i in hand]
    flagged = [(hand[i]["verdict"], jev[i]["verdict"]) for i in hs["bar"] + hs["no_signal"] if i in hand]
    def memories(labels):
        per = {}
        for i, r in sorted(rows.items(), key=lambda kv: kv[1]["at"]):
            if labels.get(i, {}).get("verdict") != "contradicted" or r["address"] in per:
                continue
            tc = labels[i].get("at") or contradiction_time(r)
            fix_at, how, n, sess = status(r, tc, changed, every, renamed)
            per[r["address"]] = dict(id=i, tc=tc, fix_at=fix_at, how=how, repeats=n, repeat_sessions=sess,
                                     hours_to_fix=round((fix_at - tc) / 3600000, 1) if fix_at else None,
                                     source_contradicted=labels[i].get("source_contradicted"),
                                     scope=r["address"].split("/")[0])
        return per

    def summary(per):
        return dict(contradicted_memories=len(per), fixed=sum(1 for p in per.values() if p["how"]),
                    fixed_how=dict(Counter(p["how"] for p in per.values() if p["how"])),
                    unfixed_with_repeat=sum(1 for p in per.values() if not p["how"] and p["repeats"]),
                    unfixed_no_repeat=sum(1 for p in per.values() if not p["how"] and not p["repeats"]),
                    fixed_after_repeat=sum(1 for p in per.values() if p["how"] and p["repeats"]),
                    hours_to_fix=sorted(p["hours_to_fix"] for p in per.values() if p["hours_to_fix"] is not None),
                    source_contradicted=sum(1 for p in per.values() if p["source_contradicted"]))

    per = memories(hand)
    jev_per = memories({i: j for i, j in jev.items() if j["set"] == "candidate"})
    verdicts = Counter("%s/%s" % (j["set"], j["verdict"]) for j in jev.values())
    jev_c = [i for i in jev if jev[i]["verdict"] == "contradicted" and jev[i]["set"] == "candidate"]
    out = dict(counts=counts, jev_calls=len(jev), jev_dollars_upper=round(len(jev) * CENT, 2), jev_verdicts=dict(verdicts),
               jev_contradicted_memories=len({rows[i]["address"] for i in jev_c}), hand_items=len(hand),
               agreement_sample=agreement(sample), agreement_jev_contradicted=agreement(flagged),
               hand=summary(per), jev=summary(jev_per), per_memory=list(per.values()),
               jev_kinds=dict(Counter(jev[i]["kind"] for i in jev_c)),
               candidates_labeled=sum(1 for j in jev.values() if j["set"] == "candidate"),
               candidate_memories_labeled=len({rows[i]["address"] for i in jev if jev[i]["set"] == "candidate"}))
    with open(os.path.join(OUT, "numbers.json"), "w") as fh:
        json.dump(out, fh, indent=1)
    print(json.dumps({k: v for k, v in out.items() if k != "per_memory"}, indent=1))


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    for name in ("candidates", "report"):
        sub.add_parser(name).add_argument("--renamed", action="append", default=[], metavar="OLD=NEW")
    lab = sub.add_parser("label")
    lab.add_argument("--cap", type=int, default=500, help="Jev calls; at the 1-cent ceiling per call, $5")
    lab.add_argument("--misses", type=int, default=60, help="deliveries with no signal, labeled for the filter's miss rate")
    hand = sub.add_parser("hand-set")
    hand.add_argument("--n", type=int, default=20)
    hand.add_argument("--renamed", action="append", default=[], metavar="OLD=NEW")
    args = p.parse_args(argv)
    dict(candidates=cmd_candidates, label=cmd_label, report=cmd_report, **{"hand-set": cmd_hand_set})[args.cmd](args)


if __name__ == "__main__":
    main()

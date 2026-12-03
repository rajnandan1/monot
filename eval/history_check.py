#!/usr/bin/env python3
"""Does the `history` MCP tool find what a session needed? Measured against the eval set, never the live home.

    python3 eval/history_check.py [--binary target/release/monot] [--ref RUN]

The binary runs as `monot mcp` over stdio with MONOT_HOME set to a copy of ~/.monot (eval/ left out) and HOME set to
an as-of world: a folder whose .claude/projects holds each transcript's lines from before time T, so a search sees
only what was on disk when the later session (or the case's prompt) started. A transcript that ended before T is a
hard link to the real file; one still running at T is a copy of its lines before T. The real files are only read.

1. Handoff pairs (pairs.jsonl, the reference run's 76 measured pairs): the later session's first real prompt, turned
   into a query by query_of(), searched with T = the later session's start. recall@5: the earlier session is among the
   top 5 hits. Identifiers: the pair's final-state identifiers found in the top 5 hits or in a read of the top hit.
2. Misses (the reference run's useful candidates that the gate did not inject): the case prompt searched with T = the
   prompt's time, the case's own session left out; found when a top-5 hit or a read of one holds an identifier of
   the memory's recall line that the prompt lacks.
3. Cost: each search is run twice, cold (it indexes the lines new since the last T) and warm.

Each search runs in the repo scope the binary resolves (no `all`) and with `all = true`. The server's folder is a
stand-in whose .git/config names the repo identity the harness gives the later session's folder, because many of
those worktrees are deleted. Writes rows.jsonl and report.md to ~/.monot/eval/history/.
"""
import argparse
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone

import harness as h

K = 5
MAX_TERMS = 12
REF = "2026-10-07T105458Z"
STAMP = re.compile(rb'"timestamp":\s*"([^"]+)"')
HIT = re.compile(r"^(\S+) turn (\d+) \S+ .+?(?: skip (\d+))?: (.*)$")
STOP = set("""about above after again against also among anything around away back because been before being below
between both but came come could does doing done down during each else even every from further give going gone good
have having here hers into just keep know like look made make many maybe might more most much must need next none
okay only other ours over please really right same says should show some such sure take tell than that thats their
them then there these they thing things think this those though through just very want wants well were what whats
when where which while will with within without would yeah your yours""".split())


def query_of(prompt):
    """The query rule, applied the same way to every prompt: the prompt's identifiers (harness.IDENT, backticks
    dropped) in order, then its words of 4 or more letters outside STOP, lower-cased, each once, cut at MAX_TERMS
    terms. A slash command's own name is dropped and its arguments kept."""
    text = re.sub(r"^/\S+", " ", prompt.strip())
    out = []
    for i in h.IDENT.findall(text):
        i = i.strip("`")
        if i not in out:
            out.append(i)
    for w in re.findall(r"[A-Za-z][\w-]*", h.IDENT.sub(" ", text)):
        w = w.lower().strip("-_")
        if len(w) >= 4 and w not in STOP and w not in out:
            out.append(w)
    return " ".join(out[:MAX_TERMS])


def parse_hits(text):
    """A search reply's hits: session, turn and skip, in rank order."""
    out = []
    for line in text.splitlines():
        m = HIT.match(line)
        if m:
            out.append(dict(session=m.group(1), turn=int(m.group(2)), skip=int(m.group(3) or 0), snippet=m.group(4)))
    return out


def stamps(path):
    """The first and last timestamp of a transcript, as UTC datetimes, or (None, None)."""
    lo = hi = None
    with open(path, "rb") as fh:
        for line in fh:
            m = STAMP.search(line[:400]) or STAMP.search(line)
            if m:
                t = h.ts_of(m.group(1).decode())
                lo, hi = min(lo or t, t), max(hi or t, t)
    return lo, hi


def cut_at(path, t):
    """Bytes of the transcript before its first line stamped at or after t: the prefix on disk at time t."""
    n = 0
    with open(path, "rb") as fh:
        for line in fh:
            m = STAMP.search(line[:400]) or STAMP.search(line)
            if m and h.ts_of(m.group(1).decode()) >= t:
                break
            n += len(line)
    return n


class World:
    """A HOME whose .claude/projects is the real one as of a time. A path in it is replaced, never written through,
    so a hard link to a real transcript is never opened for writing."""

    def __init__(self, root, files):
        self.root, self.files, self.state = root, files, {}

    def path(self, src):
        return os.path.join(self.root, ".claude", "projects", os.path.basename(os.path.dirname(src)), os.path.basename(src))

    def at(self, t, drop=()):
        for src, (lo, hi) in self.files.items():
            dst, sid = self.path(src), os.path.basename(src)[:-6]
            want = None if lo is None or lo >= t or sid in drop else "link" if hi < t else cut_at(src, t)
            if want == 0:
                want = None
            if self.state.get(dst) == want:
                continue
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            if want is None:
                os.unlink(dst)
            else:
                part = dst + ".part"
                if want == "link":
                    os.link(src, part)
                else:
                    with open(src, "rb") as a, open(part, "wb") as b:
                        b.write(a.read(want))
                os.replace(part, dst)
            if want is None:
                self.state.pop(dst, None)
            else:
                self.state[dst] = want


class Server:
    """`monot mcp` over stdio, one JSON-RPC message per line."""

    def __init__(self, binary, env, folder):
        self.p = subprocess.Popen([binary, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                  env=env, cwd=folder, text=True)
        self.n = 0
        self.rpc("initialize", dict(protocolVersion="2025-03-26", capabilities={},
                                    clientInfo=dict(name="history-check", version="1")))
        self.send(dict(jsonrpc="2.0", method="notifications/initialized"))

    def send(self, msg):
        self.p.stdin.write(json.dumps(msg) + "\n")
        self.p.stdin.flush()

    def rpc(self, method, params):
        self.n += 1
        self.send(dict(jsonrpc="2.0", id=self.n, method=method, params=params))
        while True:
            line = self.p.stdout.readline()
            if not line:
                raise RuntimeError("monot mcp closed its output")
            msg = json.loads(line)
            if msg.get("id") == self.n:
                return msg

    def history(self, **args):
        """The reply text, whether it is an error, and the round trip in ms."""
        t0 = time.monotonic()
        msg = self.rpc("tools/call", dict(name="history", arguments=args))
        ms = (time.monotonic() - t0) * 1000
        r = msg.get("result") or {}
        text = "\n".join(c.get("text", "") for c in r.get("content") or [])
        return text or json.dumps(msg.get("error")), bool(r.get("isError") or msg.get("error")), ms

    def close(self):
        self.p.stdin.close()
        self.p.wait(timeout=30)
        self.p.stdout.close()


def stand_in(root, identity):
    """A folder whose .git/config names the repo identity, so the server resolves that repo; None for a local repo."""
    if not identity or identity.startswith("local"):
        return None
    folder = os.path.join(root, "folders", re.sub(r"[^\w.-]", "_", identity))
    os.makedirs(os.path.join(folder, ".git"), exist_ok=True)
    with open(os.path.join(folder, ".git", "config"), "w") as fh:
        fh.write('[remote "origin"]\n\turl = https://%s.git\n' % identity)
    return folder


def misses(cases, results, labels):
    """The reference run's misses at the binary's gate: (case, candidate) pairs labeled useful and not injected."""
    out = []
    for c, r in zip(cases, results):
        inj = set(r["injected"])
        for x in r["candidates"]:
            if labels.get((c["id"], x["address"], x["text_hash"])) == "useful" and x["address"] not in inj:
                out.append((c, r, x))
    return out


def lookup(srv, query, scope, reads):
    """One search in a scope, cold then warm, and reads of the top `reads` hits."""
    args = dict(query=query, k=K, **({"all": True} if scope == "all" else {}))
    text, err, cold = srv.history(**args)
    text2, _, warm = srv.history(**args)
    hits = [] if err else parse_hits(text2)
    windows, read_ms = [], []
    for x in hits[:reads]:
        body, rerr, ms = srv.history(session=x["session"], **{"from": x["turn"]}, skip=x["skip"])
        windows.append("" if rerr else body)
        read_ms.append(ms)
    return dict(error=text if err else None, hits=hits, search=text2, windows=windows, cold_ms=cold, warm_ms=warm,
                read_ms=read_ms, search_chars=len(text2), read_chars=[len(w) for w in windows])


def wilson_rate(k, n):
    return h.rate(k, n) if n else "n/a"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=h.BINARY)
    ap.add_argument("--ref", default=REF)
    args = ap.parse_args()
    out_dir = os.path.join(h.EVAL, "history")
    os.makedirs(out_dir, exist_ok=True)
    work = tempfile.mkdtemp(prefix="monot-history-")
    home, world_root = os.path.join(work, "monot"), os.path.join(work, "user")
    subprocess.run(["rsync", "-a", "--exclude", "/eval", os.path.expanduser("~/.monot/"), home + "/"], check=True)
    for f in ("history.db", "history.db-wal", "history.db-shm"):
        if os.path.exists(os.path.join(home, f)):
            os.unlink(os.path.join(home, f))
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "MONOT"))}
    env.update(HOME=world_root, MONOT_HOME=home, CLAUDE_CODE_SESSION_ID="history-check")

    sessions, _ = h.load()
    by_sid = {s["sid"]: s for s in sessions}
    paths = sorted(p for d in os.listdir(h.PROJECTS) if os.path.isdir(os.path.join(h.PROJECTS, d))
                   for p in [os.path.join(h.PROJECTS, d, f) for f in os.listdir(os.path.join(h.PROJECTS, d))]
                   if p.endswith(".jsonl"))
    world = World(world_root, {p: stamps(p) for p in paths})

    pairs = []
    for p in h.read(os.path.join(h.EVAL, "pairs.jsonl")):
        S, E = by_sid.get(p["new"]), by_sid.get(p["earlier"])
        if not h.still_a_pair(p, by_sid) or not sum(map(len, p["final_state"].values())) or S is None \
                or S["instructions"] is None:
            continue
        pairs.append(dict(kind="pair", id=p["id"], t=S["first"], drop=(), prompt=S["real"][0]["ask"], pair=p,
                          identity=h.identity(S["cwd"])[1], ended=E is not None and E["last"] < S["first"]))
    run = os.path.join(h.EVAL, "runs", args.ref)
    cases = h.read(os.path.join(h.EVAL, "cases.jsonl"))
    results = h.read(os.path.join(run, "results.jsonl"))
    labels = h.load_labels(os.path.join(h.EVAL, "labels.jsonl"))
    missed = misses(cases, results, labels)
    items = pairs + [dict(kind="miss", id="%s %s" % (c["id"], x["address"]), t=h.ts_of(c["at"]), drop={c["session"]},
                          prompt=c["prompt"], case=c, result=r, cand=x, identity=c["repo"]) for c, r, x in missed]
    items.sort(key=lambda i: i["t"])

    rows = []
    for n, it in enumerate(items, 1):
        world.at(it["t"], it["drop"])
        query = query_of(it["prompt"])
        folder = stand_in(work, it["identity"])
        row = dict(kind=it["kind"], id=it["id"], query_terms=len(query.split()), folder=bool(folder))
        reads = 1 if it["kind"] == "pair" else K
        for scope in ("repo", "all"):
            if not query or (scope == "repo" and not folder):
                row[scope] = None
                continue
            srv = Server(args.binary, dict(env, CLAUDE_PROJECT_DIR=folder or work), folder or work)
            try:
                got = lookup(srv, query, scope, reads)
            finally:
                srv.close()
            sids = [x["session"] for x in got["hits"]]
            res = dict(error=got["error"], hits=len(sids), cold_ms=got["cold_ms"], warm_ms=got["warm_ms"],
                       read_ms=got["read_ms"], search_chars=got["search_chars"], read_chars=got["read_chars"],
                       future=sum(1 for s in sids if s in it["drop"]))
            if it["kind"] == "pair":
                p, S, E = it["pair"], by_sid[it["pair"]["new"]], by_sid.get(it["pair"]["earlier"])
                folders = [S["cwd"]] + ([E["cwd"]] if E else [])
                roots = {h.git_dirs(f)[0] or f for f in folders}
                shown = h.found_in(got["search"] + "\n" + "\n".join(got["windows"]), roots, folders)
                asked = h.found_in(it["prompt"], roots, folders)
                ids = [(c, i) for c, v in p["final_state"].items() for i in v]
                res.update(rank=sids.index(p["earlier"]) + 1 if p["earlier"] in sids else None,
                           ids=len(ids), found=sum(h.present(c, i, shown) for c, i in ids),
                           new_ids=sum(not h.present(c, i, asked) for c, i in ids),
                           new_found=sum(h.present(c, i, shown) and not h.present(c, i, asked) for c, i in ids),
                           future=sum(1 for s in sids if s == p["new"]))
            else:
                path = it["result"]["memories"].get(it["cand"]["address"])
                idents = set(h.line_idents(path)) - set(h.IDENT.findall(it["prompt"])) if path and os.path.exists(path) else None
                res.update(idents=None if idents is None else len(idents))
                if idents:
                    per_hit = [got["hits"][k]["snippet"] + "\n" + (got["windows"][k] if k < len(got["windows"]) else "")
                               for k in range(len(got["hits"]))]
                    res.update(found=any(any(i in t for i in idents) for t in per_hit),
                               found_all=any(all(i in t for i in idents) for t in per_hit))
            row[scope] = res
        if it["kind"] == "pair":
            row.update(ended=it["ended"], rule=it["pair"]["rule"])
        else:
            pk = {x["address"] for x in it["result"].get("picked") or []}
            row.update(picked=it["cand"]["address"] in pk)
        rows.append(row)
        print("%d/%d %s %s" % (n, len(items), it["kind"], json.dumps({s: row[s] and {k: row[s].get(k) for k in ("hits", "rank", "found")} for s in ("repo", "all")})), flush=True)

    empty = {}
    db = sqlite3.connect(os.path.join(home, "history.db"))
    for sid, ident in db.execute("SELECT session, identity FROM files"):
        empty[sid] = not ident
    db.close()
    with open(os.path.join(out_dir, "rows.jsonl"), "w") as fh:
        fh.writelines(json.dumps(r) + "\n" for r in rows)
    write_report(out_dir, rows, pairs, empty, args, run)
    shutil.rmtree(work)


def pctl(values, q):
    return "%.0f" % h.pct(values, q) if values else "n/a"


def write_report(out_dir, rows, pairs, empty, args, run):
    P = [r for r in rows if r["kind"] == "pair"]
    M = [r for r in rows if r["kind"] == "miss"]
    earlier = {p["id"]: p["pair"]["earlier"] for p in pairs}

    def at5(scope, subset):
        return wilson_rate(sum(1 for r in subset if r[scope] and r[scope].get("rank")), len(subset))

    def found(scope, key="found"):
        judged = [r for r in M if r[scope] and r[scope].get("idents")]
        return wilson_rate(sum(1 for r in judged if r[scope].get(key)), len(M)), len(judged)

    ended = [r for r in P if r["ended"]]
    all_ids = sum(r["all"]["ids"] for r in P if r["all"])
    new_ids = sum(r["all"]["new_ids"] for r in P if r["all"])
    no_ident = sum(1 for r in P if empty.get(earlier[r["id"]]))
    calls = [r[s] for r in rows for s in ("repo", "all") if r[s]]
    cold = [c["cold_ms"] for c in calls]
    warm = [c["warm_ms"] for c in calls]
    reads = [m for c in calls for m in c["read_ms"]]
    schars = [c["search_chars"] for c in calls]
    rchars = [x for c in calls for x in c["read_chars"]]
    errors = sorted({c["error"][:80] for c in calls if c["error"]})
    future = sum(c["future"] for c in calls)
    lines = [
        "# History tool check, %s" % datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
        "",
        "Binary `%s` (`monot mcp` over stdio), home a copy of ~/.monot without eval/, transcripts as of each "
        "later session's start. Memory recall's numbers come from the reference run `%s`." % (args.binary, os.path.basename(run)),
        "",
        "Query rule (query_of): the prompt's identifiers, then its words of 4 or more letters outside a stop list, "
        "at most %d terms. Searches ask for k = %d hits." % (MAX_TERMS, K),
        "",
        "| Measure | history, repo scope | history, all = true | memory recall (reference run) |",
        "|---|---|---|---|",
        "| recall@5, %d handoff pairs | %s | %s | push by prompt 3 in 76 of 76 pairs |" % (len(P), at5("repo", P), at5("all", P)),
        "| recall@5, %d pairs whose earlier session had ended | %s | %s | |" % (len(ended), at5("repo", ended), at5("all", ended)),
        "| final-state identifiers in the top 5 hits or the top hit's read | %s | %s | carried by the record 91%% (416/456), built-in 27%% (123/456) |" % (
            wilson_rate(sum(r["repo"]["found"] for r in P if r["repo"]), all_ids),
            wilson_rate(sum(r["all"]["found"] for r in P if r["all"]), all_ids)),
        "| same, only identifiers the first prompt does not name | %s | %s | |" % (
            wilson_rate(sum(r["repo"]["new_found"] for r in P if r["repo"]), new_ids),
            wilson_rate(sum(r["all"]["new_found"] for r in P if r["all"]), new_ids)),
        "| misses found (a top-5 hit or its read holds an identifier of the memory's line), %d misses | %s | %s | 0 of %d injected at the gate; %d picked |" % (
            len(M), found("repo")[0], found("all")[0], len(M), sum(r["picked"] for r in M)),
        "| misses found with every identifier in one hit | %s | %s | |" % (found("repo", "found_all")[0], found("all", "found_all")[0]),
        "",
        "- Misses with no identifier left to look for (none in the line beyond the prompt's, or the file is gone): %d." % (
            sum(1 for r in M if not (r["all"] and r["all"].get("idents")))),
        "- Pairs whose earlier session has an empty repo identity in the cache (deleted worktree, no queue entry), "
        "so a repo-scope search cannot return it: %d of %d." % (no_ident, len(P)),
        "- Pairs or misses with no stand-in folder (local repo): %d. Empty queries: %d." % (
            sum(1 for r in rows if not r["folder"]), sum(1 for r in rows if not r["query_terms"])),
        "- Hits from the later session itself or a left-out session (must be 0): %d." % future,
        "- Tool errors: %s." % ("; ".join(errors) or "none"),
        "",
        "## Cost",
        "",
        "Round trip of one tool call to a running server, process start left out, over %d searches." % len(calls),
        "",
        "| Call | p50 | worst |",
        "|---|---|---|",
        "| search, cold (indexes the lines new since the last search) | %s ms | %s ms |" % (pctl(cold, 0.5), pctl(cold, 1.0)),
        "| search, warm | %s ms | %s ms |" % (pctl(warm, 0.5), pctl(warm, 1.0)),
        "| read | %s ms | %s ms |" % (pctl(reads, 0.5), pctl(reads, 1.0)),
        "| characters per search reply | %s | %s |" % (pctl(schars, 0.5), pctl(schars, 1.0)),
        "| characters per read reply | %s | %s |" % (pctl(rchars, 0.5), pctl(rchars, 1.0)),
        "",
        "First cold search, which indexes every transcript in its scope up to its time: repo scope %s ms, all = true %s ms." % (
            next(("%.0f" % r["repo"]["cold_ms"] for r in rows if r["repo"]), "n/a"),
            next(("%.0f" % r["all"]["cold_ms"] for r in rows if r["all"]), "n/a")),
        "",
        "## Bar",
        "",
    ]
    for scope in ("repo", "all"):
        k5 = sum(1 for r in P if r[scope] and r[scope].get("rank"))
        fm = sum(1 for r in M if r[scope] and r[scope].get("found"))
        ok = (P and k5 / len(P) >= 0.5) or (M and fm * 4 >= len(M))
        lines.append("- %s: recall@5 %d of %d, misses found %d of %d: %s." % (
            "Repo scope" if scope == "repo" else "all = true", k5, len(P), fm, len(M), "pass" if ok else "fail"))
    with open(os.path.join(out_dir, "report.md"), "w") as fh:
        fh.write("\n".join(lines) + "\n")
    print("\n".join(lines) + "\n\nwritten to %s/report.md" % out_dir)


if __name__ == "__main__":
    sys.exit(main())

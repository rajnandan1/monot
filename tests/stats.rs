#![recursion_limit = "256"]

mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// UTC+05:30 all year, so a line at 20:00 UTC counts on the next local day.
const TZ: &str = "Asia/Kolkata";

const FIELDS: [&str; 46] = [
    "day", "written_at", "versions", "sessions", "prompts", "searched", "prompt_skips", "injections",
    "identifier_rule", "echoes", "used_signal", "hook_ms", "index_size", "pick_jobs", "picks", "pick_skips",
    "picks_delivered", "pick_drops", "picks_used", "pick_cost", "pick_ms", "pushes", "right_pushes", "late_pushes",
    "push_used",
    "extraction_runs", "facts", "suggestions", "strikes", "failed_sessions", "stops", "extraction_cost",
    "extraction_ms", "redactions", "own_tool_calls", "update_check", "errors", "added_tokens", "cached_input", "models",
    "hot_delivered", "hot_used", "grep_delivered", "grep_used", "model_tokens", "typed",
];

/// A made-up user home: `HOME` is `root`, the Monot home is `root/.monot`.
struct Home {
    root: PathBuf,
}

impl Drop for Home {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

impl Home {
    fn new(name: &str) -> Home {
        let root = std::env::temp_dir().join(format!("monot-stats-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".monot/log")).unwrap();
        Home { root }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn append(&self, rel: &str, lines: &[Value]) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    fn log(&self, lines: &[Value]) {
        self.append(".monot/log/monot.jsonl", lines);
    }

    fn transcript(&self, sid: &str, lines: &[Value]) {
        self.append(&format!(".claude/projects/-w-app/{sid}.jsonl"), lines);
    }

    fn put(&self, rel: &str, text: impl AsRef<[u8]>) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn job(&self) {
        let status = Command::new(env!("CARGO_BIN_EXE_monot"))
            .args(["stats", "--job"])
            .clean_env()
            .env("HOME", &self.root)
            .env("MONOT_HOME", self.path(".monot"))
            .env("TZ", TZ)
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Lets the next job run inside the 24 hours.
    fn again(&self) {
        let _ = fs::remove_file(self.path(".monot/stats/state.json"));
    }

    fn text(&self) -> String {
        fs::read_to_string(self.path(".monot/stats/daily.jsonl")).unwrap_or_default()
    }

    fn rows(&self) -> Vec<Value> {
        self.text().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn row(&self, day: &str) -> Value {
        self.rows().into_iter().find(|r| r["day"] == day).unwrap_or_else(|| panic!("no row for {day}"))
    }

    fn stats_text(&self, args: Value) -> String {
        self.tool_text("stats", args)
    }

    /// A tool's text for these arguments, from `monot mcp` over stdio.
    fn tool_text(&self, name: &str, args: Value) -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_monot"))
            .arg("mcp")
            .clean_env()
            .env("HOME", &self.root)
            .env("MONOT_HOME", self.path(".monot"))
            .env("TZ", TZ)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut reply = |id: u64| {
            out.by_ref().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap()).find(|v| v["id"] == id).unwrap()
        };
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}});
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": hello})).unwrap();
        reply(1);
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
        let call = json!({"name": name, "arguments": args});
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": call})).unwrap();
        let text = reply(2)["result"]["content"][0]["text"].as_str().unwrap().to_string();
        drop(stdin);
        child.wait().unwrap();
        text
    }
}

/// `2026-01-10T08:00:00Z` or `2026-01-10T08:00:00.250Z` in ms since 1970.
fn ms(iso: &str) -> u64 {
    let n = |r: std::ops::Range<usize>| iso[r].parse::<i64>().unwrap();
    let (y, m, d) = (n(0..4), n(5..7), n(8..10));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    let frac = iso.get(20..23).and_then(|f| f.parse::<i64>().ok()).unwrap_or(0);
    ((days * 86400 + n(11..13) * 3600 + n(14..16) * 60 + n(17..19)) * 1000 + frac) as u64
}

fn iso(ms: u64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp((ms / 1000) as i64).unwrap();
    let (month, day) = (u8::from(t.month()), t.day());
    format!("{}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", t.year(), t.hour(), t.minute(), t.second())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn with(mut line: Value, extra: Value) -> Value {
    line.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    line
}

fn at(iso: &str, line: Value) -> Value {
    with(line, json!({"at": ms(iso)}))
}

/// A `recall` line of a prompt that started at `iso` and took `took` ms, with `extra` fields.
fn recall(iso: &str, sid: &str, took: u64, extra: Value) -> Value {
    recall_at(ms(iso), sid, took, extra)
}

fn recall_at(start: u64, sid: &str, took: u64, extra: Value) -> Value {
    let line = json!({"event": "recall", "session": sid, "started_at": start, "ended_at": start + took,
                      "prompt_hash": "0", "injected": [], "at": start + took + 1});
    with(line, extra)
}

/// The fields of a gate injection of `address` on a prompt with this text.
fn injected(prompt: &str, address: &str, extra: Value) -> Value {
    with(json!({"prompt_hash": fnv(prompt), "candidates": [{"address": address}], "injected": [address]}), extra)
}

/// A gate injection on a prompt at `start`, and the transcript of a turn that uses it.
fn used_injection(start: u64, sid: &str) -> Value {
    recall_at(start, sid, 30, injected("go", "app/m1", json!({"identifiers": {"app/m1": ["KEY-42"]}})))
}

fn used_turn(start: u64) -> [Value; 2] {
    [user(&iso(start + 1000), "go", json!({})), said(&iso(start + 5000), "KEY-42 it is")]
}

fn fnv(text: &str) -> String {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{h:016x}")
}

fn user(iso: &str, text: &str, extra: Value) -> Value {
    with(json!({"type": "user", "timestamp": iso, "message": {"content": text}}), extra)
}

fn said(iso: &str, text: &str) -> Value {
    json!({"type": "assistant", "timestamp": iso, "message": {"content": [{"type": "text", "text": text}]}})
}

fn tool(iso: &str, name: &str, input: Value) -> Value {
    json!({"type": "assistant", "timestamp": iso,
           "message": {"content": [{"type": "tool_use", "id": iso, "name": name, "input": input}]}})
}

fn without_written_at(mut row: Value) -> Value {
    row.as_object_mut().unwrap().remove("written_at");
    row
}

/// The `typed` block of a day with no transcript.
fn no_typed() -> Value {
    let none = json!({"yes": 0, "judged": 0});
    json!({"prompts": 0, "injections": 0, "used_signal": none, "picks_delivered": 0, "picks_used": none, "push_used": {}})
}

#[test]
fn each_local_day_with_log_lines_gets_one_row_of_counts() {
    let h = Home::new("counts");
    h.log(&[
        at("2026-01-08T10:00:00Z", json!({"event": "skipped", "session": "D", "reason": "notification"})),
        at("2026-01-09T19:00:00Z", json!({"event": "update", "step": "binary", "result": "updated", "from": "0.8.0", "to": "0.9.0", "reason": ""})),
        at("2026-01-09T19:00:05Z", json!({"event": "update", "step": "plugin", "result": "updated", "from": "0.8.0", "to": "0.9.0", "reason": ""})),
        at("2026-01-09T20:00:00Z", json!({"event": "skipped", "session": "A", "reason": "notification"})),
        at("2026-01-09T20:00:01Z", json!({"event": "skipped", "session": "A", "reason": "notification"})),
        recall("2026-01-09T20:01:00Z", "A", 40, json!({"candidates": [], "index_size": 100, "via": {}, "echoes": []})),
        at("2026-01-09T20:01:01Z", json!({"event": "pushed", "session": "A", "address": "app/handoffs/feat--x", "how": "settle"})),
        at("2026-01-09T20:01:02Z", json!({"event": "pushed", "session": "A", "address": "lib/handoffs/feat--y", "how": "sibling"})),
        recall("2026-01-09T20:02:00Z", "A", 60, json!({"candidates": [{"address": "app/m1"}, {"address": "app/m2"}],
            "injected": ["app/m1"], "index_size": 120, "via": {"app/m1": "identifier"}, "echoes": ["app/m2"]})),
        at("2026-01-09T20:03:00Z", json!({"event": "skipped", "session": "B", "reason": "short"})),
        recall("2026-01-09T20:03:00Z", "B", 10, json!({})),
        at("2026-01-09T20:04:00Z", json!({"event": "skipped", "session": "B", "reason": "empty-args"})),
        at("2026-01-09T20:05:00Z", json!({"event": "pick", "session": "A", "prompt_id": "p1", "cost": 0.25, "memory": "app/m1", "skip": null, "ms": 3000})),
        at("2026-01-09T20:05:01Z", json!({"event": "pick", "session": "A", "prompt_id": "p2", "cost": 0.5, "memory": null, "skip": "too_big", "ms": 1000})),
        at("2026-01-09T20:05:02Z", json!({"event": "pick", "session": "A", "prompt_id": "p3", "cost": 0.125, "memory": "app/m3", "skip": "rot", "ms": 2000})),
        at("2026-01-09T20:05:03Z", json!({"event": "deliver", "session": "A", "prompt_id": "p1", "ms": 1, "memory": "app/m1"})),
        at("2026-01-09T20:05:04Z", json!({"event": "pick_drop", "session": "A", "prompt_id": "p2", "memory": null, "reason": "late"})),
        at("2026-01-09T20:05:05Z", json!({"event": "pick_drop", "session": "A", "prompt_id": "p4", "memory": "app/m1", "reason": "ledger"})),
        at("2026-01-09T20:06:00Z", json!({"event": "extract", "session": "A", "from": 0, "to": 100, "proposed": 6, "new": 3, "replaced": 1,
            "skipped": 2, "dropped": {"secret": 1}, "suggestions": 1, "cost": 0.5, "ms": 20000})),
        at("2026-01-09T20:06:01Z", json!({"event": "dedupe", "session": "A", "action": "new"})),
        at("2026-01-09T20:06:02Z", json!({"event": "extract", "session": "A", "strike": "invalid json", "strikes": 1, "failed": false})),
        at("2026-01-09T20:06:03Z", json!({"event": "extract", "session": "A", "strike": "invalid json", "strikes": 2, "failed": true})),
        at("2026-01-09T20:06:04Z", json!({"event": "extract", "session": "A", "stop": "curl exit 6"})),
        at("2026-01-09T20:06:05Z", json!({"event": "extract", "off": "no extract.toml"})),
        at("2026-01-09T20:07:00Z", json!({"event": "redacted", "session": "A", "rule": "generic-api-key", "section": "extract"})),
        at("2026-01-09T20:08:00Z", json!({"event": "mcp", "tool": "recall", "session": "A"})),
        at("2026-01-09T20:08:01Z", json!({"event": "mcp", "tool": "recall", "session": "A"})),
        at("2026-01-09T20:08:02Z", json!({"event": "mcp", "tool": "forget", "session": "A"})),
        at("2026-01-09T20:09:00Z", json!({"event": "settled", "session": "C", "branch": "feat/z"})),
        at("2026-01-09T20:09:01Z", json!({"event": "retired", "address": "app/handoffs/old"})),
        at("2026-01-09T20:10:00Z", json!({"event": "error", "cmd": "mcp", "error": "x"})),
        recall("2026-01-12T06:00:00Z", "A", 25, json!({})),
    ]);
    let before = now_ms();
    h.job();
    let after = now_ms();

    let rows = h.rows();
    let days: Vec<&str> = rows.iter().map(|r| r["day"].as_str().unwrap()).collect();
    assert_eq!(days, ["2026-01-08", "2026-01-10", "2026-01-12"], "a day with no log lines gets no row");
    for line in h.text().lines() {
        let at: Vec<usize> = FIELDS.iter().map(|f| line.find(&format!("\"{f}\":")).unwrap()).collect();
        assert!(at.is_sorted(), "the fields in order: {line}");
    }
    let written = rows[1]["written_at"].as_u64().unwrap();
    assert!((before..=after).contains(&written));
    assert_eq!(
        without_written_at(rows[1].clone()),
        json!({"day": "2026-01-10", "versions": ["0.8.0", "0.9.0"], "sessions": 3, "prompts": 3, "searched": 2,
               "prompt_skips": {"notification": 2, "short": 1, "empty_args": 1}, "injections": 1,
               "identifier_rule": 1, "echoes": 1, "used_signal": {"yes": 0, "judged": 0},
               "hook_ms": {"median": 40, "p95": 60}, "index_size": 120, "pick_jobs": 3, "picks": 2,
               "pick_skips": {"too_big": 1, "rot": 1}, "picks_delivered": 1, "pick_drops": {"late": 1, "ledger": 1},
               "picks_used": {"yes": 0, "judged": 0}, "pick_cost": 0.875, "pick_ms": 2000,
               "pushes": {"settle": 1, "sibling": 1}, "right_pushes": {"right": 0, "wrong": 0, "unjudged": 0},
               "late_pushes": {"late": 0, "judged": 0}, "push_used": {}, "extraction_runs": 1,
               "facts": {"new": 3, "replaced": 1, "reconciled": 0, "skipped": 2, "dropped": 1}, "suggestions": 1,
               "strikes": 2,
               "failed_sessions": 1, "stops": 1, "extraction_cost": 0.5, "extraction_ms": 20000, "redactions": 1,
               "own_tool_calls": {"recall": 2, "forget": 1}, "update_check": {"binary_updated": 1, "plugin_updated": 1},
               "errors": 1, "added_tokens": {"injections": 0, "picks": 0, "pushes": 0, "hot": 0},
               "cached_input": {"read": 0, "total": 0}, "models": {}, "hot_delivered": 0, "hot_used": {"yes": 0, "judged": 0},
               "grep_delivered": 0, "grep_used": {"yes": 0, "judged": 0},
               "model_tokens": {"picks": {"runs": 0, "input": 0, "output": 0}, "extraction": {"runs": 0, "input": 0, "output": 0}},
               "typed": no_typed()})
    );
    assert_eq!(
        without_written_at(rows[0].clone()),
        json!({"day": "2026-01-08", "versions": [], "sessions": 1, "prompts": 0, "searched": 0,
               "prompt_skips": {"notification": 1}, "injections": 0, "identifier_rule": 0, "echoes": 0,
               "used_signal": {"yes": 0, "judged": 0}, "hook_ms": {"median": 0, "p95": 0}, "index_size": 0,
               "pick_jobs": 0, "picks": 0, "pick_skips": {}, "picks_delivered": 0, "pick_drops": {},
               "picks_used": {"yes": 0, "judged": 0}, "pick_cost": 0.0, "pick_ms": 0, "pushes": {},
               "right_pushes": {"right": 0, "wrong": 0, "unjudged": 0}, "late_pushes": {"late": 0, "judged": 0},
               "push_used": {}, "extraction_runs": 0, "facts": {"new": 0, "replaced": 0, "reconciled": 0, "skipped": 0, "dropped": 0},
               "suggestions": 0, "strikes": 0, "failed_sessions": 0, "stops": 0, "extraction_cost": 0.0,
               "extraction_ms": 0, "redactions": 0, "own_tool_calls": {}, "update_check": {}, "errors": 0,
               "added_tokens": {"injections": 0, "picks": 0, "pushes": 0, "hot": 0}, "cached_input": {"read": 0, "total": 0},
               "models": {}, "hot_delivered": 0, "hot_used": {"yes": 0, "judged": 0},
               "grep_delivered": 0, "grep_used": {"yes": 0, "judged": 0},
               "model_tokens": {"picks": {"runs": 0, "input": 0, "output": 0}, "extraction": {"runs": 0, "input": 0, "output": 0}},
               "typed": no_typed()}),
        "a day before any update line has no version"
    );
    assert_eq!(rows[2]["versions"], json!(["0.9.0"]), "a day with no update line takes the last version before it");
    assert_eq!(rows[2]["hook_ms"], json!({"median": 25, "p95": 25}));
}

/// Spec test 13 (issue #37): an `extract` line's applied reconciles reach the row, and the `stats` tool shows them in a
/// column of their own after the new and the replaced facts.
#[test]
fn an_extract_lines_reconciles_count_in_the_row_and_in_the_stats_text() {
    let h = Home::new("reconciled");
    h.log(&[at("2026-01-10T06:00:00Z", json!({"event": "extract", "session": "A", "from": 0, "to": 100, "proposed": 4,
        "new": 3, "replaced": 1, "reconciled": 2, "skipped": 0, "dropped": {}, "cost": 0.5}))]);
    let text = h.stats_text(json!({"from": "2026-01-10", "to": "2026-01-10"}));
    h.job();
    assert_eq!(h.row("2026-01-10")["facts"], json!({"new": 3, "replaced": 1, "reconciled": 2, "skipped": 0, "dropped": 0}));
    let lines: Vec<Vec<&str>> = text.lines().skip(1).map(|l| l.split(' ').collect()).collect();
    let (header, row) = (&lines[0], &lines[1]);
    assert_eq!(header.len(), 21, "{text}");
    let at = header.iter().position(|c| *c == "facts_new").unwrap();
    assert_eq!(header[at..at + 3], ["facts_new", "facts_replaced", "facts_reconciled"], "{text}");
    assert_eq!(row[at..at + 3], ["3", "1", "2"], "{text}");
    assert!(
        text.contains("\nExtraction cost per used memory: - (0.50 USD of extraction over 0 used-signal yes: 0 injections, 0 picks).\n"),
        "{text}"
    );
}

/// The pick and extract lines that called the model, with their tokens; a pick that sent nothing is no run.
#[test]
fn a_days_model_tokens_are_its_pick_and_extract_lines_tokens() {
    let h = Home::new("model-tokens");
    h.log(&[
        at("2026-01-10T05:00:00Z", json!({"event": "pick", "session": "S1", "prompt_id": "a", "memory": null, "ms": 900,
            "tokens_in": 12000, "tokens_out": 250, "cost": 0.0})),
        at("2026-01-10T05:01:00Z", json!({"event": "pick", "session": "S1", "prompt_id": "b", "memory": null, "ms": 1,
            "skip": "too_big", "tokens_in": 0, "tokens_out": 0, "cost": 0.0})),
        at("2026-01-10T06:00:00Z", json!({"event": "extract", "session": "S1", "from": 0, "to": 100, "new": 1,
            "dropped": {}, "tokens_in": 90000, "tokens_out": 11000, "cost": 0.0})),
    ]);
    let text = h.stats_text(json!({"from": "2026-01-10", "to": "2026-01-10"}));
    h.job();
    assert_eq!(
        h.row("2026-01-10")["model_tokens"],
        json!({"picks": {"runs": 1, "input": 12000, "output": 250}, "extraction": {"runs": 1, "input": 90000, "output": 11000}})
    );
    assert!(
        text.contains("\nModel tokens of Monot's own claude calls, cached input included: picks 1 runs, 12000 in, 250 out; \
                       extraction 1 runs, 90000 in, 11000 out.\n"),
        "{text}"
    );
}

/// The characters each injection, delivered pick and push added, summed for the day and divided by 4.
#[test]
fn a_days_added_tokens_are_its_lines_characters_over_4() {
    let h = Home::new("added");
    h.log(&[
        recall("2026-01-10T05:00:00Z", "S1", 30, json!({"chars": 401})),
        recall("2026-01-10T05:10:00Z", "S1", 30, json!({"chars": 3})),
        at("2026-01-10T05:00:01Z", json!({"event": "deliver", "session": "S1", "prompt_id": "q", "ms": 1, "memory": "app/m", "chars": 80})),
        at("2026-01-10T05:00:02Z", json!({"event": "pushed", "session": "S1", "how": "settle", "branch": "b", "aliases": [], "chars": 7})),
        at("2026-01-10T05:00:03Z", json!({"event": "pushed", "session": "S1", "how": "settle", "branch": "b", "aliases": []})),
        at("2026-01-10T05:00:04Z", json!({"event": "hot", "session": "S1", "memory": "app/h", "chars": 41})),
    ]);
    h.job();
    assert_eq!(h.row("2026-01-10")["added_tokens"], json!({"injections": 101, "picks": 20, "pushes": 1, "hot": 10}));
}

/// The cached input share and the split by model read the turns that started on the day, in the sessions with a line
/// that day. A message written on two lines counts once, `<synthetic>` is no model, and a model name goes through the
/// secret scan.
#[test]
fn a_days_models_and_cached_input_come_from_its_sessions_turns() {
    let h = Home::new("models");
    let token = format!("ghp_{}", "Zq8Xw3Kp9Lm2Nv7Bc4Rt6Yh1Jd5Fg0Sa3Ew8");
    h.log(&[
        recall("2026-01-10T05:00:00Z", "S1", 30, injected("one", "app/m1", json!({"identifiers": {"app/m1": ["KEY-42"]}}))),
        recall("2026-01-11T05:00:00Z", "S1", 30, json!({})),
        recall("2026-01-10T06:00:00Z", "S2", 30, json!({})),
    ]);
    let reply = |iso: &str, id: &str, model: &str, usage: Value, text: &str| {
        json!({"type": "assistant", "timestamp": iso,
               "message": {"id": id, "model": model, "usage": usage, "content": [{"type": "text", "text": text}]}})
    };
    h.transcript("S1", &[
        user("2026-01-10T05:00:01Z", "one", json!({})),
        reply("2026-01-10T05:00:05Z", "a", "<synthetic>", json!({}), "wait"),
        reply("2026-01-10T05:00:06Z", "b", "claude-small", json!({"input_tokens": 10, "cache_read_input_tokens": 30}), "KEY-42"),
        reply("2026-01-10T05:00:07Z", "b", "claude-small", json!({"input_tokens": 10, "cache_read_input_tokens": 30}), "more"),
        user("2026-01-10T05:10:01Z", "two", json!({})),
        reply("2026-01-10T05:10:05Z", "c", &token, json!({"input_tokens": 60}), "ok"),
        user("2026-01-11T05:00:01Z", "three", json!({})),
        reply("2026-01-11T05:00:05Z", "d", "claude-small", json!({"cache_creation_input_tokens": 5}), "ok"),
    ]);
    h.transcript("S2", &[user("2026-01-10T06:00:01Z", "four", json!({})), reply("2026-01-10T06:00:05Z", "e", "claude-small", json!({}), "ok")]);
    h.job();
    let row = h.row("2026-01-10");
    assert_eq!(row["cached_input"], json!({"read": 30, "total": 100}));
    assert_eq!(
        row["models"],
        json!({"[REDACTED:github-pat]": {"sessions": 1, "injections": 0, "used_signal": {"yes": 0, "judged": 0}},
               "claude-small": {"sessions": 2, "injections": 1, "used_signal": {"yes": 1, "judged": 1}}})
    );
    assert!(!h.text().contains(&token));
    assert_eq!(h.row("2026-01-11")["cached_input"], json!({"read": 0, "total": 5}));
}

fn uses_text(h: &Home) -> String {
    fs::read_to_string(h.path(".monot/uses.jsonl")).unwrap_or_default()
}

/// The uses file counts the gate's injections and the delivered picks of the whole log, a final day included. A push,
/// a `hot` line and every other kind count nothing. A second run writes the same file.
#[test]
fn the_uses_file_counts_each_memorys_deliveries_and_used_signal_over_the_whole_log() {
    let h = Home::new("uses");
    let ids = |address: &str| json!({"identifiers": {address: ["KEY-42"]}});
    h.log(&[
        recall("2026-01-10T05:00:00Z", "S1", 30, injected("go", "app/m1", ids("app/m1"))),
        recall("2026-01-10T05:10:00Z", "S2", 30, injected("go on", "app/m1", ids("app/m1"))),
        recall("2026-01-11T05:00:00Z", "S2", 30, injected("and then", "app/m1", ids("app/m1"))),
        at("2026-01-11T05:20:00Z", json!({"event": "pick", "session": "S2", "prompt_id": "q1", "memory": "app/m2", "skip": null,
                                          "cost": 0.0, "ms": 10, "identifiers": ["KEY-77"]})),
        at("2026-01-11T05:20:01Z", json!({"event": "deliver", "session": "S2", "prompt_id": "q1", "ms": 1, "memory": "app/m2"})),
        at("2026-01-11T05:30:00Z", json!({"event": "hot", "session": "S2", "memory": "app/m1", "chars": 50})),
        at("2026-01-11T05:31:00Z", json!({"event": "pushed", "session": "S2", "address": "app/handoffs/feat--x", "how": "settle",
                                          "branch": "feat/x", "aliases": []})),
    ]);
    h.transcript("S1", &[user("2026-01-10T05:00:01Z", "go", json!({})), said("2026-01-10T05:00:05Z", "KEY-42 it is")]);
    h.transcript("S2", &[
        user("2026-01-10T05:10:01Z", "go on", json!({})),
        said("2026-01-10T05:10:05Z", "KEY-42 again"),
        user("2026-01-11T05:00:01Z", "and then", json!({})),
        said("2026-01-11T05:00:05Z", "KEY-42 once more"),
        user("2026-01-11T05:19:59Z", "next", json!({"promptId": "q1"})),
        said("2026-01-11T05:20:05Z", "KEY-42 is not the pick's"),
    ]);
    // A final day that 0.36.1 counted: it has no judged count.
    h.put(".monot/stats/uses-days.jsonl", "{\"day\":\"2026-01-01\",\"uses\":{\"app/old\":{\"delivered\":9,\"used\":0,\"sessions\":[]}}}\n");
    let final_row = format!(r#"{{"day":"2026-01-10","written_at":{},"versions":[]}}"#, ms("2026-01-20T00:00:00Z"));
    h.put(".monot/stats/daily.jsonl", format!("{final_row}\n"));
    h.job();
    let want = "{\"address\":\"app/m1\",\"delivered\":3,\"judged\":3,\"used\":3,\"sessions_used\":2,\"last_used\":\"2026-01-11\"}\n\
                {\"address\":\"app/m2\",\"delivered\":1,\"judged\":1,\"used\":0,\"sessions_used\":0,\"last_used\":null}\n\
                {\"address\":\"app/old\",\"delivered\":9,\"judged\":0,\"used\":0,\"sessions_used\":0,\"last_used\":null}\n";
    assert_eq!(uses_text(&h), want);
    assert!(h.text().starts_with(&final_row), "the final day's row stays: {}", h.text());
    assert_eq!(fs::read_to_string(h.path(".monot/stats/uses-days.jsonl")).unwrap().lines().count(), 3, "both days are final");
    fs::remove_file(h.path(".claude/projects/-w-app/S1.jsonl")).unwrap();
    h.again();
    h.job();
    assert_eq!(uses_text(&h), want, "a second run counts nothing twice and keeps the final days' counts");
}

/// An open day's counts are not kept: the next run counts the day's later lines.
#[test]
fn the_uses_file_counts_an_open_days_later_lines() {
    let h = Home::new("uses-open");
    let start = now_ms() - 60_000;
    let line = |start: u64| recall_at(start, "A", 5, json!({"candidates": [{"address": "app/m1"}], "injected": ["app/m1"]}));
    h.log(&[line(start)]);
    h.job();
    assert!(uses_text(&h).contains(r#""delivered":1,"#), "{}", uses_text(&h));
    h.log(&[line(start + 1000)]);
    h.again();
    h.job();
    assert!(uses_text(&h).contains(r#""delivered":2,"#), "{}", uses_text(&h));
    assert!(!h.path(".monot/stats/uses-days.jsonl").exists());
}

/// With `memories`, the `stats` tool and `monot stats --memories` add the most used memories and those never used in 5
/// or more judged deliveries.
#[test]
fn the_stats_tool_and_command_show_the_memory_lists_of_the_uses_file() {
    let h = Home::new("memories");
    let line = |a: &str, delivered: u64, used: u64, sessions: u64, last: Value| {
        json!({"address": a, "delivered": delivered, "judged": delivered, "used": used, "sessions_used": sessions, "last_used": last})
    };
    h.append(".monot/uses.jsonl", &[
        line("app/b", 7, 0, 0, Value::Null),
        line("app/c", 4, 0, 0, Value::Null),
        line("app/d", 1, 1, 1, json!("2026-01-08")),
        line("app/a", 6, 5, 2, json!("2026-01-09")),
        // 4 judged deliveries of 8, and a line of 0.36.1 without the count: neither is listed as never used.
        json!({"address": "app/e", "delivered": 8, "judged": 4, "used": 0, "sessions_used": 0, "last_used": null}),
        json!({"address": "app/f", "delivered": 8, "used": 0, "sessions_used": 0, "last_used": null}),
    ]);
    let args = json!({"from": "2026-01-10", "to": "2026-01-10", "memories": true});
    let text = h.stats_text(args);
    let lists = format!(
        "Most used memories, over every day of {}:\n\
         app/a used 5 of 6 delivered, in 2 sessions, last used 2026-01-09\n\
         app/d used 1 of 1 delivered, in 1 sessions, last used 2026-01-08\n\
         Judged 5 or more times and never used:\n\
         app/b used 0 of 7 delivered, in 0 sessions, last used never",
        h.path(".monot/uses.jsonl").display()
    );
    assert!(text.ends_with(&format!("\n{lists}")), "{text}");
    assert!(!h.stats_text(json!({})).contains("Most used"));

    let empty = Home::new("memories-empty");
    let text = empty.stats_text(json!({"memories": true}));
    assert!(text.ends_with(&format!("\n{} has no lines yet; the stats job writes it.", empty.path(".monot/uses.jsonl").display())), "{text}");
    let many = Home::new("memories-many");
    let unused: Vec<Value> = (1..=22).map(|i| line(&format!("app/u{i:02}"), 30 - i, 0, 0, Value::Null)).collect();
    many.append(".monot/uses.jsonl", &unused);
    let text = many.stats_text(json!({"memories": true}));
    let tail: Vec<&str> = text.lines().rev().take(2).collect();
    assert_eq!(tail, ["and 2 more", "app/u20 used 0 of 10 delivered, in 0 sessions, last used never"], "{text}");
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_monot"))
            .arg("stats")
            .args(args)
            .clean_env()
            .env("HOME", &h.root)
            .env("MONOT_HOME", h.path(".monot"))
            .env("TZ", TZ)
            .output()
            .unwrap()
    };
    let out = cli(&["--memories", "2026-01-10", "2026-01-10"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.ends_with(&format!("\nNo row from 2026-01-10 to 2026-01-10.\n{lists}\n")), "{stdout}");
    let out = cli(&["2026-01-10", "2026-01-11", "2026-01-12"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(1) && out.stdout.is_empty() && stderr.starts_with("monot: Usage: monot stats"), "{out:?}");
    let out = cli(&["--help"]);
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).starts_with("Usage: monot stats"), "{out:?}");
    let out = cli(&["--memories", "2026-02-30"]);
    assert!(out.status.code() == Some(1) && String::from_utf8_lossy(&out.stderr).contains("\"2026-02-30\" is not a date"), "{out:?}");
}

/// Spec tests 4 and 5: the used signal reads the line's identifiers, else the memory file. No transcript, no turn or
/// no file leaves an injection unjudged.
#[test]
fn an_injection_is_used_when_its_turn_repeats_an_identifier_the_prompt_lacks() {
    let h = Home::new("used");
    h.put(
        ".monot/repos/app/m2.md",
        "---\ndescription: flaky test\n---\nThe flaky test lives in tests/flaky_test.py and needs a retry.\n",
    );
    let ids = |address: &str, list: Value| json!({"identifiers": {address: list}});
    h.log(&[
        recall("2026-01-10T05:00:00Z", "S1", 30, injected("fix ABC-12 exports", "app/m1", ids("app/m1", json!(["ABC-12", "src/export.py"])))),
        recall("2026-01-10T05:10:00Z", "S2", 30, injected("why does CI fail", "app/m2", json!({"prompt_hash": "0"}))),
        recall("2026-01-10T05:20:00Z", "S3", 30, injected("what next", "app/m3", ids("app/m3", json!(["XYZ-99"])))),
        recall("2026-01-10T05:30:00Z", "S4", 30, injected("no transcript", "app/m1", ids("app/m1", json!(["ABC-12"])))),
        recall("2026-01-10T05:40:00Z", "S5", 30, injected("gone file", "app/gone", json!({}))),
        recall("2026-01-10T05:50:00Z", "S6", 30, with(injected("far", "app/m1", ids("app/m1", json!(["ABC-12"]))), json!({"prompt_hash": "0"}))),
        recall("2026-01-10T06:00:00Z", "S7", 30, injected("no reply", "app/m1", ids("app/m1", json!(["ABC-12"])))),
    ]);
    h.transcript("S7", &[user("2026-01-10T06:00:01.000Z", "no reply", json!({}))]);
    h.transcript("S1", &[
        user("2026-01-10T05:00:02.000Z", "fix ABC-12 exports", json!({})),
        said("2026-01-10T05:00:09.000Z", "ABC-12 again: looking at src/export.py now."),
    ]);
    h.transcript("S2", &[
        user("2026-01-10T05:10:03.000Z", "why does CI fail?", json!({})),
        tool("2026-01-10T05:10:09.000Z", "Read", json!({"file_path": "/w/app/tests/flaky_test.py"})),
    ]);
    h.transcript("S3", &[
        user("2026-01-10T05:20:01.000Z", "what next", json!({})),
        said("2026-01-10T05:20:09.000Z", "ABC-12 is done."),
    ]);
    h.transcript("S5", &[
        user("2026-01-10T05:40:01.000Z", "gone file", json!({})),
        said("2026-01-10T05:40:09.000Z", "app/gone"),
    ]);
    h.transcript("S6", &[
        user("2026-01-10T05:50:16.000Z", "far?", json!({})),
        said("2026-01-10T05:50:19.000Z", "ABC-12"),
    ]);
    h.job();
    assert_eq!(h.row("2026-01-10")["used_signal"], json!({"yes": 2, "judged": 3}));
}

#[test]
fn an_identifier_inside_a_longer_one_of_the_prompt_is_one_it_lacks() {
    let h = Home::new("inside");
    let cases = [
        ("fix ABC-123", "ABC-12"),
        ("open src/a.py_old", "src/a.py"),
        ("run x/y-z", "x/y"),
        ("read /w/src/b.py", "src/b.py"),
        ("see ABC-12.", "ABC-12"),
        ("aa/aa/aa.", "aa/aa"),
        // the line has backticks or the dot of its sentence, the prompt does not
        ("rows drop in drop_empty", "`drop_empty`"),
        ("read src/export.rs", "src/export.rs."),
        ("check kiwi.mode", "`kiwi.mode`"),
    ];
    for (n, (prompt, id)) in cases.iter().enumerate() {
        let sid = format!("S{n}");
        let line = injected(prompt, "app/m", json!({"identifiers": {"app/m": [id]}}));
        h.log(&[recall("2026-01-10T05:00:00Z", &sid, 30, line)]);
        h.transcript(&sid, &[user("2026-01-10T05:00:01Z", prompt, json!({})), said("2026-01-10T05:00:09Z", id)]);
    }
    h.job();
    // judged and used: the first three, where a letter, `_` or `-` follows; the prompt holds the others
    assert_eq!(h.row("2026-01-10")["used_signal"], json!({"yes": 3, "judged": 3}));
}

#[test]
fn a_queued_prompts_recall_line_gets_no_turn() {
    let h = Home::new("queued");
    let queued = |iso: &str, content: &str| {
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": iso, "content": content})
    };
    // (the hook's prompt, the turn's prompt and time, the queued line's time and content)
    let cases = [
        // judged none: its own hash is queued within 15 s
        ("also this", "start", "05:00:00.500", "05:00:14.000", "also this"),
        // judged none: the turn is over 1,000 ms away and some line is queued near the hook
        ("script result", "start", "05:00:02.000", "05:00:03.000", "other"),
        // judged: the turn is 1,000 ms away
        ("rewritten", "start", "05:00:01.000", "05:00:01.000", "other"),
        // judged: the queued line is past the window
        ("rewritten", "start", "05:00:02.000", "05:00:03.001", "other"),
        // judged: the hash matches a turn
        ("start", "start", "05:00:02.000", "05:00:01.000", "start"),
    ];
    for (n, (prompt, ask, turn_at, queued_at, content)) in cases.iter().enumerate() {
        let sid = format!("S{n}");
        let line = injected(prompt, "app/m", json!({"identifiers": {"app/m": ["ABC-12"]}}));
        h.log(&[recall("2026-01-10T05:00:00Z", &sid, 30, line)]);
        h.transcript(&sid, &[
            user(&format!("2026-01-10T{turn_at}Z"), ask, json!({})),
            queued(&format!("2026-01-10T{queued_at}Z"), content),
            said("2026-01-10T05:00:19Z", "ABC-12"),
        ]);
    }
    h.job();
    assert_eq!(h.row("2026-01-10")["used_signal"], json!({"yes": 3, "judged": 3}));
}

/// Issue 37: a turn that names the memory's address or its file name uses it, even when it repeats no identifier. A
/// turn that names another memory's address does not.
#[test]
fn an_injection_is_used_when_its_turn_names_its_address_or_file_name() {
    let h = Home::new("used-address");
    let none = json!({"identifiers": {"app/export-rules": ["KEY-42"]}});
    let ask = "how do exports work";
    h.log(&[
        recall("2026-01-10T05:00:00Z", "S1", 30, injected(ask, "app/export-rules", none.clone())),
        recall("2026-01-10T05:10:00Z", "S2", 30, injected(ask, "app/export-rules", none.clone())),
        recall("2026-01-10T05:20:00Z", "S3", 30, injected(ask, "app/export-rules", none.clone())),
        recall("2026-01-10T05:30:00Z", "S4", 30, injected(ask, "app/export-rules", none)),
    ]);
    h.transcript("S1", &[
        user("2026-01-10T05:00:01.000Z", ask, json!({})),
        tool("2026-01-10T05:00:05.000Z", "mcp__plugin_monot_monot__recall", json!({"query": "app/export-rules"})),
    ]);
    h.transcript("S2", &[
        user("2026-01-10T05:10:01.000Z", ask, json!({})),
        tool("2026-01-10T05:10:05.000Z", "Read", json!({"file_path": "/u/.monot/repos/app/export-rules.md"})),
    ]);
    h.transcript("S3", &[
        user("2026-01-10T05:20:01.000Z", ask, json!({})),
        said("2026-01-10T05:20:05.000Z", "See app/import-rules for that."),
    ]);
    h.transcript("S4", &[
        user("2026-01-10T05:30:01.000Z", ask, json!({})),
        said("2026-01-10T05:30:05.000Z", "See app/export-rules-2 and app/old-export-rules for that."),
    ]);
    h.job();
    assert_eq!(h.row("2026-01-10")["used_signal"], json!({"yes": 2, "judged": 4}));
}

/// Spec section 5.4: a delivered pick joins its prompt by `promptId` and its pick line by `prompt_id`.
#[test]
fn a_delivered_pick_is_used_when_its_turn_repeats_an_identifier() {
    let h = Home::new("picks");
    h.put(".monot/repos/app/m2.md", "---\ndescription: release\n---\nThe steps are in docs/release.md.\n");
    let pick = |iso: &str, id: &str, memory: &str, extra: Value| {
        let line = json!({"event": "pick", "session": "S1", "prompt_id": id, "memory": memory, "skip": null, "cost": 0.0, "ms": 10});
        at(iso, with(line, extra))
    };
    let deliver = |iso: &str, sid: &str, id: &str, memory: &str| {
        at(iso, json!({"event": "deliver", "session": sid, "prompt_id": id, "ms": 1, "memory": memory}))
    };
    h.log(&[
        pick("2026-01-10T05:00:00Z", "q1", "app/m1", json!({"identifiers": ["CORE-7"]})),
        deliver("2026-01-10T05:00:01Z", "S1", "q1", "app/m1"),
        pick("2026-01-10T05:10:00Z", "q2", "app/m2", json!({})),
        deliver("2026-01-10T05:10:01Z", "S1", "q2", "app/m2"),
        pick("2026-01-10T05:20:00Z", "q3", "app/m3", json!({"identifiers": ["ZZZ-10"]})),
        deliver("2026-01-10T05:20:01Z", "S1", "q3", "app/m3"),
        deliver("2026-01-10T05:30:01Z", "S1", "q4", "app/m1"),
        deliver("2026-01-10T05:40:01Z", "S9", "q5", "app/m1"),
    ]);
    h.transcript("S1", &[
        user("2026-01-10T04:59:59Z", "go", json!({"promptId": "q1"})),
        tool("2026-01-10T05:00:02Z", "Bash", json!({"command": "grep -rn CORE-7 ."})),
        user("2026-01-10T05:09:59Z", "go on", json!({"promptId": "q2"})),
        said("2026-01-10T05:10:02Z", "Following docs/release.md."),
        user("2026-01-10T05:19:59Z", "and then", json!({"promptId": "q3"})),
        said("2026-01-10T05:20:02Z", "Done."),
    ]);
    h.job();
    let row = h.row("2026-01-10");
    assert_eq!((&row["picks_delivered"], &row["picks_used"]), (&json!(5), &json!({"yes": 2, "judged": 3})));
}

/// Issue 37: two pick jobs for one prompt. The delivered pick joins the pick line of its own memory, not the last one.
#[test]
fn a_delivered_pick_joins_the_pick_line_of_its_memory() {
    let h = Home::new("two-picks");
    let pick = |iso: &str, memory: &str, ids: Value| {
        at(iso, json!({"event": "pick", "session": "S1", "prompt_id": "q1", "memory": memory, "skip": null, "cost": 0.0,
                       "ms": 10, "identifiers": ids}))
    };
    h.log(&[
        pick("2026-01-10T05:00:00Z", "app/release-steps", json!(["CORE-7"])),
        at("2026-01-10T05:00:01Z", json!({"event": "deliver", "session": "S1", "prompt_id": "q1", "ms": 1, "memory": "app/release-steps"})),
        pick("2026-01-10T05:00:02Z", "app/other-notes", json!(["ZZZ-10"])),
    ]);
    h.transcript("S1", &[
        user("2026-01-10T04:59:59Z", "go", json!({"promptId": "q1"})),
        tool("2026-01-10T05:00:03Z", "Bash", json!({"command": "grep -rn CORE-7 ."})),
    ]);
    h.job();
    assert_eq!(h.row("2026-01-10")["picks_used"], json!({"yes": 1, "judged": 1}));
}

/// Spec sections 5.5 to 5.8: the verdict and the late test of each push whose turn is found, the record from the
/// line, else from its file.
#[test]
fn a_push_is_right_wrong_or_unjudged_and_late_after_an_edit_on_its_branch() {
    let h = Home::new("pushes");
    h.put(".monot/repos/app/handoffs/retired/feat--y.2026-01-01.md", "---\nbranch: feat/old-y\naliases: ABC-12\n---\n");
    h.put(".monot/repos/app/handoffs/retired/feat--y.2026-01-05.md", "---\nrepo: app\nbranch: feat/y\naliases: ABC-12, ABC-13\n---\n");
    let pushed = |sid: &str, prompt: &str, iso: &str, extra: Value| {
        let line = json!({"event": "pushed", "session": sid, "at": ms(iso) + 10});
        [recall(iso, sid, 50, json!({"prompt_hash": fnv(prompt)})), with(line, extra)]
    };
    let on = |line: Value, branch: &str| with(line, json!({"gitBranch": branch}));
    let mut log = vec![];
    log.extend(pushed("P1", "start", "2026-01-10T06:00:00Z", json!({"how": "settle", "branch": "feat/x", "aliases": []})));
    log.extend(pushed("P2", "continue", "2026-01-10T06:10:00Z", json!({"how": "identifier", "address": "app/handoffs/feat--y"})));
    log.extend(pushed("P3", "fix it", "2026-01-10T06:20:00Z", json!({"how": "alias", "branch": "feat/z", "aliases": ["QQ-11"]})));
    log.extend(pushed("P4", "hello", "2026-01-10T06:30:00Z", json!({"how": "settle", "branch": "feat/w", "aliases": []})));
    log.extend(pushed("P5", "next", "2026-01-10T06:40:00Z", json!({"how": "sibling", "branch": "feat/s", "aliases": []})));
    log.extend(pushed("P6", "lost", "2026-01-10T06:50:00Z", json!({"how": "settle", "branch": "feat/x", "aliases": []})));
    log.push(at("2026-01-10T07:00:00Z", json!({"event": "pushed", "session": "P7", "how": "settle", "branch": "feat/v", "aliases": []})));
    log.extend(pushed("P8", "gone", "2026-01-10T07:10:00Z", json!({"how": "settle", "address": "app/handoffs/feat--gone"})));
    h.log(&log);
    h.transcript("P1", &[
        user("2026-01-10T06:00:01Z", "start", json!({"gitBranch": "main"})),
        on(said("2026-01-10T06:00:05Z", "ok"), "feat/x"),
        user("2026-01-10T06:05:00Z", "more", json!({"gitBranch": "feat/x"})),
        on(said("2026-01-10T06:05:05Z", "done"), "feat/x"),
    ]);
    h.transcript("P2", &[
        user("2026-01-10T06:01:00Z", "work on abc-12", json!({"gitBranch": "feat/y"})),
        on(tool("2026-01-10T06:01:05Z", "Edit", json!({"file_path": "/w/app/a.py"})), "feat/y"),
        user("2026-01-10T06:10:01Z", "continue", json!({"gitBranch": "feat/y"})),
        on(said("2026-01-10T06:10:05Z", "ok"), "feat/y"),
    ]);
    h.transcript("P3", &[
        user("2026-01-10T06:20:01Z", "fix it", json!({"gitBranch": "main"})),
        on(said("2026-01-10T06:20:05Z", "ok"), "main"),
        user("2026-01-10T06:25:00Z", "again", json!({"gitBranch": "main"})),
        on(said("2026-01-10T06:25:05Z", "ok"), "main"),
    ]);
    h.transcript("P4", &[user("2026-01-10T06:30:01Z", "hello", json!({"gitBranch": "main"})), said("2026-01-10T06:30:05Z", "hi")]);
    h.transcript("P5", &[
        user("2026-01-10T06:35:00Z", "commit it", json!({"gitBranch": "feat/s"})),
        on(tool("2026-01-10T06:35:05Z", "Bash", json!({"command": "git -C /w/lib commit -m x"})), "feat/s"),
        user("2026-01-10T06:40:01Z", "next", json!({"gitBranch": "feat/s"})),
        on(said("2026-01-10T06:40:05Z", "ok"), "feat/s"),
    ]);
    h.transcript("P7", &[
        user("2026-01-10T06:59:00Z", "one", json!({"gitBranch": "feat/v"})),
        on(said("2026-01-10T06:59:05Z", "ok"), "feat/v"),
        user("2026-01-10T07:00:00Z", "two", json!({"gitBranch": "feat/v"})),
        on(said("2026-01-10T07:00:05Z", "ok"), "feat/v"),
    ]);
    h.transcript("P8", &[user("2026-01-10T07:10:01Z", "gone", json!({"gitBranch": "main"})), said("2026-01-10T07:10:05Z", "ok")]);
    h.job();
    let row = h.row("2026-01-10");
    assert_eq!(row["right_pushes"], json!({"right": 2, "wrong": 1, "unjudged": 1}));
    assert_eq!(row["late_pushes"], json!({"late": 2, "judged": 5}));
}

/// A push is used when the turn that delivered it repeats an identifier of its line that the prompt lacks. An
/// unanswered turn and a line without identifiers are not judged, and a compact push is not judged for late push.
#[test]
fn a_push_is_used_by_route_and_a_compact_push_is_never_late() {
    let h = Home::new("push-used");
    let push = |sid: &str, prompt: &str, iso: &str, how: &str, extra: Value| {
        let line = json!({"event": "pushed", "session": sid, "at": ms(iso) + 10, "how": how, "branch": "feat/x",
                          "aliases": [], "address": "app/handoffs/feat--x"});
        [recall(iso, sid, 50, json!({"prompt_hash": fnv(prompt)})), with(line, extra)]
    };
    let ids = json!({"identifiers": ["src/a.py", "QQ-11"]});
    let mut log = vec![];
    log.extend(push("U1", "go on", "2026-01-10T06:00:00Z", "settle", ids.clone()));
    log.extend(push("U2", "open src/a.py", "2026-01-10T06:10:00Z", "settle", ids.clone()));
    log.extend(push("U3", "wait", "2026-01-10T06:20:00Z", "alias", ids.clone()));
    log.extend(push("U4", "old", "2026-01-10T06:30:00Z", "alias", json!({})));
    log.extend(push("U5", "after compaction", "2026-01-10T06:40:00Z", "compact", ids));
    h.log(&log);
    let read = |iso: &str| tool(iso, "Read", json!({"file_path": "src/a.py"}));
    let on = |line: Value| with(line, json!({"gitBranch": "feat/x"}));
    let asked = |iso: &str, text: &str| on(user(iso, text, json!({})));
    h.transcript("U1", &[asked("2026-01-10T06:00:01Z", "go on"), on(read("2026-01-10T06:00:05Z"))]);
    h.transcript("U2", &[asked("2026-01-10T06:10:01Z", "open src/a.py"), on(read("2026-01-10T06:10:05Z"))]);
    h.transcript("U3", &[asked("2026-01-10T06:20:01Z", "wait")]);
    h.transcript("U4", &[asked("2026-01-10T06:30:01Z", "old"), on(read("2026-01-10T06:30:05Z"))]);
    h.transcript("U5", &[
        asked("2026-01-10T06:35:00Z", "edit it"),
        on(tool("2026-01-10T06:35:05Z", "Edit", json!({"file_path": "b.py"}))),
        asked("2026-01-10T06:40:01Z", "after compaction"),
        on(read("2026-01-10T06:40:05Z")),
    ]);
    h.job();
    let row = h.row("2026-01-10");
    assert_eq!(row["push_used"], json!({"compact": {"yes": 1, "judged": 1}, "settle": {"yes": 1, "judged": 2}}));
    assert_eq!(row["late_pushes"], json!({"late": 0, "judged": 4}));
}

/// The log lines and the transcript of one session whose prompt is `fix src/held.rs`: the memory `app/m`, with these
/// identifiers on its line, comes by each of the five routes, and `answer` is what the turn says.
fn every_route(h: &Home, sid: &str, ids: Value, answer: &str) {
    let (start, id) = ("2026-01-10T05:00:00Z", format!("p-{sid}"));
    let line = injected("fix src/held.rs", "app/m", json!({"identifiers": {"app/m": ids}}));
    let event = |event: &str, extra: Value| at(start, with(json!({"event": event, "session": sid, "prompt_id": id}), extra));
    h.log(&[
        recall(start, sid, 30, line),
        event("pick", json!({"memory": "app/m", "identifiers": ids})),
        event("deliver", json!({"memory": "app/m"})),
        event("hot", json!({"memory": "app/m", "identifiers": ids})),
        event("pushed", json!({"address": "app/handoffs/m", "how": "settle", "branch": "a", "aliases": [], "identifiers": ids})),
        event("grep_match", json!({"memories": ["app/m"], "unsearched": {"app/m": ids}})),
    ]);
    h.transcript(sid, &[
        user("2026-01-10T05:00:01Z", "fix src/held.rs", json!({"promptId": id})),
        said("2026-01-10T05:00:05Z", answer),
    ]);
}

#[test]
fn every_route_judges_a_memory_only_when_its_line_has_an_identifier_the_prompt_lacks() {
    let h = Home::new("judged");
    let both = || json!(["src/held.rs", "KEY-42"]);
    // not judged: no identifier, or the prompt holds every one, and the answer names the file
    every_route(&h, "none", json!([]), "see app/m");
    every_route(&h, "held", json!(["src/held.rs"]), "see app/m for src/held.rs");
    // judged: the file name or the lacked identifier is a use, the held identifier is not
    every_route(&h, "file", both(), "see app/m");
    every_route(&h, "used", both(), "KEY-42 it is");
    every_route(&h, "unused", both(), "src/held.rs is done");
    // the hot cache looks at each turn of the window: the first cannot judge, a later one can
    for (sid, later) in [("later-used", "KEY-42 it is"), ("later-unused", "done")] {
        h.log(&[at("2026-01-10T05:00:00Z", json!({"event": "hot", "session": sid, "memory": "app/m", "identifiers": ["src/held.rs", "KEY-9"]}))]);
        h.transcript(sid, &[
            user("2026-01-10T05:00:01Z", "fix src/held.rs for KEY-9", json!({})),
            said("2026-01-10T05:00:05Z", "see app/m"),
            user("2026-01-10T05:10:01Z", "go on", json!({})),
            said("2026-01-10T05:10:05Z", &later.replace("KEY-42", "KEY-9")),
        ]);
    }
    // a grep line of 0.36.1 names every identifier, the searched ones too, so it is not judged
    h.log(&[at("2026-01-10T05:00:00Z", json!({"event": "grep_match", "session": "used", "prompt_id": "p-used",
                                              "memories": ["app/old"], "identifiers": {"app/old": ["KEY-42"]}}))]);
    h.job();

    let row = h.row("2026-01-10");
    let share = |yes: u64, judged: u64| json!({"yes": yes, "judged": judged});
    assert_eq!((&row["injections"], &row["used_signal"]), (&json!(5), &share(2, 3)), "{row}");
    assert_eq!((&row["picks_delivered"], &row["picks_used"]), (&json!(5), &share(2, 3)), "{row}");
    assert_eq!((&row["hot_delivered"], &row["hot_used"]), (&json!(7), &share(3, 5)), "{row}");
    assert_eq!(row["push_used"], json!({"settle": share(2, 3)}), "{row}");
    assert_eq!((&row["grep_delivered"], &row["grep_used"]), (&json!(6), &share(2, 3)), "{row}");
    assert!(uses_text(&h).contains(r#""address":"app/m","delivered":10,"judged":6,"used":4,"#), "{}", uses_text(&h));
    assert!(!uses_text(&h).contains("app/old"), "a grep match is not in the uses file");
    let text = h.stats_text(json!({"from": "2026-01-10", "to": "2026-01-10"}));
    assert!(text.contains("\nGrep matches: 6 memories delivered, used signal 2/3.\n"), "{text}");
}

/// Spec tests 1 and 4, against the harness's `daily` on the same made-up home: some of the home's lines lack the 0.10.0
/// fields, so their checks take the fallback and read the home's made-up memory and record files.
#[test]
fn only_prompts_typed_by_a_person_count_in_the_typed_block() {
    let h = Home::new("typed");
    let old = json!({"day": "2026-01-01", "written_at": ms("2026-01-09T00:00:00Z"), "prompts": 3});
    h.put(".monot/stats/daily.jsonl", format!("{old}\n"));
    let prompts = [
        "why do exports fail",
        "Please carry out this task from my Orca coordinator by following the brief",
        "You have 1 orchestration message. Run `orca orchestration check`.",
        "<task-notification><task-id>t1</task-id></task-notification>",
    ];
    for (i, prompt) in prompts.iter().enumerate() {
        let iso = |s: u32| format!("2026-01-10T08:0{i}:{s:02}Z");
        let id = format!("p{i}");
        let start = ms(&iso(0));
        let ids = json!({"global/a": ["src/a.rs"]});
        h.transcript("T", &[
            user(&iso(0), prompt, json!({"promptId": id, "origin": {"kind": "human"}})),
            said(&iso(5), "I read src/a.rs."),
        ]);
        h.log(&[
            json!({"event": "pushed", "session": "T", "address": "github.com/acme/app/handoffs/a", "how": "settle",
                   "branch": "a", "aliases": [], "identifiers": ["src/a.rs"], "at": start + 5}),
            recall(&iso(0), "T", 20, injected(prompt, "global/a", json!({"identifiers": ids}))),
            at(&iso(2), json!({"event": "pick", "session": "T", "prompt_id": id, "memory": "global/b", "identifiers": ["src/a.rs"]})),
            at(&iso(3), json!({"event": "deliver", "session": "T", "prompt_id": id, "memory": "global/b"})),
        ]);
    }
    h.transcript("T", &[user("2026-01-10T08:05:00Z", "/model", json!({}))]);
    h.job();

    let row = h.row("2026-01-10");
    assert_eq!(row["used_signal"], json!({"yes": 4, "judged": 4}));
    assert_eq!(row["picks_used"], json!({"yes": 4, "judged": 4}));
    assert_eq!(row["push_used"], json!({"settle": {"yes": 4, "judged": 4}}));
    let one = json!({"yes": 1, "judged": 1});
    assert_eq!(row["typed"], json!({"prompts": 1, "injections": 1, "used_signal": one, "picks_delivered": 1,
                                    "picks_used": one, "push_used": {"settle": one}}));

    let text = h.stats_text(json!({"from": "2026-01-01", "to": "2026-01-10"}));
    let column = |day: &str| {
        let header = text.lines().nth(1).unwrap().split(' ').position(|c| c == "typed_used").unwrap();
        text.lines().find(|l| l.starts_with(day)).unwrap().split(' ').nth(header).unwrap().to_string()
    };
    assert_eq!((column("2026-01-10"), column("2026-01-01")), ("2/2".into(), "-".into()), "{text}");
}

#[test]
fn the_shared_made_up_home_gives_the_expected_rows_and_a_line_without_the_new_fields_reads_the_made_up_files() {
    let root = std::env::temp_dir().join(format!("monot-stats-shared-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let status = Command::new("cp").arg("-R").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/daily")).arg(&root).status().unwrap();
    assert!(status.success());
    let home = root.join("home");
    let status = Command::new(env!("CARGO_BIN_EXE_monot"))
        .args(["stats", "--job"])
        .clean_env()
        .env("HOME", &home)
        .env("MONOT_HOME", home.join(".monot"))
        .env("TZ", "IST-5:30")
        .status()
        .unwrap();
    assert!(status.success());
    let got = fs::read_to_string(home.join(".monot/stats/daily.jsonl")).unwrap();
    assert_eq!(lines_without_written_at(&got), fs::read_to_string(root.join("expected.jsonl")).unwrap());
    fs::remove_dir_all(&root).unwrap();
}

/// Each row's `"written_at":<ms>,`, the one field `expected.jsonl` leaves out, taken out.
fn lines_without_written_at(rows: &str) -> String {
    rows.lines()
        .map(|l| {
            let start = l.find(",\"written_at\":").unwrap();
            let end = start + 1 + l[start + 1..].find(',').unwrap();
            format!("{}{}\n", &l[..start], &l[end..])
        })
        .collect()
}

/// A day without `update` lines takes the version its last update line left, a repeat included.
#[test]
fn a_day_without_update_lines_takes_the_last_version_logged_before_it() {
    let h = Home::new("versions");
    let update = |iso: &str, step: &str, result: &str, from: &str, to: &str| {
        at(iso, json!({"event": "update", "step": step, "result": result, "from": from, "to": to, "reason": ""}))
    };
    h.log(&[
        update("2026-01-10T06:00:00Z", "binary", "current", "0.9.0", ""),
        update("2026-01-10T07:00:00Z", "binary", "updated", "0.9.0", "0.10.0"),
        update("2026-01-10T08:00:00Z", "binary", "current", "0.9.0", ""),
        recall("2026-01-11T06:00:00Z", "A", 5, json!({})),
    ]);
    h.job();
    assert_eq!(h.row("2026-01-10")["versions"], json!(["0.9.0", "0.10.0"]));
    assert_eq!(h.row("2026-01-11")["versions"], json!(["0.9.0"]));
}

/// Spec test 2: the job copies a final row's line as it is, fields it does not know, a `\r` and bytes that are not
/// UTF-8 included.
#[test]
fn a_final_row_survives_byte_for_byte() {
    let h = Home::new("final-bytes");
    h.log(&[recall("2026-01-09T06:00:00Z", "A", 5, json!({})), recall("2026-01-10T06:00:00Z", "A", 5, json!({}))]);
    let head = format!(r#"{{"day":"2026-01-09","written_at":{},"versions":[],"a_later_field":{{"x":[1,2]}},"#, ms("2026-01-20T00:00:00Z"));
    let kept = [head.as_bytes(), b"\"note\":\"\xff\xfe\",\"prompts\":99}\r\n"].concat();
    h.put(".monot/stats/daily.jsonl", &kept);
    h.job();
    let bytes = fs::read(h.path(".monot/stats/daily.jsonl")).unwrap();
    assert_eq!(&bytes[..kept.len()], kept);
    let next: Value = serde_json::from_slice(&bytes[kept.len()..]).unwrap();
    assert_eq!((&next["day"], &next["prompts"]), (&json!("2026-01-10"), &json!(1)));
}

/// Spec test 6: a row written during its own day is open, so the next run counts the day's later lines.
#[test]
fn a_row_written_during_its_day_changes_with_the_days_later_lines() {
    let h = Home::new("open-today");
    let start = now_ms() - 60_000;
    h.log(&[recall_at(start, "A", 5, json!({}))]);
    h.job();
    let first = h.rows().pop().unwrap();
    assert_eq!(first["prompts"], 1);
    h.log(&[recall_at(start, "A", 7, json!({}))]);
    h.again();
    h.job();
    let second = h.rows().pop().unwrap();
    assert_eq!((&second["day"], &second["prompts"]), (&first["day"], &json!(2)));
    assert!(second["written_at"].as_u64() > first["written_at"].as_u64());
}

/// Spec test 7: a push stays unjudged until its session's second real prompt, while its day's row is open.
#[test]
fn an_unjudged_push_becomes_right_after_the_sessions_second_real_prompt() {
    let h = Home::new("open-push");
    let start = now_ms() - 600_000;
    h.log(&[
        recall_at(start, "R", 50, json!({"prompt_hash": fnv("start")})),
        json!({"event": "pushed", "session": "R", "how": "settle", "branch": "feat/r", "aliases": [], "at": start + 10}),
    ]);
    let on = |line: Value| with(line, json!({"gitBranch": "feat/r"}));
    h.transcript("R", &[on(user("2026-01-10T06:00:01Z", "start", json!({}))), on(said("2026-01-10T06:00:05Z", "ok"))]);
    h.job();
    assert_eq!(h.rows().pop().unwrap()["right_pushes"], json!({"right": 0, "wrong": 0, "unjudged": 1}));
    h.transcript("R", &[on(user("2026-01-10T06:05:00Z", "more", json!({}))), on(said("2026-01-10T06:05:05Z", "done"))]);
    h.again();
    h.job();
    assert_eq!(h.rows().pop().unwrap()["right_pushes"], json!({"right": 1, "wrong": 0, "unjudged": 0}));
}

/// Spec test 8: nothing computes a final row again.
#[test]
fn a_final_row_stays_when_its_days_transcript_changes() {
    let h = Home::new("final-transcript");
    h.log(&[recall("2026-01-10T06:00:00Z", "A", 30, injected("go", "app/m1", json!({"identifiers": {"app/m1": ["KEY-42"]}})))]);
    h.transcript("A", &[user("2026-01-10T06:00:01Z", "go", json!({})), said("2026-01-10T06:00:05Z", "ok")]);
    h.job();
    let before = h.text();
    assert_eq!(h.row("2026-01-10")["used_signal"], json!({"yes": 0, "judged": 1}));
    h.transcript("A", &[said("2026-01-10T06:00:09Z", "KEY-42 it is")]);
    h.again();
    h.job();
    assert_eq!(h.text(), before);
}

/// A read error that may pass changes no count, so a day does not become final without its transcript.
#[test]
fn a_transcript_read_that_fails_leaves_every_count_for_the_next_run() {
    for name in ["file", "folder"] {
        let h = Home::new(&format!("unread-{name}"));
        let start = now_ms() - 4 * 86_400_000;
        let day = &iso(start + 19_800_000)[..10];
        h.log(&[used_injection(start, "A")]);
        h.put(".claude/projects/a-stray-file", "");
        h.transcript("A", &used_turn(start));
        let row = format!("{}\n", json!({"day": day, "written_at": start, "versions": [], "prompts": 99}));
        h.put(".monot/stats/daily.jsonl", &row);
        let uses = "{\"address\":\"app/m1\",\"delivered\":9,\"used\":9,\"sessions_used\":9,\"last_used\":null}\n";
        h.put(".monot/uses.jsonl", uses);

        let (file, aside) = (h.path(".claude/projects/-w-app/A.jsonl"), h.path("aside"));
        let folder = h.path(".claude/projects/-loop");
        let broken = match name {
            "file" => {
                fs::rename(&file, &aside).unwrap();
                fs::create_dir(&file).unwrap();
                &file
            }
            _ => {
                std::os::unix::fs::symlink(&folder, &folder).unwrap();
                &folder
            }
        };
        h.job();
        assert_eq!((h.text(), uses_text(&h)), (row, uses.to_string()), "{name}");
        assert!(!h.path(".monot/stats/uses-days.jsonl").exists(), "{name}");
        let log = fs::read_to_string(h.path(".monot/log/monot.jsonl")).unwrap();
        let error: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert_eq!((&error["event"], &error["cmd"]), (&json!("error"), &json!("stats")), "{name}");
        assert!(error["error"].as_str().unwrap().starts_with(&format!("{}: ", broken.display())), "{name}: {error}");
        assert!(h.stats_text(json!({})).starts_with(&format!("The recompute failed: {}: ", broken.display())), "{name}");

        match name {
            "file" => {
                fs::remove_dir(&file).unwrap();
                fs::rename(&aside, &file).unwrap();
            }
            _ => fs::remove_file(&folder).unwrap(),
        }
        h.again();
        h.job();
        assert_eq!(h.row(day)["used_signal"], json!({"yes": 1, "judged": 1}), "{name}");
        assert!(uses_text(&h).contains(r#""delivered":1,"judged":1,"used":1,"#), "{name}");
        assert!(h.path(".monot/stats/uses-days.jsonl").exists(), "{name}");
    }
}

/// The same for the uses file on its own: a final row needs no transcript, but its day's uses may still be uncounted.
#[test]
fn a_transcript_read_that_fails_leaves_the_uses_file_as_it_was() {
    let h = Home::new("unread-uses");
    let start = now_ms() - 4 * 86_400_000;
    let day = &iso(start + 19_800_000)[..10];
    h.log(&[used_injection(start, "A")]);
    h.put(".monot/stats/daily.jsonl", format!("{}\n", json!({"day": day, "written_at": now_ms(), "versions": []})));
    let uses = "{\"address\":\"app/m1\",\"delivered\":1,\"used\":1,\"sessions_used\":1,\"last_used\":null}\n";
    h.put(".monot/uses.jsonl", uses);
    fs::create_dir_all(h.path(".claude/projects/-w-app/A.jsonl")).unwrap();
    h.job();
    assert_eq!(uses_text(&h), uses);
    assert!(!h.path(".monot/stats/uses-days.jsonl").exists());
}

/// A transcript of another user, as `sudo claude` leaves one, is left out and stops nothing.
#[test]
fn a_transcript_without_read_permission_is_left_out() {
    use std::os::unix::fs::PermissionsExt;
    let h = Home::new("not-permitted");
    let start = now_ms() - 4 * 86_400_000;
    h.log(&[used_injection(start, "A"), used_injection(start, "B")]);
    h.transcript("A", &used_turn(start));
    h.transcript("B", &used_turn(start));
    fs::set_permissions(h.path(".claude/projects/-w-app/A.jsonl"), fs::Permissions::from_mode(0o000)).unwrap();
    h.job();
    assert_eq!(h.rows()[0]["used_signal"], json!({"yes": 1, "judged": 1}));
    assert!(uses_text(&h).contains(r#""delivered":2,"judged":1,"used":1,"#), "{}", uses_text(&h));
}

/// Spec test 9, the job's half: a second job within 24 hours of `attempted_at` changes nothing.
#[test]
fn a_second_job_within_24_hours_changes_nothing() {
    let h = Home::new("daily");
    h.log(&[recall("2026-01-10T06:00:00Z", "A", 5, json!({}))]);
    h.job();
    let (rows, state) = (h.text(), fs::read_to_string(h.path(".monot/stats/state.json")).unwrap());
    h.log(&[recall("2026-01-12T06:00:00Z", "A", 5, json!({}))]);
    h.job();
    assert_eq!(h.text(), rows);
    assert_eq!(fs::read_to_string(h.path(".monot/stats/state.json")).unwrap(), state);
}

/// Spec test 10, the job's half: the job tries the lock once and exits while another process holds it.
#[test]
fn the_job_exits_at_once_while_the_lock_is_held() {
    let h = Home::new("locked");
    h.log(&[recall("2026-01-10T06:00:00Z", "A", 5, json!({}))]);
    h.put(".monot/stats/lock", "");
    let held = fs::File::create(h.path(".monot/stats/lock")).unwrap();
    held.try_lock().unwrap();
    let started = std::time::Instant::now();
    h.job();
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(!h.path(".monot/stats/state.json").exists() && h.text().is_empty());
    drop(held);
    h.job();
    assert_eq!(h.rows().len(), 1);
}

/// Spec section 7.7: a failed run keeps the old rows and leaves an `error` line with `cmd` `stats`.
#[test]
fn a_failed_run_keeps_the_old_rows_and_logs_an_error() {
    let h = Home::new("failed");
    h.log(&[recall("2026-01-10T06:00:00Z", "A", 5, json!({}))]);
    fs::create_dir_all(h.path(".monot/stats/daily.jsonl")).unwrap();
    h.job();
    assert!(h.path(".monot/stats/daily.jsonl").is_dir());
    let log = fs::read_to_string(h.path(".monot/log/monot.jsonl")).unwrap();
    let error: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!((&error["event"], &error["cmd"]), (&json!("error"), &json!("stats")));
    let left: Vec<_> = fs::read_dir(h.path(".monot/stats")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(!left.iter().any(|n| n.to_string_lossy().contains("tmp")), "{left:?}");
}

/// Spec section 7.7: a lock file the job cannot make is a failure, not a lock another process holds.
#[test]
fn a_lock_file_the_job_cannot_make_logs_an_error() {
    let h = Home::new("lock-failed");
    h.log(&[recall("2026-01-10T06:00:00Z", "A", 5, json!({}))]);
    fs::create_dir_all(h.path(".monot/stats/lock")).unwrap();
    h.job();
    let log = fs::read_to_string(h.path(".monot/log/monot.jsonl")).unwrap();
    let error: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!((&error["event"], &error["cmd"]), (&json!("error"), &json!("stats")));
    assert!(h.text().is_empty());
}

/// Spec section 7.2: SessionStart starts the job detached.
#[test]
fn session_start_starts_the_job() {
    let h = Home::new("session-start");
    h.log(&[recall("2026-01-10T06:00:00Z", "A", 5, json!({}))]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_monot"))
        .arg("handoff")
        .clean_env()
        .env("HOME", &h.root)
        .env("MONOT_HOME", h.path(".monot"))
        .env("TZ", TZ)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(br#"{"session_id": "S", "source": "startup", "cwd": "/nowhere"}"#).unwrap();
    assert!(child.wait().unwrap().success());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h.text().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(h.rows()[0]["day"], "2026-01-10");
}

#[test]
fn the_job_drops_a_deleted_transcripts_turns_from_the_history_cache() {
    let h = Home::new("history-prune");
    h.transcript("S", &[
        json!({"type": "user", "timestamp": "2026-01-10T08:00:00Z", "message": {"content": "Why is the walrus export slow?"}}),
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "It reads every row twice."}]}}),
    ]);
    assert!(h.tool_text("history", json!({"query": "walrus", "all": true})).starts_with("S turn 0 "));
    let count = |table: &str| {
        let db = rusqlite::Connection::open(h.path(".monot/history-4.db")).unwrap();
        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap()
    };
    assert_eq!((count("files"), count("turns")), (1, 1));

    fs::remove_file(h.path(".claude/projects/-w-app/S.jsonl")).unwrap();
    h.job();
    assert_eq!((count("files"), count("turns")), (0, 0));

    for file in ["history-4.db-wal", "history-4.db-shm"] {
        let _ = fs::remove_file(h.path(".monot").join(file));
    }
    h.put(".monot/history-4.db", "not a database, and long enough to pass for a header");
    h.again();
    h.job();
    let log = fs::read_to_string(h.path(".monot/log/monot.jsonl")).unwrap();
    assert!(log.contains("\"cmd\":\"history\"") && log.contains("\"event\":\"error\""), "{log}");
    assert!(!h.text().is_empty(), "the rows are still written");
}

/// A `hot` line is neither an injection nor a pick, and a session with only `hot` lines is not one of the day's sessions.
#[test]
fn a_hot_line_counts_in_no_column_of_the_row() {
    let h = Home::new("hot");
    h.log(&[
        recall("2026-01-10T05:00:00Z", "S1", 30, injected("go", "app/m1", json!({}))),
        at("2026-01-10T05:01:00Z", json!({"event": "hot", "session": "S2", "memory": "app/m1", "chars": 50})),
    ]);
    h.job();
    let row = h.row("2026-01-10");
    assert_eq!((&row["sessions"], &row["injections"], &row["picks_delivered"]), (&json!(1), &json!(1), &json!(0)), "{row}");
    assert_eq!((&row["hot_delivered"], &row["hot_used"]), (&json!(1), &json!({"yes": 0, "judged": 0})), "no transcript, so not judged: {row}");
    let db = rusqlite::Connection::open(h.path(".monot/index.db")).unwrap();
    let loaded: i64 = db.query_row("SELECT delivered FROM uses WHERE address = 'app/m1'", [], |r| r.get(0)).unwrap();
    assert_eq!(loaded, 1, "the job loads the uses file into the index");
}

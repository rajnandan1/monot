//! Codex sessions in the daily stats and in `monot stats`. Every text here is made up.

mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

/// UTC+05:30 all year, so a line at 20:00 UTC counts on the next local day.
const TZ: &str = "Asia/Kolkata";
const DAY: &str = "2026-01-10";
const CLAUDE: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const CODEX: &str = "01a1c000-0000-7000-8000-000000000001";
const RECORD: &str = "app/handoffs/feat--abc-12";

/// A made-up user home: `HOME` is `root`, the Monot home is `root/.monot`, the Codex home `root/.codex`.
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
        let root =
            std::env::temp_dir().join(format!("monot-codex-stats-{name}-{}", std::process::id()));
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
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    fn log(&self, lines: &[Value]) {
        self.append(".monot/log/monot.jsonl", lines);
    }

    fn logged(&self, event: &str) -> Vec<Value> {
        let log = fs::read_to_string(self.path(".monot/log/monot.jsonl")).unwrap();
        log.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|l| l["event"] == event)
            .collect()
    }

    fn run(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_monot"))
            .args(args)
            .clean_env()
            .env("HOME", &self.root)
            .env("MONOT_HOME", self.path(".monot"))
            .env("MONOT_UPDATE", "0")
            .env("TZ", TZ)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    }

    fn job(&self) {
        let _ = fs::remove_file(self.path(".monot/stats/state.json"));
        self.run(&["stats", "--job"]);
    }

    fn row(&self) -> Value {
        let rows = fs::read_to_string(self.path(".monot/stats/daily.jsonl")).unwrap();
        let mut rows = rows
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        rows.find(|r| r["day"] == DAY).unwrap()
    }

    /// The lines of `monot stats` for the day, without the line on the rows' age.
    fn stats(&self) -> Vec<String> {
        self.run(&["stats", DAY, DAY])
            .lines()
            .skip(1)
            .map(str::to_string)
            .collect()
    }

    /// One Claude Code session: a prompt whose gate injection and pick its turn uses, and an extraction run.
    fn claude(&self) {
        let (at_prompt, sid) = ("2026-01-10T08:00:00Z", CLAUDE);
        self.log(&[
            recall(at_prompt, sid, 40, injected("go", "app/m1", json!({"identifiers": {"app/m1": ["KEY-42"]}}))),
            at("2026-01-10T08:00:05Z", json!({"event": "pick", "session": sid, "prompt_id": "p1", "memory": "app/m2",
                "identifiers": ["--tusk"], "tokens_in": 500, "tokens_out": 5, "cost": 0.0, "ms": 100})),
            at("2026-01-10T08:00:06Z", json!({"event": "deliver", "session": sid, "prompt_id": "p1", "memory": "app/m2"})),
            at("2026-01-10T08:10:00Z", json!({"event": "extract", "session": sid, "to": 10, "tokens_in": 3000,
                "tokens_out": 200, "cost": 0.2, "ms": 9000})),
        ]);
        self.append(
            &format!(".claude/projects/-w-app/{sid}.jsonl"),
            &[
                user("2026-01-10T08:00:00.020Z", "go", json!({"promptId": "p1", "gitBranch": "feat/abc-12"})),
                json!({"type": "assistant", "timestamp": "2026-01-10T08:00:09Z", "gitBranch": "feat/abc-12",
                    "message": {"id": "m1", "model": "claude-opus-5-5",
                        "usage": {"input_tokens": 10, "cache_creation_input_tokens": 90, "cache_read_input_tokens": 900},
                        "content": [{"type": "text", "text": "KEY-42 and --tusk it is"}]}}),
            ],
        );
    }

    /// One Codex session of two prompts: the first edits a file, the second gets a record by the return route, and a
    /// gate injection and a pick that its turn uses.
    fn codex(&self) {
        let sid = CODEX;
        let coded = |line: Value| with(line, json!({"coding_agent": "codex"}));
        let second = ms("2026-01-10T09:01:00Z");
        self.log(&[
            coded(recall("2026-01-10T09:00:00Z", sid, 40, json!({"prompt_hash": fnv("edit it")}))),
            coded(recall_at(second, sid, 40, injected("go on", "app/m1", json!({"identifiers": {"app/m1": ["KEY-42"]}})))),
            coded(json!({"event": "pushed", "session": sid, "how": "return", "address": RECORD, "branch": "feat/abc-12",
                "aliases": [], "chars": 400, "at": second + 10})),
            coded(at("2026-01-10T09:01:05Z", json!({"event": "pick", "session": sid, "prompt_id": "q2",
                "memory": "app/m2", "identifiers": ["--tusk"], "tokens_in": 1000, "tokens_out": 10, "ms": 100}))),
            coded(at("2026-01-10T09:01:06Z", json!({"event": "deliver", "session": sid, "prompt_id": "q2",
                "memory": "app/m2"}))),
            coded(at("2026-01-10T09:10:00Z", json!({"event": "extract", "session": sid, "to": 10, "tokens_in": 20000,
                "tokens_out": 300, "ms": 9000}))),
        ]);
        let item = |iso: &str, turn: &str, item: Value| {
            json!({"timestamp": iso, "type": "event_msg",
                "payload": {"type": "item_completed", "turn_id": turn, "item": item}})
        };
        let asked = |iso: &str, turn: &str, text: &str| {
            item(
                iso,
                turn,
                json!({"type": "UserMessage", "content": [{"type": "text", "text": text}]}),
            )
        };
        let answered = |iso: &str, turn: &str, text: &str| {
            item(
                iso,
                turn,
                json!({"type": "AgentMessage", "content": [{"type": "Text", "text": text}]}),
            )
        };
        let tokens = |iso: &str| {
            json!({"timestamp": iso, "type": "token_usage_record",
                "payload": {"usage": {"input_tokens": 1000, "cached_input_tokens": 800, "output_tokens": 50}}})
        };
        self.append(
            &rollout(sid),
            &[
                first_line(sid, "paginated"),
                json!({"timestamp": "2026-01-10T09:00:00Z", "type": "turn_context", "payload": {"model": "gpt-6.1-sol"}}),
                asked("2026-01-10T09:00:00.020Z", "q1", "edit it"),
                item("2026-01-10T09:00:04Z", "q1", json!({"type": "FileChange",
                    "changes": {"/w/app/src/x.rs": {"type": "update"}}})),
                tokens("2026-01-10T09:00:09Z"),
                asked("2026-01-10T09:01:00.020Z", "q2", "go on"),
                answered("2026-01-10T09:01:09Z", "q2", "KEY-42 and --tusk it is"),
                tokens("2026-01-10T09:01:10Z"),
            ],
        );
    }
}

fn rollout(sid: &str) -> String {
    format!(".codex/sessions/2026/01/10/rollout-2026-01-10T14-30-00-{sid}.jsonl")
}

fn first_line(sid: &str, history_mode: &str) -> Value {
    json!({"timestamp": "2026-01-10T09:00:00Z", "type": "session_meta", "payload": {"id": sid, "source": "cli",
        "cwd": "/w/app", "cli_version": "0.180.0", "model_provider": "openai", "history_mode": history_mode,
        "git": {"branch": "feat/abc-12"}}})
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
    let frac = iso
        .get(20..23)
        .and_then(|f| f.parse::<i64>().ok())
        .unwrap_or(0);
    ((days * 86400 + n(11..13) * 3600 + n(14..16) * 60 + n(17..19)) * 1000 + frac) as u64
}

fn with(mut line: Value, extra: Value) -> Value {
    line.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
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
    with(
        json!({"prompt_hash": fnv(prompt), "candidates": [{"address": address}], "injected": [address]}),
        extra,
    )
}

fn fnv(text: &str) -> String {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{h:016x}")
}

fn user(iso: &str, text: &str, extra: Value) -> Value {
    with(
        json!({"type": "user", "timestamp": iso, "message": {"content": text}}),
        extra,
    )
}

fn tokens(runs: u64, input: u64, output: u64) -> Value {
    json!({"runs": runs, "input": input, "output": output})
}

#[test]
fn a_day_with_a_codex_session_has_a_block_of_the_same_fields_over_only_codex() {
    let h = Home::new("block");
    h.claude();
    h.codex();
    h.job();
    let row = h.row();
    assert_eq!(
        (&row["sessions"], &row["prompts"], &row["injections"]),
        (&json!(2), &json!(3), &json!(2))
    );
    assert_eq!(row["used_signal"], json!({"yes": 2, "judged": 2}));
    assert_eq!(row["picks_used"], json!({"yes": 2, "judged": 2}));
    let codex = &row["codex"];
    assert_eq!(
        (&codex["sessions"], &codex["prompts"], &codex["injections"]),
        (&json!(1), &json!(2), &json!(1))
    );
    assert_eq!(codex["used_signal"], json!({"yes": 1, "judged": 1}));
    assert_eq!(codex["picks_used"], json!({"yes": 1, "judged": 1}));
    assert_eq!(
        codex["cached_input"],
        json!({"read": 1600, "total": 2000}),
        "input_tokens holds the cached ones"
    );
    assert_eq!(codex["models"]["gpt-6.1-sol"]["sessions"], 1);
    assert_eq!(
        codex["model_tokens"],
        json!({"picks": tokens(1, 1000, 10), "extraction": tokens(1, 20000, 300)})
    );
    assert_eq!(codex["pushes"], json!({"return": 1}));
    assert_eq!(
        codex["right_pushes"],
        json!({"right": 1, "wrong": 0, "unjudged": 0})
    );
    assert_eq!(
        codex["late_pushes"],
        json!({"late": 0, "judged": 0}),
        "a push by return is not judged as late"
    );
    let mut fields: Vec<&String> = row.as_object().unwrap().keys().collect();
    fields.retain(|k| !["codex", "day", "written_at", "versions"].contains(&k.as_str()));
    fields.sort();
    assert_eq!(
        codex.as_object().unwrap().keys().collect::<Vec<_>>(),
        fields
    );
}

const TOTAL: &str = "total - - ";
const CLAUDE_TOKENS: &str = "Model tokens of Monot's own claude calls, cached input included: picks 1 runs, 500 in, \
    5 out; extraction 1 runs, 3000 in, 200 out.";
const CODEX_TOKENS: &str = "Model tokens of Monot's own codex calls, cached input included: picks 1 runs, 1000 in, \
    10 out; extraction 1 runs, 20000 in, 300 out.";

/// The whole of `monot stats` for the home of `claude()`, as 0.28.0 printed it.
fn claude_text() -> Vec<&'static str> {
    vec![
        "day versions sessions prompts injections used_signal push_used picks_delivered picks_used typed_used pushes \
         right_pushes late_pushes extraction_runs facts_new facts_replaced facts_reconciled strikes cost_usd hook_ms errors",
        "2026-01-10 - 1 1 1 1/1 0/0 1 1/1 2/2 0 0/0 0/0 1 0 0 0 0 0.20 40/40 0",
        "total - - 1 1 1/1 0/0 1 1/1 2/2 0 0/0 0/0 1 0 0 0 0 0.20 - 0",
        "Extraction cost per used memory: 0.10 USD (0.20 USD of extraction over 2 used-signal yes: 1 injections, 1 picks).",
        CLAUDE_TOKENS,
        "Added tokens, estimated as characters / 4: injections 0, picks 0, pushes 0. Cached input share: 900/1000 \
         tokens (90%).",
        "Hot cache: 0 memories delivered, 0 added tokens, used signal 0/0.",
        "Grep matches: 0 memories delivered, used signal 0/0.",
        "By model, sessions counted once a day: claude-opus-5-5: sessions 1, injections 1, used_signal 1/1.",
    ]
}

/// `home` holds Monot in Codex too, with a Codex transcript that no log line names.
fn add_monot_in_codex(home: &Home) {
    fs::create_dir_all(home.path(".codex/plugins/cache/monot/monot")).unwrap();
    home.append(&rollout(CODEX), &[first_line(CODEX, "paginated")]);
}

#[test]
fn a_home_with_only_claude_code_gives_the_row_and_the_text_of_before() {
    let h = Home::new("claude-only");
    h.claude();
    h.job();
    let mut row = h.row();
    row.as_object_mut().unwrap().remove("written_at");
    assert_eq!(row, serde_json::from_str::<Value>(CLAUDE_ROW).unwrap());
    assert_eq!(h.stats(), claude_text());
    add_monot_in_codex(&h);
    h.job();
    assert!(h.row().get("codex").is_none());
    assert_eq!(
        h.stats(),
        claude_text(),
        "Monot in both and no Codex session yet prints the text of before"
    );
}

#[test]
fn a_home_with_both_says_each_agents_numbers_and_model_tokens() {
    let h = Home::new("both");
    h.claude();
    h.codex();
    let text = h.stats();
    let total = text.iter().position(|l| l.starts_with(TOTAL)).unwrap();
    assert_eq!(
        text[total + 1..total + 5],
        [
            "Extraction cost per used memory: 0.05 USD (0.20 USD of extraction over 4 used-signal yes: 2 injections, \
             2 picks). Extraction of Codex sessions is not in it, because codex reports no cost.",
            "By coding agent: Claude Code: sessions 1, prompts 1, injections 1, used_signal 1/1, picks_used 1/1; Codex: \
             sessions 1, prompts 2, injections 1, used_signal 1/1, picks_used 1/1.",
            CLAUDE_TOKENS,
            CODEX_TOKENS,
        ]
    );
}

#[test]
fn a_home_with_only_codex_says_no_word_about_claude_and_no_cost() {
    let h = Home::new("codex-only");
    h.codex();
    let text = h.stats();
    let day: Vec<&str> = text[1].split(' ').collect();
    assert_eq!((day[0], day[18]), (DAY, "0.00"));
    let total = text.iter().position(|l| l.starts_with(TOTAL)).unwrap();
    assert_eq!(
        text[total + 1..total + 3],
        [
            "Extraction cost per used memory: -, because codex reports no cost.",
            CODEX_TOKENS
        ]
    );
    assert!(text[total + 3].starts_with("Added tokens"), "{text:?}");
    assert!(!text.join("\n").contains("Claude"));
    assert!(!text.join("\n").contains("claude"));
}

/// A Codex session with a gate injection, whose transcript the caller writes.
fn injected_codex_session(h: &Home, sid: &str) {
    let line = recall(
        "2026-01-10T09:00:00Z",
        sid,
        40,
        injected(
            "go",
            "app/m3",
            json!({"identifiers": {"app/m3": ["KEY-7"]}}),
        ),
    );
    h.log(&[with(line, json!({"coding_agent": "codex"}))]);
}

#[test]
fn a_transcript_that_monot_cannot_read_gives_no_turns_and_one_unread_line() {
    let h = Home::new("unread");
    let (damaged, legacy) = (
        "01a1c000-0000-7000-8000-000000000002",
        "01a1c000-0000-7000-8000-000000000003",
    );
    injected_codex_session(&h, damaged);
    injected_codex_session(&h, legacy);
    let packed = h.path(&format!("{}.zst", rollout(damaged)));
    fs::create_dir_all(packed.parent().unwrap()).unwrap();
    fs::write(packed, b"not a zstd frame").unwrap();
    h.append(&rollout(legacy), &[first_line(legacy, "legacy")]);

    h.stats();
    assert!(h.logged("unread").is_empty(), "monot stats writes nothing");
    h.job();
    let row = h.row();
    assert_eq!(
        (&row["injections"], &row["used_signal"], &row["errors"]),
        (&json!(2), &json!({"yes": 0, "judged": 0}), &json!(0))
    );
    let mut unread: Vec<Value> = h.logged("unread");
    unread.sort_by_key(|l| l["session"].to_string());
    unread.iter_mut().for_each(|l| {
        l.as_object_mut().unwrap().remove("at");
    });
    assert_eq!(
        unread,
        [
            json!({"event": "unread", "session": damaged, "codex_version": "", "history_mode": "", "coding_agent": "codex"}),
            json!({"event": "unread", "session": legacy, "codex_version": "0.180.0", "history_mode": "legacy",
                "coding_agent": "codex"}),
        ]
    );
    assert_eq!(
        fs::read_to_string(h.path(".monot/uses.jsonl")).unwrap(),
        "",
        "no delivery without a use"
    );
    assert!(
        !h.path(".monot/codex-unread").exists(),
        "only a live session writes the marker"
    );
    h.job();
    assert_eq!(h.logged("unread").len(), 2, "one line for each session");
}

#[test]
fn a_session_that_no_model_reads_is_no_extraction_run() {
    let h = Home::new("skip");
    h.codex();
    let skip = json!({"event": "extract", "session": "01a1c000-0000-7000-8000-000000000004", "from": 0, "to": 9,
        "skip": "model provider", "coding_agent": "codex"});
    h.log(&[at("2026-01-10T09:20:00Z", skip)]);
    h.job();
    let row = h.row();
    assert_eq!(
        (&row["extraction_runs"], &row["codex"]["extraction_runs"]),
        (&json!(1), &json!(1))
    );
}

#[test]
fn a_codex_turn_takes_the_branch_that_the_capture_job_noted() {
    let h = Home::new("branches");
    h.codex();
    let entry =
        json!({"coding_agent": "codex", "branches": [[ms("2026-01-10T08:00:00Z"), "feat/other"]]});
    fs::create_dir_all(h.path(".monot/extract")).unwrap();
    fs::write(
        h.path(&format!(".monot/extract/{CODEX}.json")),
        entry.to_string(),
    )
    .unwrap();
    h.job();
    // The session never was on the pushed record's branch, whatever the first line of its transcript says.
    assert_eq!(
        h.row()["codex"]["right_pushes"],
        json!({"right": 0, "wrong": 1, "unjudged": 0})
    );
}

/// The log lines and the rollout of one Codex session whose prompt is `fix src/held.rs`: the memory `app/m`, with these
/// identifiers on its line, comes by each of the five routes, and `answer` is what the turn says.
fn every_route(h: &Home, sid: &str, ids: Value, answer: &str) {
    let start = ms("2026-01-10T09:00:00Z");
    let line = injected("fix src/held.rs", "app/m", json!({"identifiers": {"app/m": ids}}));
    let event = |event: &str, extra: Value| {
        let id = format!("{sid}-q1");
        with(json!({"event": event, "session": sid, "prompt_id": id, "at": start + 10, "coding_agent": "codex"}), extra)
    };
    h.log(&[
        with(recall_at(start, sid, 40, line), json!({"coding_agent": "codex"})),
        event("pick", json!({"memory": "app/m", "identifiers": ids})),
        event("deliver", json!({"memory": "app/m"})),
        event("hot", json!({"memory": "app/m", "identifiers": ids})),
        event("pushed", json!({"address": "app/handoffs/m", "how": "settle", "branch": "a", "aliases": [], "identifiers": ids})),
        event("grep_match", json!({"memories": ["app/m"], "unsearched": {"app/m": ids}})),
    ]);
    turns(h, sid, &[("2026-01-10T09:00:01Z", "fix src/held.rs", answer)]);
}

/// A rollout of turns `<sid>-q1`, `<sid>-q2`, …, each a time, a prompt and the answer.
fn turns(h: &Home, sid: &str, each: &[(&str, &str, &str)]) {
    let mut lines = vec![first_line(sid, "paginated")];
    for ((iso, prompt, answer), n) in each.iter().zip(1..) {
        for item in [
            json!({"type": "UserMessage", "content": [{"type": "text", "text": prompt}]}),
            json!({"type": "AgentMessage", "content": [{"type": "Text", "text": answer}]}),
        ] {
            lines.push(json!({"timestamp": iso, "type": "event_msg",
                "payload": {"type": "item_completed", "turn_id": format!("{sid}-q{n}"), "item": item}}));
        }
    }
    h.append(&rollout(sid), &lines);
}

/// The same cases as `every_route_judges_a_memory_only_when_its_line_has_an_identifier_the_prompt_lacks` of
/// `tests/stats.rs`, with the same numbers.
#[test]
fn a_codex_memory_is_judged_only_when_its_line_has_an_identifier_the_prompt_lacks() {
    let h = Home::new("judged");
    let sid = |n: u64| format!("01a1c000-0000-7000-8000-0000000001{n:02}");
    let both = || json!(["src/held.rs", "KEY-42"]);
    every_route(&h, &sid(1), json!([]), "see app/m");
    every_route(&h, &sid(2), json!(["src/held.rs"]), "see app/m for src/held.rs");
    every_route(&h, &sid(3), both(), "see app/m");
    every_route(&h, &sid(4), both(), "KEY-42 it is");
    every_route(&h, &sid(5), both(), "src/held.rs is done");
    for (n, later) in [(6, "KEY-9 it is"), (7, "done")] {
        let hot = json!({"event": "hot", "session": sid(n), "memory": "app/m", "identifiers": ["src/held.rs", "KEY-9"],
                         "coding_agent": "codex"});
        h.log(&[at("2026-01-10T09:00:00Z", hot)]);
        turns(&h, &sid(n), &[
            ("2026-01-10T09:00:01Z", "fix src/held.rs for KEY-9", "see app/m"),
            ("2026-01-10T09:10:01Z", "go on", later),
        ]);
    }
    h.job();

    let row = h.row();
    let share = |yes: u64, judged: u64| json!({"yes": yes, "judged": judged});
    for row in [&row, &row["codex"]] {
        assert_eq!((&row["injections"], &row["used_signal"]), (&json!(5), &share(2, 3)), "{row}");
        assert_eq!((&row["picks_delivered"], &row["picks_used"]), (&json!(5), &share(2, 3)), "{row}");
        assert_eq!((&row["hot_delivered"], &row["hot_used"]), (&json!(7), &share(3, 5)), "{row}");
        assert_eq!(row["push_used"], json!({"settle": share(2, 3)}), "{row}");
        assert_eq!((&row["grep_delivered"], &row["grep_used"]), (&json!(5), &share(2, 3)), "{row}");
    }
    let uses = fs::read_to_string(h.path(".monot/uses.jsonl")).unwrap();
    assert!(uses.contains(r#""address":"app/m","delivered":10,"judged":6,"used":4,"#), "{uses}");
}

const CLAUDE_ROW: &str = r#"{"added_tokens":{"hot":0,"injections":0,"picks":0,"pushes":0},"cached_input":{"read":900,"total":1000},"day":"2026-01-10","echoes":0,"errors":0,"extraction_cost":0.2,"extraction_ms":9000,"extraction_runs":1,"facts":{"dropped":0,"new":0,"reconciled":0,"replaced":0,"skipped":0},"failed_sessions":0,"grep_delivered":0,"grep_used":{"judged":0,"yes":0},"hook_ms":{"median":40,"p95":40},"hot_delivered":0,"hot_used":{"judged":0,"yes":0},"identifier_rule":0,"index_size":0,"injections":1,"late_pushes":{"judged":0,"late":0},"model_tokens":{"extraction":{"input":3000,"output":200,"runs":1},"picks":{"input":500,"output":5,"runs":1}},"models":{"claude-opus-5-5":{"injections":1,"sessions":1,"used_signal":{"judged":1,"yes":1}}},"own_tool_calls":{},"pick_cost":0.0,"pick_drops":{},"pick_jobs":1,"pick_ms":100,"pick_skips":{},"picks":1,"picks_delivered":1,"picks_used":{"judged":1,"yes":1},"prompt_skips":{},"prompts":1,"push_used":{},"pushes":{},"redactions":0,"right_pushes":{"right":0,"unjudged":0,"wrong":0},"searched":1,"sessions":1,"stops":0,"strikes":0,"suggestions":0,"typed":{"injections":1,"picks_delivered":1,"picks_used":{"judged":1,"yes":1},"prompts":1,"push_used":{},"used_signal":{"judged":1,"yes":1}},"update_check":{},"used_signal":{"judged":1,"yes":1},"versions":[]}"#;

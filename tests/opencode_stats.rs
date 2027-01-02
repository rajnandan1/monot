//! The counts of `monot stats` over OpenCode sessions, whose turns come from the database.
mod opencode;

use opencode::*;
use serde_json::{Value, json};

const DAY: &str = "2026-01-05";
const RECORD: &str = "github.com/someone/app/handoffs/feat--abc-12";

fn log(w: &World, lines: &[Value]) {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    w.write("log/monot.jsonl", &(w.read("log/monot.jsonl") + &text));
}

/// The row of `DAY` that the daily job writes.
fn row(w: &World) -> Value {
    // Without the rows too, because an old day whose row is final is not counted again.
    for file in ["state.json", "daily.jsonl"] {
        let _ = std::fs::remove_file(w.monot().join("stats").join(file));
    }
    w.run(&["stats", "--job"], "");
    let rows = w.read("stats/daily.jsonl");
    rows.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|r| r["day"] == DAY).unwrap_or_else(|| panic!("{rows}"))
}

/// One session of two prompts: the first edits a file, the second gets a record by the return route, and a gate
/// injection and a pick that its turn uses.
fn session(w: &World) {
    let start = |n: i64| START + n * 60_000 - 20;
    let line = |at: i64, event: &str, extra: Value| {
        let mut line = json!({"event": event, "session": S1, "at": at, "coding_agent": "opencode"});
        line.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        line
    };
    let recall = |n: i64, prompt: &str, injected: Value| {
        line(start(n) + 41, "recall", json!({"started_at": start(n), "ended_at": start(n) + 40, "prompt_hash": fnv(prompt), "injected": injected,
             "candidates": [{"address": "app/m1"}], "identifiers": {"app/m1": ["KEY-42"]}}))
    };
    let picked = json!({"prompt_id": prompt_id(S1, 1), "memory": "app/m2", "identifiers": ["--tusk"], "ms": 100, "tokens_in": 0, "tokens_out": 0, "provider": "opencode"});
    log(w, &[
        recall(0, "edit it", json!([])),
        recall(1, "go on", json!(["app/m1"])),
        line(start(1) + 10, "pushed", json!({"how": "return", "address": RECORD, "branch": "feat/abc-12", "aliases": [], "chars": 400})),
        line(start(1) + 50, "pick", picked),
        line(start(1) + 60, "deliver", json!({"prompt_id": prompt_id(S1, 1), "memory": "app/m2"})),
        line(START + 600_000, "extract", json!({"to": 10, "tokens_in": 0, "tokens_out": 0, "provider": "opencode", "ms": 9000})),
    ]);
    w.session(S1);
    w.write(&format!("extract/{S1}.json"), &json!({"coding_agent": "opencode", "branches": [[START, "feat/abc-12"]]}).to_string());
    let edit = tool("edit", json!({"path": "src/x.rs"}), "", json!({"files": [{"file": "/w/app/src/x.rs", "patch": "+x"}]}));
    w.turn(S1, 0, "edit it", &[edit]);
    w.turn(S1, 1, "go on", &[text("KEY-42 and --tusk it is")]);
}

#[test]
fn a_day_with_an_opencode_session_has_a_block_of_the_same_fields_over_only_opencode() {
    let w = World::new("stats-block");
    session(&w);
    let row = row(&w);
    let block = &row["opencode"];
    for of in [&row, block] {
        assert_eq!((&of["sessions"], &of["prompts"], &of["injections"]), (&json!(1), &json!(2), &json!(1)), "{of}");
        assert_eq!((&of["used_signal"], &of["picks_used"]), (&json!({"yes": 1, "judged": 1}), &json!({"yes": 1, "judged": 1})), "{of}");
        assert_eq!(of["cached_input"], json!({"read": 80, "total": 200}), "{of}");
        assert_eq!(of["models"]["made-up-model"]["sessions"], 1, "{of}");
        assert_eq!(of["right_pushes"], json!({"right": 1, "wrong": 0, "unjudged": 0}), "{of}");
    }
    let runs = |n: u64| json!({"runs": n, "input": 0, "output": 0});
    assert_eq!(block["model_tokens"], json!({"picks": runs(1), "extraction": runs(1)}), "OpenCode says no token count, and the call still counts");
    assert!(row.get("codex").is_none(), "{row}");
    let mut fields: Vec<&String> = row.as_object().unwrap().keys().collect();
    fields.retain(|k| !["opencode", "day", "written_at", "versions"].contains(&k.as_str()));
    fields.sort();
    assert_eq!(block.as_object().unwrap().keys().collect::<Vec<_>>(), fields);
}

#[test]
fn a_session_of_the_claude_agent_provider_is_counted_once_as_an_opencode_session() {
    let w = World::new("stats-twice");
    w.install(true, false, true);
    session(&w);
    let once = row(&w);
    w.claude_transcript("cccccccc-0000-4000-8000-000000000001", "opencode", "2026-01-05T10:01:00.000Z", "go on", "KEY-42 and --tusk it is");
    let mut twice = row(&w);
    twice["written_at"] = once["written_at"].clone();
    assert_eq!(twice, once);
    assert_eq!((&twice["sessions"], &twice["opencode"]["sessions"]), (&json!(1), &json!(1)));
}

#[test]
fn a_home_with_only_opencode_says_no_word_about_the_others_and_no_cost() {
    let w = World::new("stats-text");
    session(&w);
    let text = w.run(&["stats", DAY, DAY], "");
    let line = "Monot's own calls through OpenCode, which does not say how many tokens they use: picks 1 runs; extraction 1 runs.";
    assert!(text.lines().any(|l| l == line) && !text.contains("cost"), "{text}");
    assert!(!text.to_lowercase().contains("claude") && !text.to_lowercase().contains("codex"), "{text}");
}

#[test]
fn a_home_with_each_agent_says_the_numbers_of_each() {
    let w = World::new("stats-each");
    session(&w);
    let other = |sid: &str, agent: Value| json!({"event": "recall", "session": sid, "started_at": START, "ended_at": START + 40, "prompt_hash": "0", "injected": [], "at": START + 41, "coding_agent": agent});
    log(&w, &[other("C", Value::Null), other("X", json!("codex"))]);
    let text = w.run(&["stats", DAY, DAY], "");
    let by = text.lines().find(|l| l.starts_with("By coding agent: ")).unwrap_or_else(|| panic!("{text}"));
    assert_eq!(by, "By coding agent: Claude Code: sessions 1, prompts 1, injections 0, used_signal 0/0, picks_used 0/0; Codex: \
                    sessions 1, prompts 1, injections 0, used_signal 0/0, picks_used 0/0; OpenCode: sessions 1, prompts 2, \
                    injections 1, used_signal 1/1, picks_used 1/1.");
}

#[test]
fn a_deleted_session_and_a_database_that_monot_cannot_read_give_no_turns_and_keep_the_other_counts() {
    let w = World::new("stats-gone");
    session(&w);
    w.sql("DELETE FROM session_v2", []);
    let gone = row(&w);
    assert_eq!((&gone["injections"], &gone["used_signal"]), (&json!(1), &json!({"yes": 0, "judged": 0})), "{gone}");
    w.sql("ALTER TABLE session_message RENAME TO session_event", []);
    assert_eq!(row(&w)["injections"], 1);
    std::fs::write(&w.db, "not a database, and long enough to be read as one".repeat(100)).unwrap();
    let _ = std::fs::remove_file(w.db.with_extension("db-wal"));
    assert_eq!(row(&w)["injections"], 1);
    assert!(w.log_of("error").is_empty() && w.log_of("unread").is_empty(), "{:?}", w.log());
}

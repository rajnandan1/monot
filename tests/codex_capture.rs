mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

// macOS sets close-on-exec on a new pipe in a second step, so a parallel test's spawn can inherit it.
static SPAWN: Mutex<()> = Mutex::new(());

const APP: &str = "github.com/someone/app";
const DAY: &str = "sessions/2026/01/05";
const GOAL: &str = "Build the walrus export for ABC-12, please do it step by step";
const RECORDED_ANSWER: &str = "Made-up final answer about the walrus export.";

/// Monot drops a path under a \u{60}/tmp/\u{60} folder as scratch, and Linux keeps its temp folder at /tmp, so there the worlds
/// live in the user's cache folder.
fn scratch() -> PathBuf {
    let tmp = std::env::temp_dir();
    if !tmp.starts_with("/tmp") {
        return tmp;
    }
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/monot-tests");
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A repo with a hand-made \u{60}.git\u{60}, a Monot home and a Codex home, all under one throwaway folder.
struct World {
    root: PathBuf,
    home: PathBuf,
    folder: PathBuf,
    env: Vec<(String, String)>,
}

impl World {
    fn new(name: &str) -> World {
        let root = scratch().join(format!("monot-codex-capture-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let folder = root.join("w");
        let home = root.join("home");
        let w = World {
            env: vec![
                ("HOME".into(), home.display().to_string()),
                (
                    "MONOT_HOME".into(),
                    home.join(".monot").display().to_string(),
                ),
                (
                    "CODEX_HOME".into(),
                    root.join("codex").display().to_string(),
                ),
                ("MONOT_UPDATE".into(), "0".into()),
                ("MONOT_POLL".into(), "0".into()),
                (
                    "PATH".into(),
                    format!("{}:/usr/bin:/bin", root.join("bin").display()),
                ),
                ("TZ".into(), "Asia/Kolkata".into()),
            ],
            root,
            home,
            folder: folder.clone(),
        };
        w.checkout(&folder, Some("feat/x"));
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::create_dir_all(w.root.join("codex").join(DAY)).unwrap();
        w.settings("extract = false\npick = false\n");
        // No test may reach a real model: both programs that Monot could call fail at once.
        fs::create_dir_all(w.root.join("bin")).unwrap();
        for program in ["claude", "codex"] {
            let path = w.root.join("bin").join(program);
            fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        w
    }

    fn monot(&self) -> PathBuf {
        self.home.join(".monot")
    }

    fn settings(&self, toml: &str) {
        fs::create_dir_all(self.monot()).unwrap();
        fs::write(self.monot().join("extract.toml"), toml).unwrap();
    }

    /// A checkout of the repo in \u{60}folder\u{60}, on \u{60}branch\u{60} or on a detached HEAD.
    fn checkout(&self, folder: &Path, branch: Option<&str>) {
        fs::create_dir_all(folder.join(".git/refs/heads")).unwrap();
        fs::create_dir_all(folder.join(".git/objects")).unwrap();
        fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        let head = match branch {
            Some(name) => {
                let r = folder.join(".git/refs/heads").join(name);
                fs::create_dir_all(r.parent().unwrap()).unwrap();
                fs::write(r, "1".repeat(40)).unwrap();
                format!("ref: refs/heads/{name}\n")
            }
            None => "0123456789abcdef0123456789abcdef01234567\n".into(),
        };
        fs::write(folder.join(".git/HEAD"), head).unwrap();
    }

    fn run(&self, args: &[&str], input: &str) -> String {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_monot"));
        cmd.args(args)
            .clean_env()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let guard = SPAWN.lock().unwrap();
        let mut child = cmd.spawn().unwrap();
        drop(guard);
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        String::from_utf8(out.stdout).unwrap()
    }

    /// A transcript in the Codex home, whose first line is \u{60}first\u{60}.
    fn transcript(&self, sid: &str, first: &Value) -> PathBuf {
        let path = self
            .root
            .join("codex")
            .join(DAY)
            .join(format!("rollout-2026-01-05T10-00-00-{sid}.jsonl"));
        fs::write(&path, format!("{first}\n")).unwrap();
        path
    }

    /// A recorded transcript of tests/codex, copied to the same place in this world's Codex home.
    fn recorded(&self, place: &str, id: &str) -> PathBuf {
        let name = format!("rollout-2026-01-05T10-00-00-00000000-0000-7000-8000-{id}");
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/codex")
            .join(place)
            .join(&name);
        let to = self.root.join("codex").join(place).join(&name);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(from, &to).unwrap();
        to
    }

    fn input(&self, sid: &str, path: &Path, cwd: &Path, extra: Value) -> Value {
        let mut input = json!({"session_id": sid, "transcript_path": path, "cwd": cwd.join("src"),
                               "model": "gpt-6-luna", "permission_mode": "default"});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        input
    }

    fn start(&self, s: &Sess, source: &str) -> String {
        let input = self.input(
            &s.sid,
            &s.path,
            &s.cwd,
            json!({"hook_event_name": "SessionStart", "source": source}),
        );
        self.run(&["handoff", "--codex"], &input.to_string())
    }

    fn recall(&self, s: &Sess, prompt: &str, turn_id: &str) -> String {
        let input = self.input(
            &s.sid,
            &s.path,
            &s.cwd,
            json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt, "turn_id": turn_id}),
        );
        self.run(&["recall", "--codex"], &input.to_string())
    }

    /// The detached writer of a Codex Stop, run in the foreground with the job input that the Stop hook pipes to it.
    fn stop(&self, s: &Sess, last: &str) {
        let len = fs::metadata(&s.path).map_or(0, |m| m.len());
        let input = self.input(&s.sid, &s.path, &s.cwd, json!({"hook_event_name": "Stop", "turn_id": "t",
            "stop_hook_active": false, "last_assistant_message": last, "coding_agent": "codex", "transcript_len": len}));
        self.run(&["capture", "--job"], &input.to_string());
    }

    fn record(&self, stem: &str) -> Option<String> {
        fs::read_to_string(
            self.monot()
                .join("repos")
                .join(APP)
                .join("handoffs")
                .join(format!("{stem}.md")),
        )
        .ok()
    }

    fn state(&self, sid: &str) -> Value {
        fs::read_to_string(self.monot().join(format!("sessions/{sid}.json")))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn entry_path(&self, sid: &str) -> PathBuf {
        self.monot().join(format!("extract/{sid}.json"))
    }

    fn entry(&self, sid: &str) -> Value {
        fs::read_to_string(self.entry_path(sid))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn change_entry(&self, sid: &str, change: impl FnOnce(&mut Value)) {
        let mut e = self.entry(sid);
        change(&mut e);
        fs::write(self.entry_path(sid), e.to_string()).unwrap();
    }

    fn log_of(&self, event: &str) -> Vec<Value> {
        fs::read_to_string(self.monot().join("log/monot.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|e| e["event"] == event)
            .collect()
    }

    /// Runs the extraction worker until `done`: the worker that a Stop started may hold the lock, and then a run exits.
    fn work_until(&self, what: &str, mut done: impl FnMut() -> bool) {
        wait_for(what, || {
            self.run(&["extract", "--job", "--codex"], "");
            done()
        });
    }

    fn unread(&self) -> Option<String> {
        fs::read_to_string(self.monot().join("codex-unread")).ok()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            // A hook's background job can outlive its test and write here, so remove until the folder stays gone.
            for _ in 0..20 {
                let _ = fs::remove_dir_all(&self.root);
                std::thread::sleep(std::time::Duration::from_millis(100));
                if !self.root.exists() {
                    break;
                }
            }
        }
    }
}

/// A made-up first line of a Codex transcript, with \u{60}extra\u{60} added to its payload.
fn first(sid: &str, extra: Value) -> Value {
    let mut payload = json!({"id": sid, "source": "cli", "originator": "codex-tui", "cli_version": "0.180.0",
        "model_provider": "openai", "cwd": "/home/dev/app", "history_mode": "paginated", "git": {"branch": "feat/x"}});
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({"timestamp": "2026-01-05T10:00:00.000Z", "type": "session_meta", "payload": payload})
}

/// The lines of the \u{60}n\u{60}th turn: a typed prompt and its answer, a minute apart from the next turn.
fn turn_lines(n: usize, ask: &str, answer: &str) -> Vec<Value> {
    let at = |s: u32| format!("2026-01-05T10:{n:02}:{s:02}.000Z");
    let id = format!("turn-{n}");
    let item = |s, item: Value| json!({"timestamp": at(s), "type": "event_msg", "payload": {"type": "item_completed", "turn_id": id, "item": item}});
    vec![
        json!({"timestamp": at(0), "type": "event_msg", "payload": {"type": "task_started", "turn_id": id}}),
        item(
            1,
            json!({"type": "UserMessage", "content": [{"type": "text", "text": ask}]}),
        ),
        item(
            2,
            json!({"type": "AgentMessage", "content": [{"type": "Text", "text": answer}]}),
        ),
    ]
}

fn append(path: &Path, lines: &[Value]) {
    let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

/// The ms since 1970 of 2026-01-05T10:<minute>:<second>Z, the day of the made-up turns.
fn ms(minute: i64, second: i64) -> i64 {
    (1_767_607_200 + minute * 60 + second) * 1000
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "waited too long for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One Codex session: its id, transcript and folder, and how many turns it has typed.
struct Sess {
    sid: String,
    path: PathBuf,
    cwd: PathBuf,
    n: usize,
}

impl Sess {
    fn new(w: &World, sid: &str, cwd: &Path, extra: Value) -> Sess {
        Sess {
            sid: sid.into(),
            path: w.transcript(sid, &first(sid, extra)),
            cwd: cwd.into(),
            n: 0,
        }
    }

    /// A typed turn: the prompt hook, the transcript lines, then the Stop. True when the prompt hook pushed a record.
    fn turn(&mut self, w: &World, ask: &str, answer: &str) -> bool {
        self.n += 1;
        let out = w.recall(self, ask, &format!("turn-{}", self.n));
        append(&self.path, &turn_lines(self.n, ask, answer));
        w.stop(self, answer);
        out.contains("Handoff record for branch")
    }
}

fn goal_of(rec: &str) -> &str {
    rec.split_once("## Goal\n")
        .map_or("", |(_, r)| r.lines().next().unwrap_or(""))
}

fn ask_of(rec: &str) -> &str {
    rec.split_once("## Last ask\n")
        .map_or("", |(_, r)| r.lines().next().unwrap_or(""))
}

fn answer_of(rec: &str) -> &str {
    rec.split_once("## Last answer\n")
        .map_or("", |(_, r)| r.lines().next().unwrap_or(""))
}

#[test]
fn the_stop_hook_of_a_codex_session_queues_it_with_its_coding_agent_and_writes_its_record() {
    let w = World::new("queue");
    let s = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000001",
        &w.folder,
        json!({}),
    );
    w.start(&s, "startup");
    append(
        &s.path,
        &turn_lines(1, "make the export retry on timeouts", "Retries are in."),
    );
    let input = w.input(
        &s.sid,
        &s.path,
        &s.cwd,
        json!({"hook_event_name": "Stop", "turn_id": "turn-1",
        "stop_hook_active": false, "last_assistant_message": "Retries are in."}),
    );
    assert_eq!(w.run(&["capture", "--codex"], &input.to_string()), "");
    // The state is saved after the record, so wait for both.
    wait_for("the record and the turn count", || {
        w.record("feat--x")
            .is_some_and(|r| answer_of(&r) == "Retries are in.")
            && w.state(&s.sid)["turns"] == 1
    });
    let e = w.entry(&s.sid);
    assert_eq!(e["coding_agent"], "codex", "{e}");
    assert_eq!(e["transcript"], json!(s.path), "{e}");
    assert_eq!(
        ask_of(&w.record("feat--x").unwrap()),
        "make the export retry on timeouts"
    );
    assert_eq!(w.state(&s.sid)["turns"], 1);
}

#[test]
fn going_back_switches_the_entry_to_the_newest_file_and_moves_the_cursor_back() {
    let w = World::new("back");
    let [oldest, older, newest] = [
        "000000000500",
        "000000000500_00000000-0000-7000-8000-000000000501",
        "000000000500_00000000-0000-7000-8000-000000000502",
    ]
    .map(|id| w.recorded(DAY, &format!("{id}.jsonl")));
    let sid = "00000000-0000-7000-8000-000000000500";
    let mut s = Sess {
        sid: sid.into(),
        path: oldest.clone(),
        cwd: w.folder.clone(),
        n: 0,
    };
    w.stop(&s, RECORDED_ANSWER);
    let e = w.entry(sid);
    assert_eq!(
        (e["transcript"].clone(), e.get("inherited")),
        (json!(oldest), None),
        "{e}"
    );
    let whole = fs::metadata(&oldest).unwrap().len();
    w.change_entry(sid, |e| e["cursor"] = json!(whole));

    s.path = older.clone();
    w.stop(&s, RECORDED_ANSWER);
    let e = w.entry(sid);
    assert_eq!(e["transcript"], json!(older), "{e}");
    assert_eq!(
        (e["inherited"].clone(), e["cursor"].clone()),
        (json!(11705), json!(11705)),
        "back to the kept part"
    );
    assert_eq!(
        ask_of(&w.record("feat--x").unwrap()),
        "T:PLAIN five, undone"
    );

    let past = 11705 + fs::metadata(&older).unwrap().len();
    w.change_entry(sid, |e| e["cursor"] = json!(past));
    s.path = newest.clone();
    w.stop(&s, RECORDED_ANSWER);
    let e = w.entry(sid);
    assert_eq!(
        (
            e["transcript"].clone(),
            e["inherited"].clone(),
            e["cursor"].clone()
        ),
        (json!(newest), json!(11705 + 6054), json!(11705 + 6054)),
        "{e}"
    );
    assert_eq!(ask_of(&w.record("feat--x").unwrap()), "T:PLAIN six");

    w.change_entry(sid, |e| e["cursor"] = json!(100));
    w.stop(&s, RECORDED_ANSWER);
    assert_eq!(
        w.entry(sid)["cursor"],
        100,
        "a cursor inside the kept part stays"
    );
}

#[test]
fn a_missing_older_file_still_gives_the_record_and_writes_a_log_line() {
    let w = World::new("missing");
    let newest = w.recorded(
        DAY,
        "000000000500_00000000-0000-7000-8000-000000000502.jsonl",
    );
    let s = Sess {
        sid: "00000000-0000-7000-8000-000000000500".into(),
        path: newest,
        cwd: w.folder.clone(),
        n: 0,
    };
    w.stop(&s, RECORDED_ANSWER);
    assert_eq!(ask_of(&w.record("feat--x").unwrap()), "T:PLAIN six");
    let missing = w.log_of("older_file_missing");
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert_eq!(missing[0]["session"], json!(s.sid));
}

#[test]
fn the_queue_entry_notes_the_branch_only_when_it_changed_at_the_end_of_a_turn() {
    let w = World::new("branches");
    let mut s = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000002",
        &w.folder,
        json!({}),
    );
    w.start(&s, "startup");
    s.turn(&w, "make the export retry on timeouts", "Retries are in.");
    s.turn(&w, "and log each retry", "Logged.");
    w.checkout(&w.folder, Some("feat/y"));
    s.turn(&w, "now the import side", "Done.");
    let e = w.entry(&s.sid);
    assert_eq!(
        e["branches"],
        json!([[ms(1, 1), "feat/x"], [ms(3, 1), "feat/y"]]),
        "{e}"
    );
}

#[test]
fn a_failed_git_read_ends_the_previous_branch_in_codex_history() {
    let w = World::new("unknown-branch");
    let mut s = Sess::new(&w, "c0000000-0000-7000-8000-000000000003", &w.folder, json!({}));
    w.start(&s, "startup");
    s.turn(&w, "fix the export", "Done.");
    w.checkout(&w.folder, Some("feat/y"));
    let mut env = w.env.clone();
    env.push(("PATH".into(), w.root.join("bin").display().to_string()));
    let no_git = World { env, root: w.root.clone(), folder: w.folder.clone(), home: w.home.clone() };
    s.turn(&no_git, "check the import", "Checked.");
    s.turn(&w, "finish the import", "Finished.");
    assert_eq!(w.entry(&s.sid)["branches"], json!([[ms(1, 1), "feat/x"], [ms(2, 1), ""], [ms(3, 1), "feat/y"]]));
}

#[test]
fn a_packed_and_an_archived_file_are_found_under_the_path_they_had() {
    let w = World::new("moved");
    let packed = w.recorded(DAY, "000000000800.jsonl.zst");
    let packed = PathBuf::from(packed.to_str().unwrap().strip_suffix(".zst").unwrap());
    let s = Sess {
        sid: "00000000-0000-7000-8000-000000000800".into(),
        path: packed,
        cwd: w.folder.clone(),
        n: 0,
    };
    w.stop(&s, RECORDED_ANSWER);
    assert_eq!(ask_of(&w.record("feat--x").unwrap()), "T:SHELL then packed");

    w.checkout(&w.folder, Some("feat/y"));
    let archived = w.recorded("archived_sessions", "000000000700.jsonl");
    let at_first = w
        .root
        .join("codex")
        .join(DAY)
        .join(archived.file_name().unwrap());
    let a = Sess {
        sid: "00000000-0000-7000-8000-000000000700".into(),
        path: at_first.clone(),
        cwd: w.folder.clone(),
        n: 0,
    };
    w.stop(&a, RECORDED_ANSWER);
    assert_eq!(
        ask_of(&w.record("feat--y").unwrap()),
        "T:PLAIN then archived"
    );

    let size = fs::metadata(&archived).unwrap().len();
    w.change_entry(&a.sid, |e| e["cursor"] = json!(size));
    let gone = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000003",
        &w.folder,
        json!({}),
    );
    append(
        &gone.path,
        &turn_lines(1, "make the export retry on timeouts", "Retries are in."),
    );
    w.stop(&gone, "Retries are in.");
    fs::remove_file(&gone.path).unwrap();
    w.settings("pick = false\n");
    w.work_until("the deleted file's entry to go", || {
        !w.entry_path(&gone.sid).exists()
    });
    assert!(
        w.entry_path(&a.sid).exists(),
        "an archived file is not deleted"
    );
    assert!(
        w.entry_path(&s.sid).exists(),
        "a packed file is not deleted"
    );
    assert!(
        !w.entry_path(&gone.sid).exists(),
        "a deleted file's entry goes"
    );
}

#[test]
fn a_codex_file_that_gives_no_turn_never_moves_the_cursor_and_sets_held() {
    let w = World::new("held");
    let s = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000004",
        &w.folder,
        json!({}),
    );
    append(
        &s.path,
        &[
            json!({"timestamp": "2026-01-05T10:00:01.000Z", "type": "event_msg",
                             "payload": {"type": "task_started", "turn_id": "turn-1"}}),
        ],
    );
    w.stop(&s, "");
    w.change_entry(&s.sid, |e| e["ended"] = json!(true));
    w.settings("pick = false\n");
    let size = fs::metadata(&s.path).unwrap().len();
    w.work_until("held", || w.entry(&s.sid)["held"] == size);
    let e = w.entry(&s.sid);
    assert_eq!(
        (e["cursor"].clone(), e["held"].clone()),
        (json!(0), json!(size)),
        "{e}"
    );
    let runs = w.log_of("extract");
    assert!(
        runs.iter()
            .any(|r| r["session"] == json!(s.sid) && r["to"] == 0),
        "{runs:?}"
    );
}

#[test]
fn only_the_stop_compare_on_a_paginated_file_writes_codex_unread_and_a_later_readable_stop_removes_it()
 {
    let w = World::new("unread");
    let mut s = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000005",
        &w.folder,
        json!({}),
    );
    w.start(&s, "startup");
    w.stop(&s, "An answer that the file does not hold.");
    assert_eq!(w.unread().as_deref(), Some("0.180.0"));
    let unread = w.log_of("unread");
    assert_eq!(unread.len(), 1, "{unread:?}");
    assert_eq!(
        (
            &unread[0]["session"],
            &unread[0]["codex_version"],
            &unread[0]["history_mode"]
        ),
        (&json!(s.sid), &json!("0.180.0"), &json!("paginated"))
    );
    assert!(
        w.start(&s, "resume")
            .contains("Monot cannot read the session files of Codex 0.180.0")
    );

    s.turn(&w, "make the export retry on timeouts", "Retries are in.");
    assert_eq!(w.unread(), None, "a readable Stop removes it");

    append(&s.path, &turn_lines(2, "and log each retry", "Logged."));
    w.stop(&s, "Another answer that the file does not hold.");
    assert_eq!(
        w.unread().as_deref(),
        Some("0.180.0"),
        "a turn without the hook's answer is unreadable"
    );
    assert_eq!(w.log_of("unread").len(), 2);
}

#[test]
fn a_legacy_file_gets_the_fallback_record_and_only_a_log_line() {
    let w = World::new("legacy");
    let s = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000006",
        &w.folder,
        json!({"history_mode": "legacy"}),
    );
    w.start(&s, "startup");
    append(
        &s.path,
        &turn_lines(1, "make the export retry on timeouts", "Retries are in."),
    );
    w.stop(&s, "Retries are in.");
    assert_eq!(w.unread(), None);
    let unread = w.log_of("unread");
    assert_eq!(unread.len(), 1, "{unread:?}");
    assert_eq!(unread[0]["history_mode"], "legacy");
    let rec = w.record("feat--x").unwrap();
    assert_eq!(
        (ask_of(&rec), answer_of(&rec)),
        ("", "Retries are in."),
        "{rec}"
    );
    assert!(!rec.contains("make the export"), "the prompt is not stored");
    assert_eq!(w.state(&s.sid)["turns"], 1, "the turn still counts");
}

#[test]
fn a_turn_the_transcript_does_not_give_keeps_the_older_ask_and_takes_the_hooks_answer() {
    let w = World::new("fallback");
    let mut s = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000007",
        &w.folder,
        json!({}),
    );
    w.start(&s, "startup");
    s.turn(&w, "make the export retry on timeouts", "Retries are in.");
    fs::write(&s.path, format!("{}\n", first(&s.sid, json!({})))).unwrap();
    append(
        &s.path,
        &[
            json!({"timestamp": "2026-01-05T10:05:00.000Z", "type": "event_msg",
                             "payload": {"type": "item_done", "item": {"type": "user_message", "text": "and log each retry"}}}),
        ],
    );
    w.stop(&s, "Logged each retry.");
    let rec = w.record("feat--x").unwrap();
    assert_eq!(
        (ask_of(&rec), answer_of(&rec)),
        ("make the export retry on timeouts", "Logged each retry."),
        "{rec}"
    );
    assert_eq!(w.state(&s.sid)["turns"], 2, "the turn still counts");
    assert_eq!(w.unread().as_deref(), Some("0.180.0"));
}

#[test]
fn a_codex_pick_keys_on_the_turn_id() {
    let w = World::new("pick-key");
    w.settings("extract = false\npick = true\n");
    let s = Sess::new(
        &w,
        "c0000000-0000-7000-8000-000000000008",
        &w.folder,
        json!({}),
    );
    w.start(&s, "startup");
    w.recall(&s, "make the export retry on timeouts", "turn-9");
    wait_for("the pick line", || !w.log_of("pick").is_empty());
    let pick = &w.log_of("pick")[0];
    assert_eq!(
        (&pick["session"], &pick["prompt_id"]),
        (&json!(s.sid), &json!("turn-9")),
        "{pick}"
    );
}

const A: &str = "17000000-0000-4000-8000-000000000001";
const B: &str = "17000000-0000-4000-8000-000000000002";

#[test]
fn carry_a_detached_session_that_creates_a_branch_starts_its_record_from_the_waiting_turns() {
    let w = World::new("carry-create");
    w.checkout(&w.folder, None);
    let mut a = Sess::new(&w, A, &w.folder, json!({}));
    w.start(&a, "startup");
    a.turn(&w, GOAL, "Step 1 done, opened PR #77.");
    w.checkout(&w.folder, Some("codex/walrus"));
    a.turn(&w, "go on", "Step 2 done.");
    let rec = w.record("codex--walrus").unwrap();
    assert!(
        goal_of(&rec).contains("walrus") && rec.contains("#77"),
        "{rec}"
    );
    assert_eq!(answer_of(&rec), "Step 2 done.");
}

#[test]
fn carry_hand_off_from_a_detached_worktree_to_a_new_branch_forks_the_waiting_turns() {
    let w = World::new("carry-handoff");
    let wt = w.root.join("wt");
    w.checkout(&wt, None);
    let mut a = Sess::new(&w, A, &wt, json!({}));
    w.start(&a, "startup");
    a.turn(&w, GOAL, "Step 1 done, opened PR #77.");
    w.checkout(&w.folder, Some("codex/walrus"));
    let mut b = Sess::new(
        &w,
        B,
        &w.folder,
        json!({"forked_from_id": A, "history_base": {"thread_id": A, "end_byte_offset": 10}}),
    );
    w.start(&b, "fork");
    b.turn(&w, "run the tests here", "Tests pass.");
    let rec = w.record("codex--walrus").unwrap();
    assert!(
        goal_of(&rec).contains("walrus") && rec.contains("#77"),
        "{rec}"
    );
    assert_eq!(answer_of(&rec), "Tests pass.");
    assert!(
        w.state(A).get("waiting").is_some(),
        "the old session keeps its own copy"
    );
}

#[test]
fn carry_a_fork_into_another_checkout_still_gets_its_parents_left_out_rules() {
    let w = World::new("carry-rules");
    let repo = w.monot().join("repos").join(APP);
    fs::create_dir_all(&repo).unwrap();
    let rule = |name: &str, month: u32, day: u32, when: &str, description: &str| {
        let text = format!("---\nname: {name}\ndescription: {description}\nmetadata:\n  type: preference\nsource: s 2026-{month:02}-{day:02}T00:00:00.000Z\nby: you\n{when}---\n\n{description}\n");
        fs::write(repo.join(format!("{name}.md")), text).unwrap();
    };
    for i in 0..80 {
        rule(&format!("filler-{i:02}"), 5, 1 + i % 28, "", &format!("Habit filler {i:02} for this repo, written out in full so that the list grows past the hook cap"));
    }
    rule("web-rule", 1, 1, "when: file:web/**\n", "Old web rule");
    let a = Sess::new(&w, A, &w.folder, json!({}));
    w.start(&a, "startup");
    w.run(&["habits", "--codex"], &w.input(&a.sid, &a.path, &a.cwd, json!({"source": "startup"})).to_string());
    let wt = w.root.join("wt");
    w.checkout(&wt, None);
    let b = Sess::new(&w, B, &wt, json!({"forked_from_id": A}));
    w.run(&["habits", "--codex"], &w.input(&b.sid, &b.path, &b.cwd, json!({"source": "fork"})).to_string());
    let call = json!({"hook_event_name": "PostToolUse", "turn_id": "turn-1", "tool_name": "Bash", "tool_input": {"command": "cat ../web/a.js"}});
    let out = w.run(&["deliver", "--codex"], &w.input(&b.sid, &b.path, &b.cwd, call).to_string());
    assert!(out.contains(&format!("({APP}/web-rule)")), "{out}");
}

#[test]
fn carry_a_fork_of_a_compacted_session_still_saves_its_answer() {
    let w = World::new("carry-compacted");
    let mut a = Sess::new(&w, A, &w.folder, json!({}));
    w.start(&a, "startup");
    a.turn(&w, GOAL, "Step 1 done.");
    w.start(&a, "compact");
    let b = Sess::new(&w, B, &w.folder, json!({"forked_from_id": A}));
    w.start(&b, "fork");
    append(&b.path, &turn_lines(1, "go on", "Step 2 done."));
    w.stop(&b, "Step 2 done.");
    assert_eq!(answer_of(&w.record("feat--x").unwrap()), "Step 2 done.");
}

#[test]
fn carry_hand_off_to_a_worktree_on_the_same_branch_goes_on_with_the_old_sessions_record() {
    let w = World::new("carry-back");
    let mut a = Sess::new(&w, A, &w.folder, json!({}));
    w.start(&a, "startup");
    a.turn(&w, GOAL, "Step 1 done, opened PR #77.");
    a.turn(&w, "go on", "Step 2 done.");
    let wt = w.root.join("wt");
    w.checkout(&wt, Some("feat/x"));
    let mut b = Sess::new(&w, B, &wt, json!({"forked_from_id": A}));
    w.start(&b, "fork");
    assert!(
        !b.turn(&w, "now add the CSV header", "Header added."),
        "the fork already holds the record"
    );
    assert_eq!(
        ask_of(&w.record("feat--x").unwrap()),
        "now add the CSV header",
        "the ledger came along"
    );
    assert_eq!(
        w.state(B)["turns"],
        3,
        "the turn count came along on the same branch"
    );
    assert!(!b.turn(&w, "and the footer", "Footer added."));
}

#[test]
fn carry_a_session_that_starts_on_main_gives_the_same_record_as_before() {
    let w = World::new("carry-trunk");
    w.checkout(&w.folder, Some("main"));
    let mut a = Sess::new(&w, A, &w.folder, json!({}));
    w.start(&a, "startup");
    a.turn(&w, GOAL, "Step 1 done, opened PR #77.");
    assert!(w.state(A).get("waiting").is_none());
    w.checkout(&w.folder, Some("feat/t"));
    a.turn(&w, "go on", "Step 2 done.");
    let rec = w.record("feat--t").unwrap();
    assert_eq!(
        rec.split_once("\n---\n").unwrap().1,
        "## Last ask\ngo on\n## Last answer\nStep 2 done.\n"
    );
}

#[test]
fn carry_a_detached_session_that_checks_out_a_branch_with_a_record_adds_only_its_identifiers() {
    let w = World::new("carry-existing");
    w.checkout(&w.folder, Some("feat/old"));
    let mut o = Sess::new(
        &w,
        "17000000-0000-4000-8000-000000000009",
        &w.folder,
        json!({}),
    );
    w.start(&o, "startup");
    o.turn(
        &w,
        "Fix the otter import for ABC-9, it drops rows",
        "Fixed in commit abc1234.",
    );
    w.checkout(&w.folder, None);
    let mut a = Sess::new(&w, A, &w.folder, json!({}));
    w.start(&a, "startup");
    a.turn(&w, GOAL, "Step 1 done, opened PR #77.");
    w.checkout(&w.folder, Some("feat/old"));
    a.turn(&w, "go on", "Step 2 done.");
    let rec = w.record("feat--old").unwrap();
    assert!(
        goal_of(&rec).contains("otter") && rec.contains("#77"),
        "{rec}"
    );
    assert!(w.state(A).get("waiting").is_none());
}

#[test]
fn a_fork_into_a_detached_worktree_waits_and_a_new_worktree_chat_gets_no_record_of_its_start() {
    let w = World::new("carry-worktree");
    let mut a = Sess::new(&w, A, &w.folder, json!({}));
    w.start(&a, "startup");
    a.turn(&w, GOAL, "Step 1 done, opened PR #77.");
    let before = w.record("feat--x").unwrap();
    let wt = w.root.join("wt");
    w.checkout(&wt, None);

    let mut b = Sess::new(&w, B, &wt, json!({"forked_from_id": A}));
    w.start(&b, "fork");
    b.turn(&w, "try it in a clean tree", "It builds.");
    assert_eq!(
        w.record("feat--x").unwrap(),
        before,
        "a fork off feat/x does not write to feat/x"
    );
    assert!(
        w.state(B)["waiting"]
            .as_str()
            .unwrap()
            .contains("It builds.")
    );
    assert_eq!(
        w.state(B)["turns"],
        1,
        "the turn count stays with its branch"
    );

    let mut c = Sess::new(&w, "17000000-0000-4000-8000-000000000003", &wt, json!({}));
    w.start(&c, "startup");
    assert!(!c.turn(&w, "make the export retry on timeouts", "Retries are in."));
    assert!(
        c.turn(&w, "what is left on ABC-12?", "The tests."),
        "a prompt that names the ticket gets its record"
    );
    assert_eq!(w.record("feat--x").unwrap(), before);
}

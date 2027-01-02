mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

// macOS sets close-on-exec on a new pipe in a second step, so a parallel test's spawn can inherit it.
static SPAWN: Mutex<()> = Mutex::new(());

const RECORDED: &str = include_str!("codex/first_lines.jsonl");
const OWN_OFF: &str = "Monot is off in this session, because Codex was started with MONOT=0.";
const SHARED_OFF: &str = "Monot is off in every session of Codex's background server, because the server was started \
                          with MONOT=0. To turn Monot on again, run: codex app-server daemon stop. That also ends the \
                          Codex sessions that are running.";
const TOO_OLD: &str = "Monot needs Codex 0.157.0 or later. Update Codex to turn it on.";
const UNREAD: &str = "Monot cannot read the session files of Codex 0.180.0, so it stores nothing new from your Codex \
                      sessions. What it stored before still works. An update of Monot will fix this.";
const APP: &str = "github.com/someone/app";

fn notice(settings: &str) -> String {
    format!(
        "Monot stores memories after your sessions and picks fitting ones while you work. For both it makes background \
         calls through your own codex login. They count toward your plan's limits, or are billed with an API key. To \
         turn them off, set \u{60}extract = false\u{60} and \u{60}pick = false\u{60} in {settings}."
    )
}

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

/// Writes a program from a child process. A test that forks while this process holds the file open for writing would keep
/// it open, and Linux then refuses to start the program: "Text file busy".
fn program(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let script = r#"printf %s "$2" > "$1" && chmod 755 "$1""#;
    assert!(Command::new("/bin/sh").args(["-c", script, "sh"]).arg(path).arg(text).status().unwrap().success());
}

struct World {
    root: PathBuf,
    home: PathBuf,
    folder: PathBuf,
    env: Vec<(String, String)>,
}

impl World {
    fn new(name: &str) -> World {
        let root = scratch().join(format!("monot-codex-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let folder = root.join("w");
        fs::create_dir_all(folder.join(".git/refs/heads/feat")).unwrap();
        fs::create_dir_all(folder.join(".git/objects")).unwrap();
        fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        fs::write(folder.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        fs::create_dir_all(folder.join("src")).unwrap();
        let home = root.join("home");
        let env = vec![
            ("HOME".into(), home.display().to_string()),
            (
                "MONOT_HOME".into(),
                home.join(".monot").display().to_string(),
            ),
            ("MONOT_UPDATE".into(), "0".into()),
            ("MONOT_POLL".into(), "0".into()),
            (
                "PATH".into(),
                format!("{}:/usr/bin:/bin", root.join("bin").display()),
            ),
            ("TZ".into(), "Asia/Kolkata".into()),
        ];
        World {
            root,
            home,
            folder,
            env,
        }
    }

    fn monot(&self) -> PathBuf {
        self.home.join(".monot")
    }

    fn set(&mut self, key: &str, value: &str) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.into()));
    }

    fn unset(&mut self, key: &str) {
        self.env.retain(|(k, _)| k != key);
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.clean_env()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        cmd
    }

    fn output(&self, mut cmd: Command, input: &str) -> String {
        let guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = cmd.spawn().unwrap();
        drop(guard);
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        String::from_utf8(out.stdout).unwrap()
    }

    fn run(&self, args: &[&str], input: &str) -> String {
        let mut cmd = self.command(Path::new(env!("CARGO_BIN_EXE_monot")));
        cmd.args(args);
        self.output(cmd, input)
    }

    /// A Codex hook: \u{60}monot <hook> --codex\u{60} with Codex's hook input for a session whose transcript is \u{60}transcript\u{60}.
    fn hook(&self, hook: &str, sid: &str, transcript: Option<&Path>, extra: Value) -> String {
        self.run(
            &[hook, "--codex"],
            &input(self, sid, transcript, extra).to_string(),
        )
    }

    /// A transcript whose first line is \u{60}first\u{60}.
    fn transcript(&self, sid: &str, first: &Value) -> PathBuf {
        let path = self.root.join(format!("{sid}.jsonl"));
        fs::write(&path, format!("{first}\n")).unwrap();
        path
    }

    fn session(&self, sid: &str) -> PathBuf {
        self.transcript(
            sid,
            &first(json!("cli"), None, "codex-tui", "0.174.0-alpha.17"),
        )
    }

    fn log(&self) -> Vec<Value> {
        fs::read_to_string(self.monot().join("log/monot.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn log_of(&self, event: &str) -> Vec<Value> {
        self.log()
            .into_iter()
            .filter(|e| e["event"] == event)
            .collect()
    }

    fn memory(&self, dir: &Path, stem: &str, kind: &str, description: &str, body: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(format!("{stem}.md")),
            format!("---\nname: {stem}\ndescription: {description}\nmetadata:\n  type: {kind}\nsource: E 2026-01-02T03:04:05Z\n---\n\n{body}\n"),
        )
        .unwrap();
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

/// A made-up first line of a Codex transcript.
fn first(source: Value, thread_source: Option<&str>, originator: &str, version: &str) -> Value {
    json!({"timestamp": "2026-01-05T10:00:00.000Z", "type": "session_meta", "payload": {
        "id": "00000000-0000-7000-8000-000000000001", "source": source, "thread_source": thread_source,
        "originator": originator, "cli_version": version, "model_provider": "openai", "cwd": "/home/dev/app"}})
}

fn recorded(n: usize) -> Value {
    serde_json::from_str(RECORDED.lines().nth(n).unwrap()).unwrap()
}

fn input(w: &World, sid: &str, transcript: Option<&Path>, extra: Value) -> Value {
    let mut input = json!({"session_id": sid, "cwd": w.folder.join("src"), "hook_event_name": "SessionStart",
                           "model": "gpt-6-luna", "permission_mode": "default", "source": "startup"});
    if let Some(path) = transcript {
        input["transcript_path"] = json!(path);
    }
    input
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    input
}

fn message(out: &str) -> Option<String> {
    let v: Value = serde_json::from_str(out).unwrap();
    v["systemMessage"].as_str().map(str::to_string)
}

fn context(out: &str) -> String {
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_default();
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// The output is exactly one JSON object on one line.
fn one_object(out: &str) -> Value {
    assert_eq!(out.lines().count(), 1, "{out:?}");
    let v: Value = serde_json::from_str(out).unwrap();
    assert!(v.is_object(), "{out}");
    v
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

const HOOKS: [&str; 6] = [
    "handoff", "habits", "recall", "deliver", "capture", "extract",
];

#[test]
fn handoff_prints_an_empty_object_when_it_has_nothing_to_say() {
    let w = World::new("nothing");
    fs::create_dir_all(w.monot()).unwrap();
    fs::write(w.monot().join("codex-notice"), "").unwrap();
    let outside = w.root.join("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    let out = w.hook(
        "handoff",
        "S",
        Some(&w.session("S")),
        json!({"cwd": outside}),
    );
    assert_eq!(out, "{}\n");
    assert!(
        w.monot().join("sessions/S.json").exists(),
        "the session still starts"
    );
}

#[test]
fn each_skipped_session_prints_an_empty_object_and_leaves_no_trace_also_with_monot_off() {
    let mut w = World::new("skips");
    let cases: Vec<(&str, Option<PathBuf>, Value)> = vec![
        ("no transcript path", None, json!({})),
        (
            "a null transcript path",
            None,
            json!({"transcript_path": null}),
        ),
        (
            "a side chat",
            Some(w.transcript("side", &recorded(1))),
            json!({}),
        ),
        (
            "a subagent",
            Some(w.transcript("sub", &recorded(2))),
            json!({}),
        ),
        (
            "codex exec",
            Some(w.transcript("exec", &recorded(3))),
            json!({}),
        ),
        (
            "an MCP client",
            Some(w.transcript("mcp", &first(json!("mcp"), None, "x", "0.174.0"))),
            json!({}),
        ),
        (
            "a review",
            Some(w.transcript(
                "review",
                &first(json!({"subagent": "review"}), None, "codex-tui", "0.174.0"),
            )),
            json!({}),
        ),
        (
            "a later thread kind",
            Some(w.transcript(
                "later",
                &first(
                    json!("vscode"),
                    Some("code_review"),
                    "Codex Desktop",
                    "0.174.0",
                ),
            )),
            json!({}),
        ),
    ];
    for off in [false, true] {
        if off {
            w.set("MONOT", "0");
        }
        for (case, path, extra) in &cases {
            assert_eq!(
                w.hook("handoff", "S", path.as_deref(), extra.clone()),
                "{}\n",
                "{case}, MONOT=0: {off}"
            );
            for hook in &HOOKS[1..] {
                let extra = json!({"prompt": "make the export retry on timeouts", "prompt_id": "p1", "turn_id": "p1"});
                assert_eq!(
                    w.hook(hook, "S", path.as_deref(), extra),
                    "",
                    "{hook} in {case}"
                );
            }
            assert!(!w.home.exists(), "{case} leaves no trace");
        }
    }
}

#[test]
fn a_first_line_that_cannot_be_read_counts_as_skipped_and_writes_a_log_line() {
    let w = World::new("unreadable");
    let broken = w.root.join("broken.jsonl");
    fs::write(&broken, "not json\n").unwrap();
    for path in [broken, w.root.join("gone.jsonl")] {
        assert_eq!(w.hook("handoff", "S", Some(&path), json!({})), "{}\n");
        assert_eq!(
            w.hook(
                "recall",
                "S",
                Some(&path),
                json!({"prompt": "make the export retry on timeouts"})
            ),
            ""
        );
    }
    let skipped = w.log_of("skipped");
    assert_eq!(skipped.len(), 4, "{skipped:?}");
    assert!(
        skipped.iter().all(|e| e["session"] == "S"
            && e["coding_agent"] == "codex"
            && e["reason"] == "unreadable first line"),
        "{skipped:?}"
    );
    assert!(
        !w.monot().join("sessions").exists(),
        "nothing else is written"
    );
}

#[test]
fn a_session_notes_when_it_ran_with_monot_0() {
    let mut w = World::new("hidden");
    let path = w.transcript("own", &first(json!("cli"), None, "codex-tui", "0.174.0"));
    fs::create_dir_all(w.monot()).unwrap();
    let mut resume = |off| {
        w.set("MONOT", off);
        w.hook("handoff", "S", Some(&path), json!({"source": "resume"}));
        serde_json::from_str::<Value>(&fs::read_to_string(w.monot().join("hidden/S.json")).unwrap()).unwrap()[0].clone()
    };
    let (open, closed) = (resume("0"), resume(""));
    assert!(open[1] == i64::MAX && closed[0] == open[0] && closed[1] != open[1], "{open} {closed}");
}

#[test]
fn monot_off_shows_one_of_two_lines_by_the_first_line_and_wins_over_the_version_line() {
    let mut w = World::new("off");
    w.set("MONOT", "0");
    let own = w.transcript("own", &first(json!("cli"), None, "codex-tui", "0.174.0"));
    let shared = w.transcript(
        "shared",
        &first(json!("vscode"), None, "codex-tui", "0.174.0"),
    );
    let old = w.transcript("old", &first(json!("cli"), None, "codex-tui", "0.156.0"));
    for (path, line) in [(&own, OWN_OFF), (&shared, SHARED_OFF), (&old, OWN_OFF)] {
        let out = w.hook("handoff", "S", Some(path), json!({}));
        assert_eq!(one_object(&out), json!({"systemMessage": line}));
        assert_eq!(
            w.hook(
                "recall",
                "S",
                Some(path),
                json!({"prompt": "make the export retry on timeouts"})
            ),
            ""
        );
    }
    assert!(!w.home.exists());
}

#[test]
fn a_codex_below_0_157_0_gets_the_version_line_and_nothing_is_written() {
    let w = World::new("version");
    let old = w.transcript("old", &first(json!("cli"), None, "codex-tui", "0.156.0"));
    assert_eq!(
        one_object(&w.hook("handoff", "S", Some(&old), json!({}))),
        json!({"systemMessage": TOO_OLD})
    );
    for hook in &HOOKS[1..] {
        assert_eq!(
            w.hook(
                hook,
                "S",
                Some(&old),
                json!({"prompt": "make the export retry on timeouts"})
            ),
            "",
            "{hook}"
        );
    }
    assert!(!w.home.exists());
    for (sid, version) in [("A", "0.157.0"), ("B", "0.180.0-alpha.13")] {
        let path = w.transcript(sid, &first(json!("cli"), None, "codex-tui", version));
        let out = w.hook("handoff", sid, Some(&path), json!({}));
        assert_ne!(message(&out).as_deref(), Some(TOO_OLD), "{version}");
        assert!(
            w.monot().join(format!("sessions/{sid}.json")).exists(),
            "{version} runs"
        );
    }
}

#[test]
fn the_due_lines_come_in_one_message_in_order_and_a_skipped_session_leaves_them() {
    let w = World::new("due");
    let state = w.monot().join("update/state.json");
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    fs::write(
        &state,
        r#"{"attempted_at":1,"failures":0,"message":"Monot updated from 0.28.0 to 0.29.0."}"#,
    )
    .unwrap();
    fs::write(w.monot().join("codex-unread"), "0.180.0\n").unwrap();
    let side = w.transcript("side", &recorded(1));
    assert_eq!(w.hook("handoff", "Q", Some(&side), json!({})), "{}\n");
    assert!(
        fs::read_to_string(&state).unwrap().contains("0.29.0"),
        "the message waits"
    );
    assert!(!w.monot().join("codex-notice").exists(), "the notice waits");

    let out = w.hook("handoff", "S", Some(&w.session("S")), json!({}));
    let settings = w.monot().join("extract.toml").display().to_string();
    let v = one_object(&out);
    assert_eq!(
        v["systemMessage"],
        format!(
            "Monot updated from 0.28.0 to 0.29.0.\n{UNREAD}\n{}",
            notice(&settings)
        ),
        "{out}"
    );
    assert!(w.monot().join("codex-notice").exists());
    let out = w.hook("handoff", "T", Some(&w.session("T")), json!({}));
    assert_eq!(
        message(&out).as_deref(),
        Some(UNREAD),
        "the unread line shows while the file is there"
    );
}

#[test]
fn the_first_session_notice_shows_once_in_a_fresh_home_and_not_with_both_calls_off() {
    let mut w = World::new("notice");
    w.unset("MONOT_HOME");
    let out = w.hook("handoff", "S", Some(&w.session("S")), json!({}));
    assert_eq!(
        message(&out),
        Some(notice("~/.monot/extract.toml")),
        "{out}"
    );
    assert!(w.monot().join("extract.toml").exists() && w.monot().join("codex-notice").exists());
    assert_eq!(
        message(&w.hook("handoff", "T", Some(&w.session("T")), json!({}))),
        None
    );

    let w = World::new("notice-off");
    fs::create_dir_all(w.monot()).unwrap();
    fs::write(
        w.monot().join("extract.toml"),
        "extract = false\npick = false\n",
    )
    .unwrap();
    assert_eq!(
        message(&w.hook("handoff", "S", Some(&w.session("S")), json!({}))),
        None
    );
    assert!(!w.monot().join("codex-notice").exists());
}

#[test]
fn on_an_error_or_a_panic_handoff_prints_an_empty_object_and_logs_the_error() {
    let mut w = World::new("errors");
    assert_eq!(w.run(&["handoff", "--codex"], "not json"), "{}\n");
    w.set("MONOT_PANIC", "1");
    assert_eq!(
        w.hook("handoff", "S", Some(&w.session("S")), json!({})),
        "{}\n"
    );
    let errors = w.log_of("error");
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        errors
            .iter()
            .all(|e| e["cmd"] == "handoff" && e["coding_agent"] == "codex"),
        "{errors:?}"
    );
    assert!(
        errors[1]["error"].as_str().unwrap().contains("panic"),
        "{errors:?}"
    );
}

/// A program called \u{60}codex\u{60} that runs a shell: a link on macOS, whose \u{60}ps\u{60} names the path it was started from, and a
/// copy on Linux, whose /proc names the file.
fn fake_codex(w: &World) -> PathBuf {
    let dir = w.root.join("codex-app");
    fs::create_dir_all(&dir).unwrap();
    let codex = dir.join("codex");
    if cfg!(target_os = "linux") {
        assert!(Command::new("cp").arg("/bin/sh").arg(&codex).status().unwrap().success());
    } else {
        std::os::unix::fs::symlink("/bin/sh", &codex).unwrap();
    }
    codex
}

/// Runs a Codex hook as a child of \u{60}codex\u{60}.
fn under_codex(w: &World, codex: &Path, hook: &str, input: &Value) -> String {
    let mut cmd = w.command(codex);
    cmd.args([
        "-c",
        &format!("'{}' {hook} --codex; true", env!("CARGO_BIN_EXE_monot")),
    ]);
    w.output(cmd, &input.to_string())
}

#[test]
fn a_codex_hooks_processes_get_no_claude_variable_and_get_the_path_of_codex() {
    let mut w = World::new("job-env");
    let dumps = w.root.join("dumps");
    fs::create_dir_all(&dumps).unwrap();
    fs::create_dir_all(w.root.join("bin")).unwrap();
    let git = w.root.join("bin/git");
    program(&git, &format!("#!/bin/sh\nenv > '{}'/$$\nexit 1\n", dumps.display()));
    let bare = w.root.join("bare");
    fs::create_dir_all(bare.join(".git")).unwrap();
    // Monot asks git for the remote only when the config can name one that it cannot read.
    fs::write(bare.join(".git/config"), "[include]\n").unwrap();
    fs::create_dir_all(w.monot()).unwrap();
    fs::write(w.monot().join("extract.toml"), "pick = true\n").unwrap();
    for (k, v) in [
        ("CLAUDE_PLUGIN_ROOT", "/nowhere"),
        ("CLAUDE_PROJECT_DIR", "/private/tmp/claude-1/x"),
        ("CLAUDE_CODE_ENTRYPOINT", "sdk-cli"),
        ("CLAUDE_CODE_SESSION_ID", "M"),
    ] {
        w.set(k, v);
    }
    let codex = fake_codex(&w);
    let prompt = input(
        &w,
        "S",
        Some(&w.session("S")),
        json!({"cwd": bare, "hook_event_name": "UserPromptSubmit",
                       "prompt": "make the export retry on timeouts", "prompt_id": "p1", "turn_id": "p1"}),
    );
    under_codex(&w, &codex, "recall", &prompt);
    assert_eq!(
        w.log_of("recall").len(),
        1,
        "Claude Code's variables do not skip a Codex session"
    );
    wait_for("the pick job", || !w.log_of("pick").is_empty());
    let picks = w.log_of("pick");
    assert_eq!(
        picks[0]["coding_agent"], "codex",
        "the job learns the coding agent from its input: {picks:?}"
    );
    let envs: Vec<String> = fs::read_dir(&dumps)
        .unwrap()
        .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    let want = format!("MONOT_CODEX={}", codex.display());
    let jobs: Vec<&String> = envs
        .iter()
        .filter(|e| e.lines().any(|l| l.starts_with("MONOT_CODEX=")))
        .collect();
    assert!(!jobs.is_empty(), "the pick job ran git: {envs:?}");
    for env in jobs {
        assert!(env.lines().any(|l| l == want), "{env}");
        assert!(!env.lines().any(|l| l.starts_with("CLAUDE_")), "{env}");
    }
    assert!(
        envs.iter().any(|e| e.contains("CLAUDE_PLUGIN_ROOT=")),
        "the hook itself kept its variables"
    );

    let out = under_codex(
        &w,
        &codex,
        "handoff",
        &input(&w, "S", Some(&w.session("S")), json!({})),
    );
    one_object(&out);
    assert_eq!(
        fs::read_to_string(w.monot().join("codex-path")).unwrap(),
        format!("{}\n", codex.display())
    );
}

#[test]
fn session_end_starts_the_codex_worker() {
    let w = World::new("worker");
    fs::create_dir_all(w.monot()).unwrap();
    fs::write(
        w.monot().join("extract.toml"),
        "extract = false\npick = true\n",
    )
    .unwrap();
    w.hook(
        "extract",
        "S",
        Some(&w.session("S")),
        json!({"hook_event_name": "SessionEnd", "reason": "exit"}),
    );
    wait_for("the worker", || !w.log_of("extract").is_empty());
    let line = &w.log_of("extract")[0];
    assert!(
        line["off"].is_string() && line["coding_agent"] == "codex",
        "{line}"
    );
}

#[test]
fn with_codex_a_plugin_root_gives_no_plugin_warning_and_no_plugin_update() {
    let mut w = World::new("plugin");
    let plugin = w.root.join("plugins/cache/monot/monot/0.1.0");
    fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"version": "0.1.0"}"#,
    )
    .unwrap();
    fs::create_dir_all(w.root.join("bin")).unwrap();
    let claude = w.root.join("bin/claude");
    program(&claude, &format!("#!/bin/sh\ntouch '{}'\n", w.root.join("claude-ran").display()));
    w.set("CLAUDE_PLUGIN_ROOT", &plugin.display().to_string());
    w.unset("MONOT_UPDATE");
    let claude_code = w.run(&["handoff"], &input(&w, "C", None, json!({})).to_string());
    assert!(
        message(&claude_code).is_some_and(|m| m.contains("plugin 0.1.0")),
        "Claude Code still warns: {claude_code}"
    );
    let out = w.hook("handoff", "S", Some(&w.session("S")), json!({}));
    assert!(
        !out.contains("older than") && !out.contains("claude plugin update"),
        "{out}"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(!w.root.join("claude-ran").exists());
}

fn own_words(out: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_default();
    let text = format!(
        "{}\n{}",
        v["systemMessage"].as_str().unwrap_or(""),
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("")
    );
    text.lines()
        .filter(|l| !l.starts_with("- "))
        .map(str::to_string)
        .collect()
}

#[test]
fn with_codex_monots_own_words_name_codex_and_a_memory_keeps_its_words() {
    let w = World::new("said");
    let (global, repo) = (w.monot().join("global"), w.monot().join("repos").join(APP));
    w.memory(
        &global,
        "lint-first",
        "preference",
        "In Claude Code, run the linter before a push",
        "Run the linter first.",
    );
    for i in 0..120 {
        w.memory(&repo, &format!("habit-{i:03}"), "preference",
                 &format!("Habit {i:03} for this repo, written out in full so that the list grows past the hook cap"), "Body.");
    }
    w.memory(
        &repo,
        "export-retries",
        "gotcha",
        "Exports retry on timeouts",
        "Claude Code retries the export twice on timeouts before the batch seals.",
    );
    let app = |stem: &str| format!("{APP}/{stem}");
    let uses: String = [app("export-retries"), "global/lint-first".into()]
        .iter()
        .map(|a| json!({"address": a, "delivered": 9, "used": 5, "sessions_used": 4, "last_used": "2026-11-20"}).to_string() + "\n")
        .collect();
    fs::create_dir_all(w.monot().join("stats")).unwrap();
    fs::write(w.monot().join("uses.jsonl"), uses).unwrap();
    fs::write(
        w.monot().join("stats/state.json"),
        json!({"attempted_at": 4_000_000_000_u64}).to_string(),
    )
    .unwrap();
    fs::write(w.monot().join("extract.toml"), "pick = true\nhot = true\n").unwrap();

    let start = w.hook("handoff", "S", Some(&w.session("S")), json!({}));
    let habits = w.hook("habits", "S", Some(&w.session("S")), json!({}));
    let recall = w.hook(
        "recall",
        "T",
        Some(&w.session("T")),
        json!({"prompt": "why do exports retry on timeouts"}),
    );
    assert!(
        context(&start).contains("mcp__monot__history")
            && context(&start).contains("mcp__monot__recall"),
        "{start}"
    );
    assert!(
        context(&habits).contains("did not fit") && context(&habits).contains("mcp__monot__recall"),
        "{habits}"
    );
    assert!(
        context(&recall).starts_with("Recalled memories from earlier sessions (Monot)."),
        "{recall}"
    );
    for out in [&start, &habits, &recall] {
        for line in own_words(out) {
            assert!(
                !line.contains("mcp__plugin_monot_monot__") && !line.contains("Claude"),
                "{line}"
            );
        }
    }
    assert!(
        context(&habits)
            .contains("- global/lint-first: In Claude Code, run the linter before a push"),
        "{habits}"
    );
    assert!(
        context(&recall).contains("Claude Code retries the export"),
        "{recall}"
    );
    assert!(
        context(&start).contains("Claude Code retries the export"),
        "the hot cache keeps the memory's words: {start}"
    );
    let claude_code = w.run(&["habits"], &input(&w, "C", None, json!({})).to_string());
    assert!(
        context(&claude_code).contains("mcp__plugin_monot_monot__recall"),
        "Claude Code keeps its words"
    );
    assert!(
        w.log()
            .iter()
            .filter(|e| e["session"] == "C")
            .all(|e| e["coding_agent"].is_null())
    );
}

#[test]
fn a_home_without_claude_or_codex_runs_every_codex_hook_and_creates_neither() {
    let w = World::new("codex-only");
    let path = w.session("S");
    for hook in HOOKS {
        let extra = json!({"prompt": "make the export retry on timeouts", "turn_id": "t1", "tool_name": "Bash",
                           "last_assistant_message": "done", "stop_hook_active": false, "reason": "exit"});
        w.hook(hook, "S", Some(&path), extra);
    }
    assert!(w.monot().join("sessions/S.json").exists(), "the hooks ran");
    std::thread::sleep(Duration::from_millis(300));
    assert!(!w.home.join(".claude").exists(), "nothing in ~/.claude");
    assert!(!w.home.join(".codex").exists(), "no ~/.codex");
    assert!(w.log_of("error").is_empty(), "{:?}", w.log_of("error"));
}

#[test]
fn a_heartbeat_or_automation_prompt_gets_no_recall_no_record_and_no_pick() {
    let w = World::new("wake-up");
    let records = w.monot().join("repos").join(APP).join("handoffs");
    fs::create_dir_all(&records).unwrap();
    fs::write(
        records.join("feat--x.md"),
        "---\nrepo: github.com/someone/app\nbranch: feat/x\nfolder: /home/dev/app\naliases: ABC-12\nwriters: W\n\
         updated_at: 2099-01-01T00:00:00Z\nanswered_at: 2099-01-01T00:00:00Z\n---\n## Goal\nBuild the walrus export\n",
    )
    .unwrap();
    fs::write(w.monot().join("extract.toml"), "pick = true\n").unwrap();
    let path = w.session("S");
    let ask = |prompt: &str, id: &str| {
        let extra = json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt, "turn_id": id, "prompt_id": id});
        context(&w.hook("recall", "S", Some(&path), extra))
    };

    let heartbeat = "<heartbeat>\ncheck the walrus export of ABC-12";
    let automation =
        "Automation: walrus watch\nAutomation ID: walrus-watch\ncheck the walrus export of ABC-12";
    assert_eq!([ask(heartbeat, "p1"), ask(automation, "p2")], ["", ""]);
    let skipped: Vec<Value> = w
        .log_of("skipped")
        .iter()
        .map(|l| l["reason"].clone())
        .collect();
    assert_eq!(skipped, ["wake_up", "wake_up"]);
    assert!(w.log_of("pushed").is_empty() && w.log_of("recall").is_empty());

    let typed = ask("check the walrus export of ABC-12", "p3");
    assert!(
        typed.starts_with("Handoff record for branch feat/x"),
        "{typed}"
    );
    wait_for("the pick job", || !w.log_of("pick").is_empty());
    let picks = w.log_of("pick");
    assert!(picks.iter().all(|p| p["prompt_id"] == "p3"), "{picks:?}");
}

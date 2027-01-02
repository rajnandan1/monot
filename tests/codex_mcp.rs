mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, SystemTime};

const APP: &str = "github.com/someone/app";

/// Monot drops a path under a `/tmp/` folder as scratch, and Linux keeps its temp folder at /tmp, so there the worlds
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

struct World {
    root: PathBuf,
    home: PathBuf,
    folder: PathBuf,
}

impl World {
    fn new(name: &str) -> World {
        let root = scratch().join(format!("monot-codex-mcp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let w = World {
            home: root.join("home"),
            folder: root.join("app"),
            root,
        };
        repo(&w.folder, "app");
        fs::create_dir_all(&w.home).unwrap();
        w
    }

    fn monot(&self) -> PathBuf {
        self.home.join(".monot")
    }

    fn installed_in_claude_code(&self) {
        let dir = self.home.join(".claude/plugins");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("installed_plugins.json"),
            json!({"plugins": {"monot@monot": [{}]}}).to_string(),
        )
        .unwrap();
    }

    fn installed_in_codex(&self) {
        fs::create_dir_all(self.home.join(".codex/plugins/cache/monot/monot")).unwrap();
    }

    /// A Claude Code transcript of one turn, changed `age` seconds ago.
    fn claude(&self, id: &str, ask: &str, age: u64) {
        let dir = self.home.join(".claude/projects/-made-up");
        fs::create_dir_all(&dir).unwrap();
        let lines = [
            json!({"type": "user", "cwd": self.folder, "timestamp": "2026-01-10T08:00:00Z", "gitBranch": "feat/x", "message": {"content": ask}}),
            json!({"type": "assistant", "cwd": self.folder, "message": {"content": [{"type": "text", "text": "Done."}]}}),
        ];
        put(&dir.join(format!("{id}.jsonl")), &lines, age);
    }

    /// A Codex transcript under `sessions`, changed `age` seconds ago, with `meta` over the usual first line.
    fn codex(&self, id: &str, meta: Value, asks: &[&str], age: u64) -> PathBuf {
        let dir = self.home.join(".codex/sessions/2026/01/10");
        fs::create_dir_all(&dir).unwrap();
        let mut payload = json!({"id": id, "source": "cli", "cli_version": "0.180.0", "history_mode": "paginated", "cwd": self.folder,
            "git": {"branch": "feat/x", "repository_url": "https://github.com/someone/app.git"}});
        for (key, value) in meta.as_object().unwrap() {
            payload[key] = value.clone();
        }
        let mut lines = vec![
            json!({"timestamp": "2026-01-10T09:00:00Z", "type": "session_meta", "payload": payload}),
        ];
        for ask in asks {
            for item in [
                json!({"type": "UserMessage", "content": [{"type": "text", "text": ask}]}),
                json!({"type": "AgentMessage", "content": [{"type": "Text", "text": "Done."}]}),
            ] {
                lines.push(
                    json!({"timestamp": "2026-01-10T09:00:00Z", "type": "event_msg",
                    "payload": {"type": "item_completed", "turn_id": "t", "item": item}}),
                );
            }
        }
        let path = dir.join(format!("rollout-2026-01-10T09-00-00-{id}.jsonl"));
        put(&path, &lines, age);
        path
    }

    fn log(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.monot().join("log/monot.jsonl")).unwrap_or_default();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn repo(folder: &Path, name: &str) {
    fs::create_dir_all(folder.join(".git")).unwrap();
    let config = format!("[remote \"origin\"]\n\turl = git@github.com:someone/{name}.git\n");
    fs::write(folder.join(".git/config"), config).unwrap();
}

fn put(path: &Path, lines: &[Value], age: u64) {
    fs::write(
        path,
        lines
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect::<String>(),
    )
    .unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(age))
        .unwrap();
}

/// One JSON-RPC client over the server's pipes: each call reads lines until the reply with its id.
struct Mcp {
    child: Child,
    out: BufReader<ChildStdout>,
    next: u64,
    initialized: Value,
}

impl Mcp {
    fn start(w: &World, args: &[&str], folder: &Path, env: &[(&str, &str)]) -> Mcp {
        let mut child = Command::new(env!("CARGO_BIN_EXE_monot"))
            .args(args)
            .current_dir(folder)
            .clean_env()
            .env("HOME", &w.home)
            .env("MONOT_HOME", w.monot())
            .env("MONOT_UPDATE", "0")
            .env("PATH", "/usr/bin:/bin")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut m = Mcp {
            child,
            out,
            next: 0,
            initialized: Value::Null,
        };
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}});
        m.initialized = m.call("initialize", hello)["result"].clone();
        m.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        m
    }

    fn codex(w: &World) -> Mcp {
        Mcp::start(w, &["mcp", "--codex"], &w.folder, &[])
    }

    fn claude(w: &World) -> Mcp {
        Mcp::start(w, &["mcp"], &w.folder, &[])
    }

    fn send(&mut self, msg: Value) {
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(format!("{msg}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(
                self.out.read_line(&mut line).unwrap() > 0,
                "server closed before replying to {method}"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }

    /// The tool's text, with the session that Codex names in the call's `_meta`.
    fn tool_of(&mut self, session: Option<&str>, name: &str, args: Value) -> String {
        let mut params = json!({"name": name, "arguments": args});
        if let Some(session) = session {
            params["_meta"] = json!({"sessionId": session, "threadId": session});
        }
        let r = self.call("tools/call", params);
        let text = r["result"]["content"][0]["text"].as_str();
        text.unwrap_or_else(|| panic!("{r}")).to_string()
    }

    fn tool(&mut self, name: &str, args: Value) -> String {
        self.tool_of(None, name, args)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A save of its own, though other memories of the test look alike. One equal in text and description is still a repeat.
fn remember(name: &str) -> Value {
    json!({"text": "The heron limit is 40.", "description": "The heron limit is 40", "type": "decision", "scope": "repo", "name": name, "replaces": "none"})
}

fn remember_of(name: &str, text: &str) -> Value {
    let mut args = remember(name);
    args["text"] = json!(text);
    args
}

fn source(w: &World, name: &str) -> String {
    let text =
        fs::read_to_string(w.monot().join("repos").join(APP).join(format!("{name}.md"))).unwrap();
    let source = text
        .lines()
        .find_map(|l| l.strip_prefix("source: "))
        .unwrap();
    source.split(' ').next().unwrap().to_string()
}

/// A session starts or gets a prompt: Codex runs Monot's hook only after the user approved it.
fn hook(w: &World, id: &str, transcript: &Path) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_monot"))
        .args(["recall", "--codex"])
        .clean_env()
        .env("HOME", &w.home)
        .env("MONOT_HOME", w.monot())
        .env("MONOT_UPDATE", "0")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let input = json!({"session_id": id, "transcript_path": transcript, "cwd": w.folder, "prompt": "Count the heron."});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

const HOOKS_WAIT: &str = "Monot's hooks have not run in this session, so Monot injects nothing and records nothing. \
    Unless Codex was started with MONOT=0, they wait for your approval: in the Codex app, open Settings > Coding > Hooks and choose Trust all; \
    in the Codex CLI, start codex and choose Trust all and continue.";

fn blocks(m: &mut Mcp, session: &str, name: &str, args: Value) -> Vec<String> {
    let meta = json!({"sessionId": session, "threadId": session});
    let r = m.call(
        "tools/call",
        json!({"name": name, "arguments": args, "_meta": meta}),
    );
    let content = r["result"]["content"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"));
    content
        .iter()
        .map(|c| c["text"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn each_result_of_a_codex_session_without_a_hook_starts_with_the_approval_line() {
    let w = World::new("waiting");
    w.codex("waiting", json!({}), &["Count the heron."], 0);
    let mut m = Mcp::codex(&w);
    let found = blocks(&mut m, "waiting", "recall", json!({"query": "heron"}));
    assert_eq!(found, [HOOKS_WAIT, "No memory matches."]);
    let refused = blocks(&mut m, "waiting", "forget", json!({"id": "global/none"}));
    assert_eq!(refused, [HOOKS_WAIT, "no memory at global/none"]);
}

#[test]
fn a_session_in_which_a_hook_ran_has_no_approval_line() {
    let w = World::new("approved");
    let transcript = w.codex("approved", json!({}), &["Count the heron."], 0);
    let mut m = Mcp::codex(&w);
    hook(&w, "approved", &transcript);
    let found = blocks(&mut m, "approved", "recall", json!({"query": "heron"}));
    assert_eq!(found, ["No memory matches."]);
}

#[test]
fn a_session_that_the_hooks_skip_or_cannot_see_has_no_approval_line() {
    let w = World::new("skipped");
    w.codex(
        "script",
        json!({"source": "exec"}),
        &["Count the heron."],
        0,
    );
    w.codex(
        "side",
        json!({"source": "vscode", "thread_source": "user", "attached_thread": true}),
        &["Hi."],
        0,
    );
    w.codex("claude", json!({}), &["Count the heron."], 0);
    let mut m = Mcp::codex(&w);
    for session in ["script", "side", "no-transcript"] {
        let found = blocks(&mut m, session, "recall", json!({"query": "heron"}));
        assert_eq!(found, ["No memory matches."], "{session}");
    }
    let mut m = Mcp::claude(&w);
    let found = blocks(&mut m, "claude", "recall", json!({"query": "heron"}));
    assert_eq!(found, ["No memory matches."]);
}

#[test]
fn codex_names_the_session_in_each_call() {
    let w = World::new("session");
    let other = w.root.join("other");
    repo(&other, "other");
    let env = [
        ("CLAUDE_CODE_SESSION_ID", "from-env"),
        ("CLAUDE_PROJECT_DIR", other.to_str().unwrap()),
    ];
    let mut m = Mcp::start(&w, &["mcp", "--codex"], &w.folder, &env);

    m.tool_of(Some("one"), "remember", remember("first"));
    assert_eq!(
        source(&w, "first"),
        "one",
        "the repo is the server's folder and the session is the call's"
    );
    m.tool_of(
        Some("two"),
        "flag",
        json!({"address": format!("{APP}/first"), "note": "The limit is 50 now."}),
    );
    let flags = fs::read_to_string(w.monot().join("flags.jsonl")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(flags.trim()).unwrap()["session"],
        "two"
    );
    m.tool("remember", remember_of("second", "The heron limit is 40 per batch."));
    assert_eq!(
        source(&w, "second"),
        "mcp",
        "before Codex 0.156.0 a call names no session"
    );

    let calls: Vec<Value> = w
        .log()
        .into_iter()
        .filter(|e| e["event"] == "mcp")
        .collect();
    let seen: Vec<[&Value; 3]> = calls
        .iter()
        .map(|e| [&e["tool"], &e["session"], &e["coding_agent"]])
        .collect();
    assert_eq!(
        json!(seen),
        json!([
            ["remember", "one", "codex"],
            ["flag", "two", "codex"],
            ["remember", "mcp", "codex"]
        ])
    );

    let older = w.codex("older", json!({}), &["Find the heron."], 3600);
    let running = w.codex("running", json!({}), &["Count the heron."], 0);
    hook(&w, "older", &older);
    hook(&w, "running", &running);
    let listed = m.tool_of(Some("running"), "history", json!({}));
    assert!(
        listed.starts_with("older (Codex) ") && !listed.contains("running"),
        "{listed}"
    );
    let listed = m.tool_of(Some("older"), "history", json!({}));
    assert!(
        listed.starts_with("running (Codex) ") && !listed.contains("older"),
        "{listed}"
    );
    assert_eq!(m.tool("history", json!({})).lines().count(), 2);
    let found = m.tool_of(Some("running"), "history", json!({"query": "heron"}));
    assert!(
        found.starts_with("older (Codex) turn 0 ") && !found.contains("running"),
        "{found}"
    );

    m.tool_of(Some("running"), "remember", remember_of("third", "The heron limit is 40 per day."));
    let status = fs::read_to_string(w.monot().join("status/running")).unwrap();
    assert!(status.contains(" · lookups 2 · saved 1 · "), "{status}");
    let status = fs::read_to_string(w.monot().join("status/older")).unwrap();
    assert!(status.contains(" · lookups 1 · ") && !status.contains("saved"), "each call counts in its own session: {status}");
}

#[test]
fn a_claude_code_server_does_not_read_the_calls_meta() {
    let w = World::new("claude-meta");
    let mut m = Mcp::start(
        &w,
        &["mcp"],
        &w.folder,
        &[("CLAUDE_CODE_SESSION_ID", "from-env")],
    );
    m.tool_of(Some("from-meta"), "remember", remember("kept"));
    assert_eq!(source(&w, "kept"), "from-env");
}

/// The first word of each line: the session id of a listed session or of a search hit.
fn ids(text: &str) -> Vec<&str> {
    let mut ids: Vec<&str> = text.lines().map(|l| l.split(' ').next().unwrap()).collect();
    ids.sort();
    ids
}

fn heron_in_each(w: &World) {
    w.claude("claude-1", "What is the heron rule?", 7200);
    w.codex("codex-1", json!({}), &["The heron limit is 40."], 3600);
}

/// The list and the hits of `m`, which show the same sessions.
fn seen(m: &mut Mcp) -> Vec<String> {
    let listed = m.tool("history", json!({}));
    let found = m.tool("history", json!({"query": "heron"}));
    assert_eq!(ids(&listed), ids(&found), "{listed}\n{found}");
    ids(&listed).into_iter().map(str::to_string).collect()
}

#[test]
fn history_holds_both_coding_agents_when_monot_is_in_both() {
    let w = World::new("both");
    heron_in_each(&w);
    w.installed_in_claude_code();
    w.installed_in_codex();
    for mut m in [Mcp::codex(&w), Mcp::claude(&w)] {
        assert_eq!(seen(&mut m), ["claude-1", "codex-1"]);

        let listed = m.tool("history", json!({}));
        let lines: Vec<&str> = listed.lines().collect();
        assert_eq!(
            lines,
            [
                "codex-1 (Codex) 2026-01-10T09:00:00Z feat/x: The heron limit is 40.",
                "claude-1 2026-01-10T08:00:00Z feat/x: What is the heron rule?",
            ]
        );
        let found = m.tool("history", json!({"query": "heron"}));
        assert!(
            found.contains("codex-1 (Codex) turn 0 ") && found.contains("claude-1 turn 0 "),
            "{found}"
        );
        let read = m.tool("history", json!({"session": "codex-1"}));
        assert!(
            read.starts_with("Session codex-1 (Codex): turns 0 to 0 of 1, ")
                && read.ends_with("[user] The heron limit is 40.\n[assistant] Done."),
            "{read}"
        );
        let read = m.tool("history", json!({"session": "claude-1"}));
        assert!(
            read.starts_with("Session claude-1: turns 0 to 0 of 1, "),
            "{read}"
        );
    }
}

#[test]
fn history_never_opens_the_other_coding_agent_when_monot_is_in_one() {
    for (name, claude_code, codex) in [
        ("only-claude", true, false),
        ("only-codex", false, true),
        ("neither", false, false),
    ] {
        let w = World::new(name);
        heron_in_each(&w);
        if claude_code {
            w.installed_in_claude_code();
        }
        if codex {
            w.installed_in_codex();
        }
        for (mut m, own, other) in [
            (Mcp::codex(&w), "codex-1", "claude-1"),
            (Mcp::claude(&w), "claude-1", "codex-1"),
        ] {
            assert_eq!(seen(&mut m), [own], "{name}");
            let read = m.tool("history", json!({"session": other}));
            assert!(
                read.starts_with("no transcript for session "),
                "{name}: {read}"
            );
        }
    }
}

#[test]
fn history_reads_the_packed_archived_and_joined_files_of_the_codex_home() {
    let w = World::new("files");
    let codex_home = w.root.join("codex-home");
    let recorded = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/codex");
    for folder in ["sessions/2026/01/05", "archived_sessions"] {
        fs::create_dir_all(codex_home.join(folder)).unwrap();
        for file in fs::read_dir(recorded.join(folder)).unwrap() {
            let file = file.unwrap();
            fs::copy(file.path(), codex_home.join(folder).join(file.file_name())).unwrap();
        }
    }
    // The recorded sessions ran in a folder that is not here, so the remote in their first line names the repository.
    let folder = w.root.join("acme");
    fs::create_dir_all(folder.join(".git")).unwrap();
    fs::write(
        folder.join(".git/config"),
        "[remote \"origin\"]\n\turl = https://github.com/acme/app.git\n",
    )
    .unwrap();
    let mut m = Mcp::start(
        &w,
        &["mcp", "--codex"],
        &folder,
        &[("CODEX_HOME", codex_home.to_str().unwrap())],
    );
    let id = |n: &str| format!("00000000-0000-7000-8000-000000000{n}");

    let listed = m.tool("history", json!({"k": 20}));
    let want: Vec<String> = ["100", "200", "300", "400", "500", "600", "700", "800"]
        .iter()
        .map(|n| id(n))
        .collect();
    assert_eq!(ids(&listed), want, "{listed}");
    assert!(listed.lines().all(|l| l.contains(" (Codex) ")), "{listed}");

    let found = m.tool("history", json!({"query": "packed"}));
    assert!(
        found.starts_with(&format!("{} (Codex) ", id("800"))),
        "{found}"
    );
    let found = m.tool("history", json!({"query": "archived"}));
    assert!(
        found.starts_with(&format!("{} (Codex) ", id("700"))),
        "{found}"
    );

    let asked = |text: String| -> Vec<String> {
        text.lines()
            .filter_map(|l| l.strip_prefix("[user] T:PLAIN "))
            .map(str::to_string)
            .collect()
    };
    assert_eq!(
        asked(m.tool("history", json!({"session": id("500")}))),
        ["one", "two", "four", "six"]
    );
    assert_eq!(
        asked(m.tool("history", json!({"session": id("600")}))),
        ["in the fork"]
    );
    assert!(
        !m.tool("history", json!({"query": "undone"}))
            .contains("undone")
    );
}

#[test]
fn history_skips_codex_own_sessions_and_reads_every_paginated_file() {
    let w = World::new("sources");
    w.codex("typed", json!({}), &["Heron, typed."], 0);
    w.codex(
        "exec",
        json!({"source": "exec"}),
        &["Heron, from codex exec."],
        0,
    );
    w.codex(
        "old",
        json!({"cli_version": "0.151.0"}),
        &["Heron, from an older Codex."],
        0,
    );
    w.codex(
        "sub",
        json!({"source": {"subagent": {"thread_spawn": {}}}}),
        &["Heron, from a subagent."],
        0,
    );
    w.codex(
        "own",
        json!({"source": {"internal": "memory_consolidation"}}),
        &["Heron, from Codex's own work."],
        0,
    );
    let mut m = Mcp::codex(&w);
    assert_eq!(seen(&mut m), ["exec", "old", "typed"]);
}

#[test]
fn a_codex_session_belongs_to_the_queue_entrys_repository_first() {
    let w = World::new("queue");
    w.codex("moved", json!({}), &["Find the heron."], 0);
    fs::create_dir_all(w.monot().join("extract")).unwrap();
    fs::write(
        w.monot().join("extract/moved.json"),
        json!({"identity": "github.com/someone/queued"}).to_string(),
    )
    .unwrap();
    w.codex("here", json!({}), &["Count the heron."], 0);
    let mut m = Mcp::codex(&w);
    assert_eq!(seen(&mut m), ["here"]);
}

#[test]
fn a_changed_codex_transcript_is_read_whole() {
    let w = World::new("changed");
    w.codex("A", json!({}), &["Plan the heron import.", "Start it."], 60);
    let mut m = Mcp::codex(&w);
    assert_eq!(ids(&m.tool("history", json!({"query": "heron"}))), ["A"]);
    w.codex(
        "A",
        json!({}),
        &[
            "Only the ibis is left, and nothing about any other bird here.",
            "Start it.",
            "And the osprey.",
        ],
        0,
    );
    assert_eq!(
        m.tool("history", json!({"query": "heron"})),
        "No turn matches in 1 sessions."
    );
    assert!(
        m.tool("history", json!({"query": "ibis"}))
            .starts_with("A (Codex) turn 0 ")
    );
    assert!(
        m.tool("history", json!({"query": "osprey"}))
            .starts_with("A (Codex) turn 2 ")
    );
}

#[test]
fn a_missing_older_file_leaves_a_log_line() {
    let w = World::new("missing");
    w.codex(
        "A",
        json!({"history_base": {"thread_id": "gone", "end_byte_offset": 10}}),
        &["Find the heron."],
        0,
    );
    let mut m = Mcp::codex(&w);
    assert!(
        m.tool("history", json!({"query": "heron"}))
            .starts_with("A (Codex) turn 0 ")
    );
    assert!(
        w.log().iter().any(|e| e["event"] == "missing"
            && e["session"] == "A"
            && e["coding_agent"] == "codex")
    );
}

#[test]
fn only_codex_gets_the_servers_one_line() {
    let w = World::new("line");
    let line = "Memory of past sessions in this repo. `recall`: stored decisions, preferences, pointers. `history`: \
                search earlier conversations. `remember`: the user says to remember something. `flag`, `forget`: a \
                memory is wrong. `stats`: how Monot did.";
    assert_eq!(Mcp::codex(&w).initialized["instructions"], line);
    assert!(line.chars().count() <= 250);
    assert!(Mcp::claude(&w).initialized["instructions"].is_null());
}

#[test]
fn codex_can_choose_monot_as_its_status_line() {
    let w = World::new("footer");
    let ui = |m: &mut Mcp| {
        let tools = m.call("tools/list", json!({}))["result"]["tools"].as_array().unwrap().clone();
        tools.iter().filter_map(|t| t.get("_meta").map(|meta| (t["name"].clone(), t["title"].clone(), meta["openai/ui"]["entrypoints"].clone()))).collect::<Vec<_>>()
    };
    let mut m = Mcp::codex(&w);
    let uri = "ui://monot/footer";
    assert_eq!(ui(&mut m), [(json!("stats"), json!("Monot"), json!([{"type": "statusline", "resourceUri": uri}]))]);
    fs::create_dir_all(w.monot().join("status")).unwrap();
    fs::write(w.monot().join("status/T1"), "recall 2 · saved 1 · 4 ms\n").unwrap();
    let mut read = |id: &str, name: Value| {
        let thread = json!({"id": id, "name": name, "workspace": {"cwd": w.home.join("app")}, "model": {"display_name": "GPT-6", "reasoning_level": "high"}});
        let r = m.call("resources/read", json!({"uri": uri, "_meta": {"com.openai/codex-statusline-state": {"thread": thread}}}));
        let line = &r["result"]["contents"][0];
        assert_eq!((&line["uri"], &line["mimeType"]), (&json!(uri), &json!("application/json")), "{r}");
        let tree: Value = serde_json::from_str(line["text"].as_str().unwrap()).unwrap();
        tree["children"].as_array().unwrap().iter().map(|c| c["children"][0].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(read("T1", json!("Walrus export")), ["GPT-6 high", "~/app", "Monot recall 2 · saved 1 · 4 ms", "Walrus export"]);
    assert_eq!(read("T2", Value::Null), ["GPT-6 high", "~/app"], "a session without a prompt");
    assert_eq!(read("../status/T1", Value::Null), ["GPT-6 high", "~/app"], "no ID of a session");
    assert_eq!(m.call("resources/read", json!({"uri": "ui://other"}))["error"]["message"], "Monot has no such resource");
    let mut claude = Mcp::claude(&w);
    assert!(ui(&mut claude).is_empty() && claude.initialized["capabilities"].get("resources").is_none(), "{}", claude.initialized);
}

/// The list's line, the search hit and the read of a Codex session with this one prompt.
fn shown(w: &World, id: &str, prompt: &str) -> [String; 3] {
    w.codex(id, json!({}), &[prompt], 0);
    let mut m = Mcp::codex(w);
    let listed = m.tool("history", json!({}));
    let found = m.tool("history", json!({"query": "walrus"}));
    let read = m.tool("history", json!({"session": id}));
    for text in [&listed, &found, &read] {
        assert!(!text.contains("pasted_content"), "{text}");
    }
    [listed, found, read]
}

#[test]
fn history_shows_a_long_codex_prompt_without_monots_paste_marks() {
    let w = World::new("long-prompt");
    let prompt = format!(
        "Rename the walrus table. {}end",
        "walrus log line. ".repeat(60)
    );
    assert!(prompt.chars().count() >= 1000);
    let [listed, found, read] = shown(&w, "long", &prompt);
    assert!(
        listed.starts_with(
            "long (Codex) 2026-01-10T09:00:00Z feat/x: Rename the walrus table. walrus log line."
        ),
        "{listed}"
    );
    assert!(
        found.starts_with(
            "long (Codex) turn 0 2026-01-10T09:00:00Z feat/x: [user] Rename the walrus table."
        ),
        "{found}"
    );
    assert!(
        read.ends_with(&format!("[user] {prompt}\n[assistant] Done.")),
        "{read}"
    );
}

#[test]
fn history_shows_the_closing_text_of_a_long_codex_turn() {
    let w = World::new("closing-text");
    let prompt = format!("Rename the walrus table. {}", "walrus log line. ".repeat(20));
    w.codex("long", json!({}), &[&prompt], 0);
    let mut m = Mcp::codex(&w);
    let found = m.tool("history", json!({"query": "walrus"}));
    let skip: usize = found
        .split_once("\n  closing text, skip ")
        .and_then(|(_, line)| line.strip_suffix(": Done."))
        .unwrap_or_else(|| panic!("{found}"))
        .parse()
        .unwrap();
    let read = m.tool("history", json!({"session": "long", "from": 0, "skip": skip}));
    assert!(read.ends_with("]\nDone."), "{read}");
}

#[test]
fn history_shows_a_desktop_app_prompt_without_monots_paste_marks() {
    let w = World::new("context-block");
    let prompt = "# Context from my IDE setup:\n\n## Active file: src/export.rs\n\n## My request for Codex:\nFix the walrus export.";
    let [listed, found, read] = shown(&w, "app", prompt);
    assert!(
        listed.ends_with("feat/x: Fix the walrus export."),
        "{listed}"
    );
    assert!(
        found.contains("## My request for Codex: Fix the walrus export."),
        "{found}"
    );
    assert!(
        read.ends_with(&format!("[user] {prompt}\n[assistant] Done.")),
        "{read}"
    );
}

#[test]
fn the_list_shows_the_request_after_the_last_heading_and_a_hit_and_a_read_show_it_all() {
    let w = World::new("request");
    let prompt = "## My request for Codex:\nan old walrus request, quoted.\n\n## My request for Codex:\nFix the walrus export.";
    let [listed, found, read] = shown(&w, "app", prompt);
    assert_eq!(
        listed,
        "app (Codex) 2026-01-10T09:00:00Z feat/x: Fix the walrus export."
    );
    assert!(found.contains("an old walrus request, quoted."), "{found}");
    assert!(
        read.ends_with(&format!("[user] {prompt}\n[assistant] Done.")),
        "{read}"
    );
}

#[test]
fn a_codex_server_outside_a_repository_has_none() {
    let w = World::new("loose");
    let loose = w.root.join("loose");
    fs::create_dir_all(&loose).unwrap();
    let slug: String = loose
        .canonicalize()
        .unwrap()
        .display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = w.home.join(".claude/projects").join(slug);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("S.jsonl"),
        format!("{}\n", json!({"type": "user", "cwd": w.folder})),
    )
    .unwrap();
    let mut m = Mcp::start(&w, &["mcp", "--codex"], &loose, &[]);
    assert!(
        m.tool_of(Some("S"), "history", json!({}))
            .starts_with("no git repository here")
    );
}

#[test]
fn history_shows_the_branches_that_the_queue_entry_keeps() {
    let w = World::new("branches");
    w.codex("moved", json!({}), &["Find the heron."], 0);
    fs::create_dir_all(w.monot().join("extract")).unwrap();
    fs::write(
        w.monot().join("extract/moved.json"),
        json!({"coding_agent": "codex", "branches": [[0, "feat/later"]]}).to_string(),
    )
    .unwrap();
    let mut m = Mcp::codex(&w);
    let listed = m.tool("history", json!({}));
    let found = m.tool("history", json!({"query": "heron"}));
    let read = m.tool("history", json!({"session": "moved"}));
    for text in [listed, found, read] {
        assert!(
            text.contains("feat/later") && !text.contains("feat/x"),
            "{text}"
        );
    }
}

#[test]
fn the_recall_tool_reads_a_builtin_address_in_codex_only_with_monot_in_claude_code() {
    for claude in [false, true] {
        let w = World::new(&format!("builtin-{claude}"));
        if claude {
            w.installed_in_claude_code();
        }
        let slug: String = w
            .folder
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let memory = w.home.join(".claude/projects").join(&slug).join("memory");
        fs::create_dir_all(&memory).unwrap();
        fs::write(
            memory.join("walrus.md"),
            "---\nname: walrus\ndescription: The exporter keeps empty rows\n---\nThe finance team asked for that.\n",
        )
        .unwrap();
        let read =
            |m: &mut Mcp| m.tool("recall", json!({"query": format!("builtin/{slug}/walrus")}));
        let in_codex = read(&mut Mcp::codex(&w));
        assert_eq!(in_codex.contains("finance team"), claude, "{in_codex}");
        let in_claude = read(&mut Mcp::claude(&w));
        assert!(in_claude.contains("finance team"), "as before: {in_claude}");

        let flag = json!({"address": format!("builtin/{slug}/walrus"), "note": "The sales team asked."});
        Mcp::codex(&w).tool("flag", flag);
        let flagged = read(&mut Mcp::codex(&w));
        assert_eq!(flagged.contains("finance team"), claude, "a flag opens no other file: {flagged}");
        assert_eq!(flagged.contains("Note of the flag: The sales team asked.\n\n"), claude, "{flagged}");
    }
}

#[test]
fn every_spelling_of_an_address_reads_and_flags_one_memory_in_codex() {
    let address = format!("{APP}/heron-limit");
    // Each opens `heron-limit.md`, the last one on macOS only.
    let mut others = vec![format!("{APP}//heron-limit"), format!("{APP}/./heron-limit")];
    if cfg!(target_os = "macos") {
        others.push(format!("{APP}/Heron-Limit"));
    }
    for (i, other) in others.iter().enumerate() {
        let w = World::new(&format!("spelling-{i}"));
        let mut m = Mcp::codex(&w);
        m.tool("remember", remember("heron-limit"));
        let flagged = m.tool("flag", json!({"address": other, "note": "The limit is 50 now."}));
        assert!(flagged.starts_with(&format!("Flagged {address}:")), "{other}: {flagged}");
        for args in [json!({"query": "heron"}), json!({"type": "decision"})] {
            let found = m.tool("recall", args);
            assert!(!found.contains("limit is 40"), "{other}: {found}");
        }
        for spelled in others.iter().chain([&address]) {
            let read = m.tool("recall", json!({"query": spelled}));
            assert!(read.starts_with("Warning: this memory is flagged"), "{other}, {spelled}: {read}");
        }
    }
}

/// The prompt hook in `w`'s folder, and what it prints.
fn prompted(w: &World, prompt: &str) -> String {
    let transcript = w.codex("S", json!({}), &["hello"], 10);
    let mut child = Command::new(env!("CARGO_BIN_EXE_monot"))
        .args(["recall", "--codex"])
        .clean_env()
        .env("HOME", &w.home)
        .env("MONOT_HOME", w.monot())
        .env("MONOT_UPDATE", "0")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({"session_id": "S", "transcript_path": transcript, "cwd": w.folder, "prompt": prompt});
    child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
    String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
}

/// The repos `demo`, under an SSH path when `ssh`, and `other`. `demo` has one memory written by hand, and no Monot
/// command has run there, so the index has no row for it.
fn two_repos(name: &str, ssh: bool) -> (World, World) {
    let mut demo = World::new(name);
    demo.folder = demo.root.join("demo");
    let other = World { root: demo.root.clone(), home: demo.home.clone(), folder: demo.root.join("other") };
    repo(&demo.folder, "demo");
    repo(&other.folder, "other");
    let (dir, head) = match ssh {
        true => {
            fs::write(demo.folder.join(".git/config"), "[remote \"origin\"]\n\turl = git@host:/srv/git/app.git\n").unwrap();
            ("host/srv/git/app", "scope: host//srv/git/app\n")
        }
        false => ("github.com/someone/demo", ""),
    };
    let write = |dir: &str, stem: &str, head: &str, text: &str| {
        let dir = demo.monot().join(dir);
        fs::create_dir_all(&dir).unwrap();
        let file = format!("---\nname: {stem}\ndescription: {text}\nmetadata:\n  type: gotcha\n{head}---\n\n{text}.\n");
        fs::write(dir.join(format!("{stem}.md")), file).unwrap();
    };
    write(&format!("repos/{dir}"), "walrus", head, "The walrus export encoding is UTF-16");
    // Unrelated memories, so that the walrus words are rare enough for the prompt hook's gate.
    for i in 0..40 {
        write("global", &format!("note-{i}"), "", &format!("Note {i} is about the deploy rota"));
    }
    (demo, other)
}

const ASKED: &str = "which walrus export encoding do we write";

fn flagged_from_other(name: &str, ssh: bool, spelled: &str, exact: &str, reads: &[&str]) {
    let (demo, other) = two_repos(name, ssh);
    let mut m = Mcp::codex(&other);
    let flagged = m.tool("flag", json!({"address": spelled, "note": "It writes UTF-8 now."}));
    assert!(flagged.starts_with(&format!("Flagged {exact}:")), "{spelled}: {flagged}");
    for address in reads {
        let read = m.tool("recall", json!({"query": address}));
        assert!(read.starts_with("Warning: this memory is flagged"), "{spelled}, {address}: {read}");
    }
    let pushed = prompted(&demo, ASKED);
    assert!(!pushed.contains("UTF-16"), "{spelled}: {pushed}");
    let mut m = Mcp::codex(&demo);
    for args in [json!({"query": "walrus export"}), json!({"type": "gotcha"})] {
        let found = m.tool("recall", args);
        assert!(!found.contains("UTF-16"), "{spelled}: {found}");
    }
}

#[test]
fn a_codex_prompt_injects_a_memory_that_has_no_flag() {
    for ssh in [false, true] {
        // Both bindings stay: dropping either one removes the home.
        let (demo, _other) = two_repos(&format!("unflagged-{ssh}"), ssh);
        let pushed = prompted(&demo, ASKED);
        assert!(pushed.contains("UTF-16"), "{pushed}");
    }
}

#[test]
fn a_codex_flag_from_another_repo_reaches_a_memory_that_has_no_row() {
    let exact = "github.com/someone/demo/walrus";
    let mut others = vec!["github.com/someone/demo//walrus", "github.com/someone/demo/./walrus"];
    if cfg!(target_os = "macos") {
        others.extend(["github.com/someone/demo/Walrus", "github.com/Someone/demo/walrus"]);
    }
    for (i, spelled) in others.into_iter().enumerate() {
        flagged_from_other(&format!("no-row-{i}"), false, spelled, exact, &[exact, spelled]);
    }
}

#[test]
fn a_codex_flag_on_the_exact_address_warns_at_another_spelling_before_the_repo_is_indexed() {
    let (_demo, other) = two_repos("no-row-reverse", false);
    let mut m = Mcp::codex(&other);
    let flagged = m.tool("flag", json!({"address": "github.com/someone/demo/walrus", "note": "It writes UTF-8 now."}));
    assert!(flagged.starts_with("Flagged"), "{flagged}");
    let read = m.tool("recall", json!({"query": "github.com/someone/demo//walrus"}));
    assert!(read.starts_with("Warning: this memory is flagged"), "{read}");
}

#[test]
fn a_codex_memory_with_no_row_keeps_the_address_that_its_scope_line_names() {
    let exact = "host//srv/git/app/walrus";
    flagged_from_other("no-row-ssh", true, exact, exact, &[exact, "host/srv/git/app/walrus"]);
}

#[test]
fn codex_recall_matches_a_ticket_in_the_file_name_only() {
    let w = World::new("weak-ticket");
    let mut m = Mcp::codex(&w);
    m.tool("remember", remember("abc-123-retry-cap"));
    for (query, weak) in [
        ("ABC-123 heron upload timeout decision", false),
        ("ABC-999 heron upload timeout decision", true),
        ("ABC-12 heron upload timeout decision", true),
    ] {
        let text = m.tool("recall", json!({"query": query}));
        assert!(text.contains("/abc-123-retry-cap:"), "{text}");
        assert_eq!(text.starts_with("Weak match:"), weak, "{query}: {text}");
    }
}

#[test]
fn codex_recall_matches_a_ticket_next_to_an_underscore_in_the_file_name() {
    for (name, memory) in [("project_abc-123_retry_cap", "weak-underscore-a"), ("abc-123_retry_cap", "weak-underscore-b")] {
        let w = World::new(memory);
        let mut m = Mcp::codex(&w);
        m.tool("remember", remember("retry-cap"));
        let dir = w.monot().join("repos").join(APP);
        fs::rename(dir.join("retry-cap.md"), dir.join(format!("{name}.md"))).unwrap();
        for (query, weak) in [
            ("ABC-123 heron upload timeout decision", false),
            ("ABC-999 heron upload timeout decision", true),
            ("ABC-12 heron upload timeout decision", true),
        ] {
            let text = m.tool("recall", json!({"query": query}));
            assert!(text.contains(&format!("/{name}:")), "{text}");
            assert_eq!(text.starts_with("Weak match:"), weak, "{name} {query}: {text}");
        }
    }
}

#[test]
fn codex_recall_matches_a_two_digit_pr_only_when_both_name_it() {
    let w = World::new("weak-pr");
    let mut m = Mcp::codex(&w);
    let mut memory = remember("header-order");
    memory["description"] = json!("PR #57 changed the header order");
    m.tool("remember", memory);
    for (query, weak) in [
        ("why did #57 break imports", false),
        ("why did PR 57 break imports", false),
        ("why did #58 change header imports", true),
        ("why did 57 break imports", true),
    ] {
        let text = m.tool("recall", json!({"query": query}));
        assert!(text.contains("/header-order:"), "{text}");
        assert_eq!(text.starts_with("Weak match:"), weak, "{query}: {text}");
    }
    m.tool("remember", remember("plain-number"));
    let text = m.tool("recall", json!({"query": "why did #40 break imports"}));
    assert!(text.contains("/plain-number:") && text.starts_with("Weak match:"), "{text}");
}

#[test]
fn codex_recall_warns_when_only_weak_matches_remain() {
    let w = World::new("weak-recall");
    let mut m = Mcp::codex(&w);
    m.tool("remember", remember("heron"));
    let strong = json!({"text": "The heron export uses CSV.", "description": "The heron export uses CSV", "type": "decision", "scope": "repo", "name": "export"});
    m.tool("remember", strong);
    let query = "heron export format default";
    let search = json!({"query": query, "k": 1});
    assert!(m.tool("recall", search.clone()).starts_with("- "));
    m.tool("flag", json!({"address": format!("{APP}/export"), "note": "The format changed."}));
    for args in [search, json!({"query": query, "type": "decision"})] {
        let text = m.tool("recall", args);
        let (warning, line) = text.split_once('\n').unwrap();
        assert_eq!(warning, "Weak match: no memory below holds half of the words of this search. Check that one answers it, or say that memory does not hold the answer.");
        assert!(line.starts_with("- decision ") && line.ends_with("/heron: The heron limit is 40."), "{text}");
        assert_eq!(w.log().last().unwrap()["weak"], true);
    }
}

#[test]
fn codex_recall_shows_a_global_copy_after_the_flag_and_file() {
    let w = World::new("global-copy");
    let mut m = Mcp::codex(&w);
    let mut args = remember("heron");
    args["scope"] = json!("global");
    m.tool("remember", args);
    let address = "global/heron";
    let path = w.monot().join("global/heron.md");
    let old = path.with_file_name("replaced/heron.2026-01-01T000000Z.md");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(old, "---\ndescription: The heron limit is 30\n---\n").unwrap();
    m.tool("flag", json!({"address": address, "note": "The limit is 50 now."}));
    let file = fs::read_to_string(&path).unwrap();
    let read = m.tool("recall", json!({"query": address}));
    assert_eq!(read, format!("Warning: this memory is flagged as wrong or out of date. Note of the flag: The limit is 50 now.\n\n{}\n\n{file}\nReplaced copies, newest first. They hold older text that can be wrong now:\n1  2026-01-01T00:00:00Z  The heron limit is 30", path.display()));
    for args in [json!({"query": "heron"}), json!({"type": "decision"})] {
        assert_eq!(m.tool("recall", args), "No memory matches.");
    }
}

#[test]
fn a_flag_hides_a_memory_from_codex_recall_and_warns_at_its_address() {
    let w = World::new("flag-recall");
    let mut m = Mcp::codex(&w);
    m.tool("remember", remember("heron-old"));
    m.tool("remember", remember_of("heron-new", "The heron limit is 40 again."));
    let address = format!("{APP}/heron-old");
    let before = m.tool("recall", json!({"query": address}));
    let flagged = m.tool("flag", json!({"address": address, "note": "The limit is 50 now."}));
    assert!(flagged.contains("recall searches leave it out"), "{flagged}");
    for args in [json!({"query": "heron", "k": 1}), json!({"query": "heron"}), json!({"type": "decision"})] {
        let found = m.tool("recall", args);
        assert!(found.lines().count() == 1 && found.contains("/heron-new: "), "{found}");
    }
    let read = m.tool("recall", json!({"query": address}));
    assert_eq!(read, format!("Warning: this memory is flagged as wrong or out of date. Note of the flag: The limit is 50 now.\n\n{before}"));
}

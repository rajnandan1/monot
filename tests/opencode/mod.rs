//! A made-up OpenCode: its database in the recorded shape, and a program that speaks to Monot as the plugin does.
#![allow(dead_code)]

#[path = "../clean_env/mod.rs"]
pub mod clean_env;

pub use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

// macOS sets close-on-exec on a new pipe in a second step, so a parallel test's spawn can inherit it.
static SPAWN: Mutex<()> = Mutex::new(());

pub const APP: &str = "github.com/someone/app";
pub const S1: &str = "ses_00000000000000000000000001";
pub const S2: &str = "ses_00000000000000000000000002";
pub const VERSION: &str = "2.7.0";
/// 2026-01-05T10:00:00Z, when the first made-up session starts.
pub const START: i64 = 1_767_607_200_000;

/// Monot drops a path under a `/tmp/` folder as scratch, and Linux keeps its temp folder at /tmp.
fn scratch() -> PathBuf {
    let tmp = std::env::temp_dir();
    if !tmp.starts_with("/tmp") {
        return tmp;
    }
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/monot-tests");
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

pub fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// A finished tool call in the shape of `session_part`.
pub fn tool(name: &str, input: Value, output: &str, metadata: Value) -> Value {
    json!({"type": "tool", "id": format!("call_{name}"), "name": name, "executed": false,
           "state": {"status": "completed", "input": input, "content": [text(output)], "metadata": metadata},
           "time": {"created": START, "ran": START, "completed": START}})
}

/// A repo on `feat/x` with a hand-made `.git`, a user home and an OpenCode database, all under one throwaway folder.
pub struct World {
    pub root: PathBuf,
    pub home: PathBuf,
    pub folder: PathBuf,
    pub db: PathBuf,
    pub env: Vec<(String, String)>,
}

impl World {
    pub fn new(name: &str) -> World {
        let root = scratch().join(format!("monot-opencode-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let (folder, home) = (root.join("w"), root.join("home"));
        repo(&folder, "app");
        fs::create_dir_all(folder.join("src")).unwrap();
        // No test may reach a real model: every program that Monot could call fails at once.
        fs::create_dir_all(root.join("bin")).unwrap();
        for program in ["claude", "codex"] {
            let path = root.join("bin").join(program);
            fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let db = home.join(".local/share/opencode/opencode.db");
        make_database(&db);
        let env = [
            ("HOME", home.display().to_string()),
            ("MONOT_HOME", home.join(".monot").display().to_string()),
            ("MONOT_UPDATE", "0".into()),
            ("MONOT_POLL", "0".into()),
            ("PATH", format!("{}:/usr/bin:/bin", root.join("bin").display())),
            ("TZ", "Asia/Kolkata".into()),
        ];
        let env = env.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        World { root, home, folder, db, env }
    }

    pub fn monot(&self) -> PathBuf {
        self.home.join(".monot")
    }

    pub fn set(&mut self, key: &str, value: &str) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.into()));
    }

    pub fn write(&self, path: &str, text: &str) {
        let path = self.monot().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.monot().join(path)).unwrap_or_default()
    }

    pub fn memory(&self, dir: &str, stem: &str, kind: &str, description: &str, body: &str) {
        let text = format!(
            "---\nname: {stem}\ndescription: {description}\nmetadata:\n  type: {kind}\nsource: E 2026-01-02T03:04:05Z\n---\n\n{body}\n"
        );
        self.write(&format!("{dir}/{stem}.md"), &text);
    }

    pub fn log(&self) -> Vec<Value> {
        self.read("log/monot.jsonl").lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    pub fn log_of(&self, event: &str) -> Vec<Value> {
        self.log().into_iter().filter(|e| e["event"] == event).collect()
    }

    pub fn entry(&self, sid: &str) -> Value {
        serde_json::from_str(&self.read(&format!("extract/{sid}.json"))).unwrap_or_default()
    }

    pub fn install(&self, claude: bool, codex: bool, opencode: bool) {
        let put = |path: &str, text: &str| {
            let path = self.home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        if claude {
            put(".claude/plugins/installed_plugins.json", r#"{"plugins": {"monot@monot": []}}"#);
        }
        if codex {
            fs::create_dir_all(self.home.join(".codex/plugins/cache/monot/monot")).unwrap();
        }
        if opencode {
            put(".config/opencode/opencode.jsonc", "{\n  // plugins\n  \"plugins\": [\"github:rajnandan1/monot#main\"]\n}\n");
        }
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_monot"));
        cmd.args(args).clean_env().envs(self.env.iter().map(|(k, v)| (k, v))).current_dir(&self.folder);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        cmd
    }

    pub fn spawn(&self, args: &[&str]) -> Child {
        let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        self.command(args).spawn().unwrap()
    }

    pub fn run(&self, args: &[&str], input: &str) -> String {
        let mut child = self.spawn(args);
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        String::from_utf8(out.stdout).unwrap()
    }

    /// Runs `args` as the plugin does: one line in, and an answer to each model call. Returns every line that came out.
    pub fn plugin(&self, args: &[&str], input: &Value, mut answer: impl FnMut(&Value) -> Value) -> Vec<Value> {
        let mut child = self.spawn(args);
        let mut stdin = child.stdin.take().unwrap();
        // A worker that finds the lock taken ends without a look at its input.
        let _ = writeln!(stdin, "{input}");
        let mut out = vec![];
        for line in BufReader::new(child.stdout.take().unwrap()).lines() {
            let line: Value = serde_json::from_str(&line.unwrap()).expect("one JSON object on each line");
            if line["prompt"].is_string() {
                let mut reply = answer(&line);
                reply["id"] = line["id"].clone();
                let _ = writeln!(stdin, "{reply}");
            }
            out.push(line);
        }
        assert_eq!(child.wait().unwrap().code(), Some(0));
        out
    }

    /// A hook of the plugin for a session, without a model. Its last line is empty, and tells the plugin that it ran.
    pub fn hook(&self, hook: &str, sid: &str, extra: Value) -> Vec<Value> {
        let mut input = json!({"session_id": sid, "version": VERSION});
        input.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let mut lines = self.plugin(&[hook, "--opencode"], &input, |line| panic!("a hook calls no model: {line}"));
        assert_eq!(lines.pop(), Some(json!({})), "{hook}: {lines:?}");
        lines
    }

    pub fn prompt(&self, sid: &str, id: &str, text: &str) -> Vec<Value> {
        self.hook("recall", sid, json!({"prompt": text, "prompt_id": id}))
    }

    pub fn sql(&self, sql: &str, params: impl rusqlite::Params) {
        rusqlite::Connection::open(&self.db).unwrap().execute(sql, params).unwrap();
    }

    /// From here on, the server of another account runs: it keeps its sessions in another folder. Returns the first database.
    pub fn other_server(&mut self) -> PathBuf {
        let data = self.root.join("other-data");
        let db = data.join("opencode/opencode.db");
        make_database(&db);
        self.set("XDG_DATA_HOME", &data.display().to_string());
        std::mem::replace(&mut self.db, db)
    }

    /// A session of the repo that starts at `START`.
    pub fn session(&self, sid: &str) {
        self.sql(
            "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES (?1, 'p', 'made-up', ?2, 'Made up', ?3, ?4, ?4)",
            rusqlite::params![sid, self.folder.display().to_string(), VERSION, START],
        );
    }

    pub fn change(&self, sid: &str, column: &str, value: impl rusqlite::ToSql) {
        self.sql(&format!("UPDATE session_v2 SET {column} = ?2 WHERE id = ?1"), rusqlite::params![sid, value]);
    }

    /// One row of a session at `at`, with the next `seq`.
    pub fn row(&self, sid: &str, kind: &str, id: &str, at: i64, data: Value) -> i64 {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let next = "SELECT coalesce(max(seq), 0) + 1 FROM session_message WHERE session_id = ?1";
        let seq: i64 = conn.query_row(next, [sid], |r| r.get(0)).unwrap();
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
            rusqlite::params![id, sid, kind, seq, at, data.to_string()],
        )
        .unwrap();
        conn.execute("UPDATE session_v2 SET time_updated = max(time_updated, ?2) WHERE id = ?1", rusqlite::params![sid, at]).unwrap();
        seq
    }

    /// A prompt as the terminal app of OpenCode stores it: with no `files` and no `agents`.
    pub fn user(&self, sid: &str, id: &str, at: i64, text: &str) -> i64 {
        self.row(sid, "user", id, at, json!({"text": text, "time": {"created": at}}))
    }

    /// Turn `n` as it happens: the prompt hook, the rows, the hook at the end, and the row that OpenCode writes after it.
    pub fn live(&self, sid: &str, n: i64, ask: &str, answer: &str) -> Vec<Value> {
        let at = START + n * 60_000;
        let out = self.prompt(sid, &prompt_id(sid, n), ask);
        self.user(sid, &prompt_id(sid, n), at, ask);
        self.assistant(sid, &format!("msg_{}a{n}", &sid[28..]), at + 5_000, &[text(answer)], json!({}));
        self.hook("capture", sid, json!({"ended": "idle"}));
        self.idle(sid, n, at + 5_001);
        out
    }

    /// The handoff record of a branch, whose name is that of its file.
    pub fn record(&self, name: &str) -> String {
        self.read(&format!("repos/{APP}/handoffs/{name}.md"))
    }

    pub fn checkout(&self, branch: &str) {
        fs::write(self.folder.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
    }

    /// One finished step of the assistant, with its content in `session_part` as OpenCode 2.7.0 keeps it.
    pub fn assistant(&self, sid: &str, id: &str, at: i64, content: &[Value], extra: Value) -> i64 {
        let mut data = json!({"agent": "build", "model": {"id": "made-up-model", "providerID": "acme"}, "content": [],
                              "finish": "stop", "time": {"created": at, "completed": at},
                              "tokens": {"input": 60, "output": 7, "reasoning": 0, "cache": {"read": 40, "write": 0}}});
        data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let seq = self.row(sid, "assistant", id, at, data);
        for (i, part) in content.iter().enumerate() {
            self.sql(
                "INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                rusqlite::params![id, sid, i as i64, part["type"].as_str(), at, part.to_string()],
            );
        }
        seq
    }

    /// Turn `n` of a session: the prompt `n` minutes after the start, the answer five seconds later, and the idle row.
    pub fn turn(&self, sid: &str, n: i64, ask: &str, content: &[Value]) {
        self.turn_at(sid, n, START + n * 60_000, ask, content);
    }

    pub fn turn_at(&self, sid: &str, n: i64, at: i64, ask: &str, content: &[Value]) {
        self.user(sid, &prompt_id(sid, n), at, ask);
        self.assistant(sid, &format!("msg_{}a{n}", &sid[28..]), at + 5_000, content, json!({}));
        self.idle(sid, n, at + 5_001);
    }

    pub fn idle(&self, sid: &str, n: i64, at: i64) {
        self.row(sid, "idle", &format!("msg_{}i{n}", &sid[28..]), at, json!({"outcome": "succeeded", "time": {"created": at}}));
    }

    /// The transcript path that Monot gives the session.
    pub fn transcript(&self, sid: &str) -> String {
        self.db.join(sid).display().to_string()
    }

    /// A transcript that Claude Code wrote, with one turn.
    pub fn claude_transcript(&self, sid: &str, entrypoint: &str, at: &str, ask: &str, answer: &str) {
        let slug: String = self.folder.display().to_string().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let path = self.home.join(".claude/projects").join(slug).join(format!("{sid}.jsonl"));
        let line = |kind: &str, content: Value| {
            json!({"type": kind, "sessionId": sid, "cwd": self.folder, "gitBranch": "feat/x", "entrypoint": entrypoint,
                   "timestamp": at, "promptId": format!("p-{sid}"), "message": {"role": kind, "model": "made-up-model", "content": content}})
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{}\n{}\n", line("user", json!(ask)), line("assistant", json!([text(answer)])))).unwrap();
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            // A hook's background job can outlive its test and write here, so remove until the folder stays gone.
            for _ in 0..20 {
                let _ = fs::remove_dir_all(&self.root);
                std::thread::sleep(Duration::from_millis(50));
                if !self.root.exists() {
                    break;
                }
            }
        }
    }
}

pub fn make_database(db: &Path) {
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    conn.execute_batch(include_str!("schema.sql")).unwrap();
    conn.execute_batch("CREATE TABLE project (id text PRIMARY KEY); INSERT INTO project VALUES ('p');").unwrap();
}

pub fn repo(folder: &Path, name: &str) {
    fs::create_dir_all(folder.join(".git/refs/heads/feat")).unwrap();
    fs::create_dir_all(folder.join(".git/objects")).unwrap();
    fs::write(folder.join(".git/config"), format!("[remote \"origin\"]\n\turl = git@github.com:someone/{name}.git\n")).unwrap();
    fs::write(folder.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
}

pub fn prompt_id(sid: &str, n: i64) -> String {
    format!("msg_{}u{n}", &sid[28..])
}

pub fn fnv(text: &str) -> String {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{h:016x}")
}

/// What the lines of a hook hand the model, and what they tell the user.
pub fn texts(lines: &[Value]) -> String {
    let texts: Vec<&str> = lines.iter().filter_map(|l| l["text"].as_str()).collect();
    texts.join("\n\n")
}

pub fn notices(lines: &[Value]) -> Vec<&str> {
    lines.iter().filter_map(|l| l["description"].as_str()).collect()
}

/// The MCP server of one session's folder.
pub struct Mcp {
    child: Child,
    id: u64,
}

impl Mcp {
    pub fn start(w: &World, args: &[&str]) -> Mcp {
        let mut m = Mcp { child: w.spawn(args), id: 0 };
        m.call("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
        m.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        m
    }

    fn send(&mut self, v: &Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{v}").unwrap();
    }

    pub fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let mut line = vec![];
        let out = self.child.stdout.as_mut().unwrap();
        // Unbuffered, so that no byte of the next answer is lost.
        let mut byte = [0];
        while std::io::Read::read(out, &mut byte).unwrap() == 1 && byte[0] != b'\n' {
            line.push(byte[0]);
        }
        serde_json::from_slice(&line).unwrap()
    }

    /// The text of a tool's answer, asked in the session `sid`.
    pub fn tool(&mut self, sid: &str, name: &str, args: Value) -> String {
        let meta = json!({"ai.opencode/sessionID": sid});
        let reply = self.call("tools/call", json!({"name": name, "arguments": args, "_meta": meta}));
        reply["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

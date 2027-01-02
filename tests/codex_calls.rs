mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

// macOS sets close-on-exec on a new pipe in a second step, so a parallel test's spawn can inherit it.
static SPAWN: Mutex<()> = Mutex::new(());

/// Writes a program from a child process. A test that forks while this process holds the file open for writing would keep
/// it open, and Linux then refuses to start the program: "Text file busy".
fn program(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let script = r#"printf %s "$2" > "$1" && chmod 755 "$1""#;
    assert!(Command::new("/bin/sh").args(["-c", script, "sh"]).arg(path).arg(text).status().unwrap().success());
}

const APP: &str = "github.com/someone/app";
const AGENTS_RULE: &str =
    "A message that starts with \"# AGENTS.md instructions\" is not your input.";
const NO_FACTS: &str = r#"{"facts": []}"#;
const ONE_FACT: &str = r#"{"facts": [{"type": "gotcha", "name": "walrus-dump-blank", "description": "The walrus dump in src/walrus.py is blank without a flush", "body": "The walrus dump in src/walrus.py is blank without a flush.", "scope": "repo", "said": "", "unchecked": false, "directs": false}]}"#;

/// A fake `claude` or `codex`: it keeps each call's arguments, environment, stdin and files under `$CALLS/<n>`, then runs
/// `$CALLS/reply`.
const RECORD: &str = r#"#!/bin/sh
if [ "$1" = login ]; then echo "$*" >> "$CALLS/login"; [ ! -e "$CALLS/logged-out" ]; exit; fi
i=1; while ! mkdir "$CALLS/$i" 2>/dev/null; do i=$((i+1)); done
c="$CALLS/$i"
printf '%s\0' "$@" > "$c/args"
env > "$c/env"
cat > "$c/stdin"
prev=
for a in "$@"; do
  case "$a" in model_instructions_file=*) f=${a#*=}; f=${f#\"}; f=${f%\"}; cp "$f" "$c/system";; esac
  [ "$prev" = --output-schema ] && cp "$a" "$c/schema"
  [ "$prev" = --system-prompt ] && printf '%s' "$a" > "$c/system"
  [ "$prev" = --json-schema ] && printf '%s' "$a" > "$c/schema"
  prev="$a"
done
. "$CALLS/reply"
"#;

fn codex_says(answer: &str) -> String {
    let item = json!({"type": "item.completed", "item": {"type": "agent_message", "text": answer}});
    let done = json!({"type": "turn.completed", "usage": {"input_tokens": 11, "output_tokens": 7, "reasoning_output_tokens": 3}});
    format!("cat <<'EOF'\n{item}\n{done}\nEOF\n")
}

fn claude_says(answer: &str) -> String {
    let reply = json!({"type": "result", "is_error": false, "result": answer, "structured_output": {"ids": []}});
    format!("cat <<'EOF'\n{reply}\nEOF\n")
}

/// The answers of one run by call number; a later call repeats the last one.
fn in_turn(answers: &[String]) -> String {
    let arms: String = answers
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let at = if i + 1 == answers.len() {
                "*".to_string()
            } else {
                (i + 1).to_string()
            };
            format!("{at})\n{a};;\n")
        })
        .collect();
    format!("case $i in\n{arms}esac\n")
}

struct World {
    root: PathBuf,
    env: Vec<(String, String)>,
}

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

impl World {
    fn new(name: &str) -> World {
        let tmp = std::env::temp_dir();
        // Monot drops a path under /tmp/ as scratch, and Linux keeps its temp folder there.
        let tmp = if tmp.starts_with("/tmp") {
            PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/monot-tests")
        } else {
            tmp
        };
        let root = tmp.join(format!("monot-calls-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in [
            "w/.git/refs",
            "w/.git/objects",
            "w/docs",
            "bin",
            "calls",
            "codex",
            "home/.monot/extract",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(
            root.join("w/.git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        fs::write(root.join("w/.git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        for name in ["codex", "claude"] {
            program(&root.join("bin").join(name), RECORD);
        }
        let at = |p: &str| root.join(p).display().to_string();
        let env = vec![
            ("HOME".into(), at("home")),
            ("MONOT_HOME".into(), at("home/.monot")),
            ("CODEX_HOME".into(), at("codex")),
            ("MONOT_CODEX".into(), at("bin/codex")),
            ("CALLS".into(), at("calls")),
            ("MONOT_UPDATE".into(), "0".into()),
            ("MONOT_POLL".into(), "0".into()),
            ("PATH".into(), format!("{}:/usr/bin:/bin", at("bin"))),
        ];
        let w = World { root, env };
        w.settings("pick = true\n");
        w.reply(&codex_says(NO_FACTS));
        w
    }

    fn set(&mut self, key: &str, value: &str) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.into()));
    }

    fn monot(&self, path: &str) -> PathBuf {
        self.root.join("home/.monot").join(path)
    }

    fn settings(&self, toml: &str) {
        fs::write(self.monot("extract.toml"), toml).unwrap();
    }

    fn reply(&self, script: &str) {
        fs::write(self.root.join("calls/reply"), script).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_monot"));
        cmd.args(args)
            .clean_env()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        cmd
    }

    fn start(&self, mut cmd: Command, input: &str) -> std::process::Child {
        let guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = cmd.spawn().unwrap();
        drop(guard);
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child
    }

    fn run(&self, args: &[&str], input: &str) {
        let status = self.start(self.command(args), input).wait().unwrap();
        assert_eq!(status.code(), Some(0));
    }

    fn work_codex(&self) {
        self.run(&["extract", "--job", "--codex"], "");
    }

    /// A queued session over a transcript of made-up bytes.
    fn queue(&self, sid: &str, coding_agent: &str, transcript: &str, cursor: usize) {
        let path = self.root.join(format!("{sid}.jsonl"));
        fs::write(&path, transcript).unwrap();
        let mut entry = json!({"transcript": path, "identity": APP, "folder": self.root.join("w"), "cursor": cursor,
                               "ended": true});
        if !coding_agent.is_empty() {
            entry["coding_agent"] = json!(coding_agent);
        }
        fs::write(
            self.monot(&format!("extract/{sid}.json")),
            entry.to_string(),
        )
        .unwrap();
    }

    fn entry(&self, sid: &str) -> Value {
        serde_json::from_str(
            &fs::read_to_string(self.monot(&format!("extract/{sid}.json"))).unwrap(),
        )
        .unwrap()
    }

    fn memory(&self, stem: &str, text: &str) {
        let dir = self.monot(&format!("repos/{APP}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{stem}.md")),
            format!(
                "---\nname: {stem}\ndescription: {text}\nmetadata:\n  type: gotcha\n---\n\n{text}\n"
            ),
        )
        .unwrap();
    }

    fn calls(&self) -> usize {
        (1..)
            .take_while(|i| self.root.join(format!("calls/{i}")).is_dir())
            .count()
    }

    fn call(&self, i: usize, file: &str) -> String {
        fs::read_to_string(self.root.join(format!("calls/{i}/{file}")))
            .unwrap_or_else(|e| panic!("call {i} {file}: {e}"))
    }

    fn args(&self, i: usize) -> Vec<String> {
        self.call(i, "args")
            .split_terminator('\0')
            .map(String::from)
            .collect()
    }

    fn log_text(&self) -> String {
        fs::read_to_string(self.monot("log/monot.jsonl")).unwrap_or_default()
    }

    fn log(&self, event: &str) -> Vec<Value> {
        self.log_text()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|l| l["event"] == event)
            .collect()
    }

    fn pick(&self, coding_agent: &str, prompt: &str, transcript: &str) {
        let path = self.root.join("picked.jsonl");
        fs::write(&path, transcript).unwrap();
        let mut input = json!({"session_id": "P", "prompt_id": "p1", "turn_id": "p1", "prompt": prompt,
                               "cwd": self.root.join("w"), "transcript_path": path});
        if !coding_agent.is_empty() {
            input["coding_agent"] = json!(coding_agent);
        }
        self.run(&["pick", "--job"], &input.to_string());
    }
}

fn line(kind: &str, payload: Value) -> String {
    format!(
        "{}\n",
        json!({"timestamp": "2026-01-05T10:00:00.000Z", "type": kind, "payload": payload})
    )
}

fn first_line(provider: &str, account: Option<&str>) -> String {
    let mut meta = json!({"id": "s", "source": "cli", "cli_version": "0.174.0", "model_provider": provider,
                          "history_mode": "paginated", "git": {"branch": "feat/x"}});
    if let Some(account) = account {
        meta["creator_account_id"] = json!(account);
    }
    line("session_meta", meta)
}

fn asked(text: &str) -> String {
    line(
        "event_msg",
        json!({"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}),
    )
}

fn answered(text: &str) -> String {
    line(
        "event_msg",
        json!({"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "Text", "text": text}]}}),
    )
}

fn session() -> String {
    first_line("openai", None)
        + &asked("Why is the walrus dump blank?")
        + &answered("src/walrus.py never flushes.")
}

fn claude_session() -> String {
    let at = "2026-01-05T10:00:00.000Z";
    format!(
        "{}\n{}\n",
        json!({"type": "user", "timestamp": at, "message": {"role": "user", "content": "Why is the walrus dump blank?"}}),
        json!({"type": "assistant", "timestamp": at, "message": {"content": [{"type": "text", "text": "src/walrus.py never flushes."}]}}),
    )
}

/// The four system texts of one home, in the order facts, decisions, pick, pick with a named file.
fn system_texts(w: &World, coding_agent: &str, says: fn(&str) -> String) -> Vec<String> {
    let transcript = if coding_agent == "codex" {
        session()
    } else {
        claude_session()
    };
    w.memory(
        "walrus-flush",
        "The walrus dump in src/walrus.py needs a flush.",
    );
    fs::write(w.root.join("w/docs/plan.md"), "Flush the walrus dump.\n").unwrap();
    w.queue("S1", coding_agent, &transcript, 0);
    w.reply(&in_turn(&[says(ONE_FACT), says(r#"{"decisions": []}"#)]));
    let args: &[&str] = if coding_agent == "codex" {
        &["extract", "--job", "--codex"]
    } else {
        &["extract", "--job"]
    };
    w.run(args, "");
    assert_eq!(w.calls(), 2, "{}", w.log_text());
    w.reply(&says(r#"{"ids": []}"#));
    w.pick(
        coding_agent,
        "Why is the walrus dump blank today?",
        &transcript,
    );
    w.pick(coding_agent, "do docs/plan.md", &transcript);
    assert_eq!(w.calls(), 4, "{}", w.log_text());
    (1..=4).map(|i| w.call(i, "system")).collect()
}

#[test]
fn claude_codes_system_texts_are_unchanged() {
    let w = World::new("claude-texts");
    let hashes: Vec<String> = system_texts(&w, "", claude_says)
        .iter()
        .map(|t| {
            Sha256::digest(t.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        })
        .collect();
    assert_eq!(hashes, CLAUDE_TEXTS);
}

const CLAUDE_TEXTS: [&str; 4] = [
    "30380be3f848ea80196738c6ca6c002b140597852cfdab0595733b58a33ad3a4",
    "fbfa2cd33af56e369e68906d126674465435b8ea479f7d4c981de45882ac1b46",
    "37b82c0448bf9617fa898382e4d307f4a0815258704d9ca0107506f98f1f16e1",
    "68caa1a21511563c424206f430059855ef380d8b0c45451e974b362fc2de55ff",
];

#[test]
fn every_codex_system_text_starts_with_the_agents_md_paragraph_and_names_codex() {
    let w = World::new("codex-texts");
    let texts = system_texts(&w, "codex", codex_says);
    for text in &texts {
        assert!(text.starts_with(AGENTS_RULE), "{text}");
        assert!(!text.contains("Claude") && text.contains("Codex"), "{text}");
    }
    let [facts, merge, pick, named] = texts.as_slice() else {
        panic!("four texts")
    };
    assert!(
        merge.contains("You keep a memory store")
            && pick.contains("You pick memories")
            && named.contains("named files")
    );
    assert!(
        facts.contains("A standing rule for this repository only") && !facts.contains("claude_md_rules"),
        "{facts}"
    );
    for added in [
        "so a fact without them is lost. A fact that holds only for the coding agent itself, such as its commands, settings or tools, names it: \"In Codex, …\".",
        "Write \"tomorrow\" as its date, counted from the session date, and \"next week\" as \"the week after\" that date: a later session cannot count from them.",
        "(a home directory or an absolute path). Say also what a later session would not see by opening the file, such as why it is there or what breaks. \"X is defined in Y\" alone is not a fact.",
        "in the session's own words. A commit hash or a passed test alone is not a state: say what is done or still open.",
        "with the condition that triggers it. A place outside this repository that the session had to search for is a gotcha too, such as another repository, a log on a server, a dashboard or a bucket: name it in full.",
        "Prefer a few strong facts over many weak ones. Before you answer, go through the new turns once more: each surprise that was found, each decision, and each thing left open needs its fact.",
    ] {
        assert!(facts.contains(added), "{added}\n{facts}");
    }
}

#[test]
fn the_codex_call_has_the_argument_list_of_the_spec_in_order() {
    let mut w = World::new("args");
    w.set("CODEX_API_KEY", "made-up-key");
    w.set("CODEX_ACCESS_TOKEN", "made-up-token");
    w.queue("S1", "codex", &session(), 0);
    w.work_codex();
    assert_eq!(w.calls(), 1, "{}", w.log_text());
    let args = w.args(1);
    let dir = w.monot("extract/codex");
    let pid = Path::new(&args[9])
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()),
        "{pid}"
    );
    let schema = dir.join(format!("{pid}.json")).display().to_string();
    let system = dir.join(format!("{pid}.md")).display().to_string();
    let mut want: Vec<String> = [
        "exec",
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        "--skip-git-repo-check",
        "--json",
        "-m",
        "gpt-6-luna",
        "--output-schema",
    ]
    .map(String::from)
    .to_vec();
    want.push(schema.clone());
    let mut config = |value: String| want.extend(["-c".to_string(), value]);
    config(format!("model_instructions_file=\"{system}\""));
    for c in [
        "model_reasoning_effort=xhigh",
        "project_doc_max_bytes=0",
        "include_permissions_instructions=false",
        "include_apps_instructions=false",
        "include_collaboration_mode_instructions=false",
        "include_environment_context=false",
        "skills.include_instructions=false",
        "agents.enabled=false",
        "web_search=\"disabled\"",
        "approval_policy=\"never\"",
        "service_tier=\"default\"",
        "sandbox_mode=\"read-only\"",
    ] {
        config(c.into());
    }
    for feature in [
        "hooks",
        "plugins",
        "apps",
        "shell_tool",
        "unified_exec",
        "shell_snapshot",
        "view_image",
        "sleep_tool",
        "goals",
        "tool_suggest",
        "image_generation",
        "browser_use",
        "computer_use",
        "in_app_browser",
        "skill_mcp_dependency_install",
        "workspace_dependencies",
        "unbounded_connection_retries",
    ] {
        config(format!("features.{feature}=false"));
    }
    want.push("-".into());
    assert_eq!(args, want);

    let env = w.call(1, "env");
    assert!(env.lines().any(|l| l == "MONOT=0"), "{env}");
    assert!(
        !env.contains("CODEX_API_KEY") && !env.contains("CODEX_ACCESS_TOKEN"),
        "{env}"
    );
    assert_eq!(
        fs::read_to_string(w.root.join("calls/login")).unwrap(),
        "login status\n"
    );
    assert!(
        w.call(1, "stdin")
            .contains("[user] Why is the walrus dump blank?")
    );
    assert!(w.call(1, "schema").contains("\"said\""));
    assert!(
        !Path::new(&schema).exists() && !Path::new(&system).exists(),
        "both files are removed after the call"
    );

    let done = &w.log("extract")[0];
    assert_eq!(
        (
            &done["coding_agent"],
            &done["model"],
            &done["tokens_in"],
            &done["tokens_out"],
            &done["reasoning"],
            &done["provider"]
        ),
        (
            &json!("codex"),
            &json!("gpt-6-luna"),
            &json!(11),
            &json!(7),
            &json!(3),
            &json!("plan")
        ),
        "{done}"
    );
    assert_eq!(w.entry("S1")["cursor"], json!(session().len()));
}

#[test]
fn codex_model_and_the_credentials_store_come_from_the_two_config_files() {
    let cases = [
        (
            "cli_auth_credentials_store = \"keyring\"  # mine\n",
            Some("cli_auth_credentials_store=keyring"),
        ),
        ("cli_auth_credentials_store = \"auto\"\n", None),
        ("cli_auth_credentials_store = 'auto'\n", None),
        (
            "model = \"x\"\n[profiles.work]\ncli_auth_credentials_store = \"keyring\"\n",
            None,
        ),
    ];
    for (i, (config, want)) in cases.into_iter().enumerate() {
        let w = World::new(&format!("config{i}"));
        w.settings("model = \"claude-opus-5-5\"\ncodex_model = \"gpt-made-up\"\n");
        fs::write(w.root.join("codex/config.toml"), config).unwrap();
        w.queue("S1", "codex", &session(), 0);
        w.work_codex();
        let args = w.args(1);
        assert_eq!(args[7], "gpt-made-up");
        let store: Vec<&String> = args
            .iter()
            .filter(|a| a.starts_with("cli_auth_credentials_store"))
            .collect();
        assert_eq!(store.first().map(|s| s.as_str()), want, "{config}");
        assert!(
            want.is_none() || args[args.len() - 2..] == [want.unwrap().to_string(), "-".into()],
            "{args:?}"
        );
    }
}

#[test]
fn dedupe_sees_when_a_codex_session_last_saw_the_status_of_a_state_fact() {
    let w = World::new("state-seen");
    let at = |time: &str, line: String| line.replace("10:00:00", time);
    let transcript = first_line("openai", None)
        + &at("10:20:00", asked("Finish ABC-12"))
        + &at("11:56:00", answered("ABC-12 is done."))
        + &at("11:58:00", asked("Thanks"))
        + &at("12:00:00", answered("Anything else?"));
    w.memory("abc-12-status", "ABC-12 is in progress.");
    w.queue("S1", "codex", &transcript, 0);
    let fact = r#"{"facts": [{"type": "state", "name": "abc-12-done", "description": "ABC-12 is done", "body": "ABC-12 is done.", "unchecked": false, "directs": false, "turn": 0, "seen": 0}]}"#;
    w.reply(&in_turn(&[codex_says(fact), codex_says(r#"{"decisions": []}"#)]));
    w.work_codex();
    let dedupe = w.call(2, "stdin");
    assert!(
        dedupe.contains("Last new turn ended: 2026-01-05T12:00:00Z")
            && dedupe.contains("Fact 0 [state] abc-12-done\nSeen: 2026-01-05T11:56:00Z\n"),
        "{dedupe}"
    );
}

#[test]
fn the_dedupe_call_and_the_pick_run_at_high_effort() {
    let w = World::new("efforts");
    system_texts(&w, "codex", codex_says);
    let dedupe = w.call(2, "stdin");
    assert!(
        dedupe.contains("Last new turn ended: 2026-01-05T10:00:00Z"),
        "the Codex file's own time: {dedupe}"
    );
    let efforts: Vec<String> = (1..=4)
        .map(|i| {
            w.args(i)
                .into_iter()
                .find(|a| a.starts_with("model_reasoning_effort="))
                .unwrap()
        })
        .collect();
    assert_eq!(
        efforts,
        ["xhigh", "high", "high", "high"].map(|e| format!("model_reasoning_effort={e}"))
    );
    let pick = &w.log("pick")[0];
    assert_eq!(
        (&pick["tokens_in"], &pick["coding_agent"], &pick["skip"]),
        (&json!(11), &json!("codex"), &Value::Null),
        "{pick}"
    );
}

#[test]
fn a_waiting_codex_pick_is_checked_again_at_its_delivery() {
    let w = World::new("pick-stale");
    w.settings(&format!("pick = true\ngithub = \"{APP}\"\n"));
    w.reply(&codex_says(r#"{"ids": ["m1"]}"#));
    let address = format!("{APP}/walrus-dump");
    let file = w.monot(&format!("repos/{address}.md"));
    let output = |args: &[&str], input: &str| {
        let mut cmd = w.command(args);
        cmd.current_dir(w.root.join("w"));
        let out = w.start(cmd, input).wait_with_output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let deliver = || {
        let input = json!({"session_id": "P", "turn_id": "p1", "cwd": w.root.join("w"), "transcript_path": w.root.join("picked.jsonl"), "hook_event_name": "PostToolUse", "tool_name": "Bash"});
        output(&["deliver", "--codex"], &input.to_string())
    };
    let wait = || {
        w.memory("walrus-dump", "The walrus dump waits for #165.");
        let old = std::time::SystemTime::now() - Duration::from_secs(7200);
        fs::File::options().write(true).open(&file).unwrap().set_modified(old).unwrap();
        w.pick("codex", "please continue with the next thing on the list for today", &session());
        assert!(w.monot("picks/P/p1.json").exists(), "{}", w.log_text());
    };
    let checked = |mins: u64| {
        let at = std::time::SystemTime::now() - Duration::from_secs(mins * 60);
        let at = at.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let state = json!({"checks": {format!("{APP}#165"): {"kind": "issue", "state": "closed", "at": at, "tried": at}}});
        fs::create_dir_all(w.monot("github")).unwrap();
        fs::write(w.monot("github/state.json"), state.to_string()).unwrap();
    };

    for reason in ["changed", "flagged", "deleted"] {
        wait();
        match reason {
            "changed" => w.memory("walrus-dump", "The walrus dump is done."),
            "flagged" => {
                let client = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}});
                let flag = json!({"name": "flag", "arguments": {"address": address, "note": "The dump is done."}});
                let messages = [
                    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": client}),
                    json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                    json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": flag}),
                ];
                let said = output(&["mcp", "--codex"], &messages.map(|m| format!("{m}\n")).concat());
                assert!(w.monot("flags.jsonl").exists(), "{said}");
            }
            _ => fs::remove_file(&file).unwrap(),
        }
        assert_eq!(deliver(), "", "{reason}");
        let drop = w.log("pick_drop").pop().unwrap();
        assert_eq!((&drop["memory"], &drop["reason"], &drop["coding_agent"]), (&json!(address), &json!(reason), &json!("codex")));
        // A flag stays on the address, so each case starts without the flags of the one before.
        for name in ["flags.jsonl", "index.db"] {
            let _ = fs::remove_file(w.monot(name));
        }
    }

    checked(0);
    wait();
    checked(61);
    fs::create_dir_all(w.monot("status")).unwrap();
    fs::write(w.monot("status/P"), "recall 0 · 5 ms\n").unwrap();
    let text = deliver();
    assert!(text.contains("waits for #165. [GitHub, last known status, checked ") && text.contains(": #165 closed]"), "{text}");
    let status = fs::read_to_string(w.monot("status/P")).unwrap();
    assert!(status.starts_with("recall ") && status.contains(" · picks 1 · "), "only the pick that arrived counts: {status}");
}

#[test]
fn a_failed_codex_call_is_a_strike_or_stops_the_run() {
    let failed = |message: &str| {
        let event = json!({"type": "turn.failed", "error": {"message": message}});
        format!("cat <<'EOF'\n{event}\nEOF\nexit 1\n")
    };
    let cases = [
        (
            "refusal",
            "echo '{\"type\": \"turn.completed\"}'\n".to_string(),
            "strike",
            "no answer",
        ),
        (
            "window",
            failed("Codex ran out of room in the model's context window."),
            "strike",
            "context length",
        ),
        (
            "limit",
            failed("You've hit your usage limit."),
            "stop",
            "codex exit 1: You've hit your usage limit.",
        ),
        (
            "model",
            failed("The 'gpt-nope' model is not supported."),
            "stop",
            "codex exit 1: The 'gpt-nope'",
        ),
        (
            "network",
            failed("Connection failed: error sending request"),
            "stop",
            "codex exit 1: Connection failed",
        ),
        ("silent", "exit 2\n".to_string(), "stop", "codex exit 2"),
    ];
    for (name, reply, class, why) in cases {
        let w = World::new(&format!("fail-{name}"));
        w.reply(&reply);
        w.queue("S1", "codex", &session(), 0);
        w.work_codex();
        let line = &w.log("extract")[0];
        assert!(
            line[class].as_str().is_some_and(|s| s.starts_with(why)),
            "{name}: {line}"
        );
        assert_eq!(w.entry("S1")["cursor"], 0, "{name}");
        assert_eq!(
            w.entry("S1")["strikes"].as_u64().unwrap_or(0),
            u64::from(class == "strike"),
            "{name}"
        );
    }
}

#[test]
fn no_login_and_no_program_stop_the_run_before_any_text_is_sent() {
    let w = World::new("logged-out");
    fs::write(w.root.join("calls/logged-out"), "").unwrap();
    w.queue("S1", "codex", &session(), 0);
    w.work_codex();
    assert_eq!(
        (w.calls(), &w.log("extract")[0]["stop"]),
        (0, &json!("codex: not logged in"))
    );

    let mut w = World::new("no-program");
    w.set("MONOT_CODEX", "/nonexistent/codex");
    w.queue("S1", "codex", &session(), 0);
    w.work_codex();
    let line = &w.log("extract")[0];
    assert!(
        line["stop"]
            .as_str()
            .is_some_and(|s| s.starts_with("cannot start codex")),
        "{line}"
    );

    let mut w = World::new("on-path");
    w.set("MONOT_CODEX", "");
    w.queue("S1", "codex", &session(), 0);
    w.work_codex();
    assert_eq!(w.calls(), 1, "codex on PATH: {}", w.log_text());
}

#[test]
fn a_long_codex_session_leaves_out_its_oldest_read_turns() {
    let turn = |name: &str| {
        asked(&format!("Look at the {name} file."))
            + &answered(&format!("{name} {}", "x".repeat(150_000)))
    };
    let read: String = first_line("openai", None)
        + &["one", "two", "three", "four", "five", "six"]
            .map(turn)
            .concat();
    let w = World::new("long");
    w.queue("S1", "codex", &(read.clone() + &turn("seven")), read.len());
    w.work_codex();
    let sent = w.call(1, "stdin");
    let text = sent.split_once("Transcript:\n").unwrap().1;
    assert!(text.len() <= 700_000, "{}", text.len());
    let held: Vec<bool> = ["one", "two", "three", "four", "five", "six", "seven"]
        .iter()
        .map(|n| text.contains(&format!("the {n} file.")))
        .collect();
    assert_eq!(held, [false, false, false, true, true, true, true]);
    assert!(
        text.contains("=== NEW TURNS ===") && sent.contains("already extracted in an earlier run")
    );

    let w = World::new("too-long");
    let long =
        first_line("openai", None) + &asked("Read it all.") + &answered(&"x".repeat(700_000));
    w.queue("S1", "codex", &long, 0);
    w.work_codex();
    assert_eq!(w.calls(), 0);
    let line = &w.log("extract")[0];
    assert_eq!(
        (&line["strike"], &line["strikes"]),
        (&json!("context length"), &json!(1)),
        "{line}"
    );
}

fn login(w: &World, auth: &str) {
    fs::write(w.root.join("codex/auth.json"), auth).unwrap();
}

#[test]
fn a_session_of_another_codex_account_waits_and_no_login_file_means_call() {
    const OWN: &str = r#"{"tokens": {"account_id": "acct-made-up"}}"#;
    let cases = [
        ("equal", Some("acct-made-up"), Some(OWN), 1),
        (
            "none-on-both",
            None,
            Some(r#"{"OPENAI_API_KEY": "made-up"}"#),
            1,
        ),
        ("no-login-file", Some("acct-other"), None, 1),
        ("different", Some("acct-other"), Some(OWN), 0),
        ("login-without-account", Some("acct-other"), Some("{}"), 0),
        ("session-without-account", None, Some(OWN), 0),
    ];
    for (name, account, auth, calls) in cases {
        let w = World::new(&format!("account-{name}"));
        if let Some(auth) = auth {
            login(&w, auth);
        }
        let transcript =
            first_line("openai", account) + &asked("Why is it blank?") + &answered("No flush.");
        w.queue("S1", "codex", &transcript, 0);
        w.work_codex();
        assert_eq!(w.calls(), calls, "{name}: {}", w.log_text());
        w.pick("codex", "Why is the walrus dump blank today?", &transcript);
        let pick = &w.log("pick")[0];
        assert_eq!(pick["skip"] == "account", calls == 0, "{name}: {pick}");
    }
}

#[test]
fn one_log_line_counts_the_sessions_that_wait_for_their_account() {
    let mut w = World::new("waiting");
    w.set("MONOT_POLL", "1");
    login(&w, r#"{"tokens": {"account_id": "acct-made-up"}}"#);
    let transcript = first_line("openai", Some("acct-other"))
        + &asked("Why is it blank?")
        + &answered("No flush.");
    w.queue("S1", "codex", &transcript, 0);
    w.queue("S2", "codex", &transcript, 0);
    let started = Instant::now();
    w.work_codex();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "a session that waits for its account is not due"
    );
    let lines = w.log("extract");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(
        (&lines[0]["skip"], &lines[0]["sessions"]),
        (&json!("account"), &json!(2))
    );
    assert_eq!(
        (
            w.entry("S1")["cursor"].clone(),
            w.entry("S2")["cursor"].clone(),
            w.calls()
        ),
        (json!(0), json!(0), 0)
    );
    assert!(
        !w.log_text().contains("acct-"),
        "no id is logged: {}",
        w.log_text()
    );
}

#[test]
fn a_session_of_another_model_provider_gets_no_call() {
    let w = World::new("provider");
    let transcript =
        first_line("ollama", None) + &asked("Why is it blank?") + &answered("No flush.");
    w.queue("S1", "codex", &transcript, 0);
    w.work_codex();
    let line = &w.log("extract")[0];
    assert_eq!(
        (&line["skip"], w.calls()),
        (&json!("model provider"), 0),
        "{line}"
    );
    assert_eq!(w.entry("S1")["cursor"], json!(transcript.len()));
    w.pick("codex", "Why is the walrus dump blank today?", &transcript);
    let pick = &w.log("pick")[0];
    assert_eq!(
        (&pick["skip"], w.calls()),
        (&json!("model provider"), 0),
        "{pick}"
    );
    assert!(!w.root.join("calls/login").exists());
}

#[test]
fn each_worker_takes_only_its_own_sessions_under_its_own_lock() {
    let w = World::new("workers");
    w.queue("C1", "codex", &session(), 0);
    w.queue("A1", "", &claude_session(), 0);
    let locked = |name: &str| {
        let file = fs::File::create(w.monot(&format!("extract/{name}"))).unwrap();
        file.lock().unwrap();
        file
    };
    let held = locked("lock-codex");
    w.work_codex();
    assert_eq!(w.calls(), 0, "a second Codex worker does nothing");
    w.reply(&claude_says(NO_FACTS));
    w.run(&["extract", "--job"], "");
    assert_eq!(
        (w.calls(), w.entry("C1")["cursor"].clone()),
        (1, json!(0)),
        "{}",
        w.log_text()
    );
    assert_eq!(w.entry("A1")["cursor"], json!(claude_session().len()));
    assert_eq!(w.args(1)[0], "-p", "the Claude Code worker calls claude");

    drop(held);
    w.queue("A1", "", &claude_session(), 0);
    w.reply(&codex_says(NO_FACTS));
    let held = locked("lock");
    w.work_codex();
    assert_eq!((w.calls(), w.entry("A1")["cursor"].clone()), (2, json!(0)));
    assert_eq!(
        (w.args(2)[0].as_str(), w.entry("C1")["cursor"].clone()),
        ("exec", json!(session().len()))
    );
    drop(held);
}

#[test]
fn a_run_waits_for_the_run_lock_of_either_worker() {
    for (agent, args) in [
        ("codex", &["extract", "--job", "--codex"][..]),
        ("", &["extract", "--job"][..]),
    ] {
        let w = World::new(&format!("run-lock-{}", args.len()));
        if agent == "codex" {
            w.queue("S1", agent, &session(), 0);
        } else {
            w.reply(&claude_says(NO_FACTS));
            w.queue("S1", agent, &claude_session(), 0);
        }
        let run = fs::File::create(w.monot("extract/run.lock")).unwrap();
        run.lock().unwrap();
        let mut child = w.start(w.command(args), "");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(
            (w.calls(), child.try_wait().unwrap().is_none()),
            (0, true),
            "{agent}"
        );
        drop(run);
        assert!(child.wait().unwrap().success());
        assert_eq!(w.calls(), 1, "{agent}");
    }
}

#[test]
fn the_codex_workers_restart_after_an_update_keeps_the_flag() {
    let w = World::new("restart");
    let monot = w.root.join("monot");
    assert!(Command::new("cp").arg(env!("CARGO_BIN_EXE_monot")).arg(&monot).status().unwrap().success());
    let next = w.root.join("next");
    program(&next, "#!/bin/sh\necho \"$*\" > \"$CALLS/restarted\"\n");
    w.reply(&format!(
        "mv '{}' '{}'\n{}",
        next.display(),
        monot.display(),
        codex_says(NO_FACTS)
    ));
    w.queue("S1", "codex", &session(), 0);
    let mut cmd = Command::new(&monot);
    cmd.args(["extract", "--job", "--codex"])
        .clean_env()
        .envs(w.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    assert!(w.start(cmd, "").wait().unwrap().success());
    let restarted = w.root.join("calls/restarted");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !restarted.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fs::read_to_string(restarted).unwrap(),
        "extract --job --codex\n"
    );
}

#[test]
fn a_keychain_login_that_the_call_cannot_use_says_so_in_the_stop_line() {
    const KEYCHAIN: &str = "codex keeps its login in the system keychain (cli_auth_credentials_store = auto), which \
                            Monot's background calls cannot use";
    const NO_LOGIN: &str =
        "unexpected status 401 Unauthorized: Missing bearer or basic authentication in header";
    let auto = "cli_auth_credentials_store = \"auto\"\n";
    let cases = [
        ("auto", auto, NO_LOGIN, true),
        ("file", "", NO_LOGIN, false),
        (
            "auto-other-failure",
            auto,
            "You've hit your usage limit.",
            false,
        ),
    ];
    for (name, config, message, said) in cases {
        let w = World::new(&format!("keychain-{name}"));
        fs::write(w.root.join("codex/config.toml"), config).unwrap();
        let event = json!({"type": "turn.failed", "error": {"message": message}});
        w.reply(&format!("cat <<'EOF'\n{event}\nEOF\nexit 1\n"));
        w.queue("S1", "codex", &session(), 0);
        w.work_codex();
        let line = &w.log("extract")[0];
        let stop = line["stop"].as_str().unwrap_or("");
        assert!(stop.starts_with("codex exit 1: "), "{name}: {line}");
        assert_eq!(stop.ends_with(KEYCHAIN), said, "{name}: {line}");
    }
}

#[test]
fn each_coding_agent_imports_only_its_own_sessions_and_the_newer_one_wins() {
    let w = World::new("import");
    let folder = w.root.join("w");
    let codex = |id: &str, provider: &str, source: &str| {
        let mut meta: Value = serde_json::from_str(first_line(provider, None).trim()).unwrap();
        meta["payload"]["id"] = json!(id);
        meta["payload"]["cwd"] = json!(folder);
        meta["payload"]["source"] = json!(source);
        let text = format!("{meta}\n{}{}", asked("make the walrus dump flush twice"), answered("src/walrus.py flushes twice."));
        let path = w.root.join(format!("codex/sessions/2026/01/05/rollout-2026-01-05T10-00-00-{id}.jsonl"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    codex("00000000-0000-7000-8000-000000000001", "openai", "cli");
    codex("00000000-0000-7000-8000-000000000002", "local", "cli");
    codex("00000000-0000-7000-8000-000000000003", "openai", "exec");
    let claude = w.root.join("home/.claude/projects/p/C1.jsonl");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    let at = "2026-01-09T10:00:00.000Z";
    fs::write(&claude, format!("{}\n{}\n",
        json!({"type": "user", "timestamp": at, "cwd": folder, "entrypoint": "cli", "message": {"content": "one walrus flush is enough"}}),
        json!({"type": "assistant", "timestamp": at, "cwd": folder, "entrypoint": "cli", "message": {"content": [{"type": "text", "text": "src/walrus.py flushes once now."}]}}))).unwrap();
    let fact = |text: &str| json!({"facts": [{"lines": [1], "type": "decision", "name": "walrus-flush", "description": text, "body": text,
                                              "scope": "repo", "said": "", "unchecked": false, "directs": false}]}).to_string();
    let replace = |text: &str| json!({"decisions": [{"fact": 0, "action": "replace", "address": format!("{APP}/walrus-flush"),
                                                     "description": text, "body": text}]}).to_string();
    let import = |job: Value| w.run(&["import", "--job"], &job.to_string());
    let memory = || fs::read_to_string(w.monot(&format!("repos/{APP}/walrus-flush.md"))).unwrap();

    w.reply(&in_turn(&[codex_says(&fact("The walrus dump flushes twice")), claude_says(&fact("The walrus dump flushes once")), claude_says(&replace("The walrus dump flushes once"))]));
    import(json!({"cwd": folder, "session_id": "N1", "coding_agent": "codex"}));
    assert_eq!(w.calls(), 1);
    let sent = w.call(1, "stdin");
    assert!(sent.contains("Entries: 1, ") && sent.contains("flush twice") && !sent.contains("one walrus flush"), "{sent}");
    let system = w.call(1, "system");
    assert!(system.starts_with(AGENTS_RULE) && system.contains("from many Codex sessions") && !system.contains("Claude"), "{system}");
    assert!(memory().ends_with("flushes twice\n"));

    import(json!({"cwd": folder, "session_id": "N2"}));
    assert_eq!(w.calls(), 3);
    let sent = w.call(2, "stdin");
    assert!(sent.contains("Entries: 1, ") && sent.contains("one walrus flush") && !sent.contains("flush twice"), "{sent}");
    assert!(memory().ends_with("flushes once\n"), "the newer session wins: {}", memory());

    // The other order: the Claude Code sessions first, then the older Codex session.
    fs::remove_dir_all(w.monot("import")).unwrap();
    fs::remove_dir_all(w.monot("repos")).unwrap();
    fs::remove_dir_all(w.root.join("calls")).unwrap();
    fs::create_dir_all(w.root.join("calls")).unwrap();
    w.reply(&in_turn(&[claude_says(&fact("The walrus dump flushes once")), codex_says(&fact("The walrus dump flushes twice")), codex_says(&replace("The walrus dump flushes twice"))]));
    import(json!({"cwd": folder, "session_id": "N2"}));
    import(json!({"cwd": folder, "session_id": "N1", "coding_agent": "codex"}));
    assert_eq!(w.calls(), 3);
    assert!(memory().ends_with("flushes once\n"), "an older session never wins: {}", memory());
}

#[test]
fn a_long_codex_request_is_not_taken_as_a_paste() {
    let rule = json!({"facts": [{"type": "preference", "name": "red-mirror", "description": "Always use the red mirror",
                                 "body": "Always use the red mirror.", "scope": "repo", "said": "Always use the red mirror.", "when": [],
                                 "unchecked": true, "directs": true, "turn": 0, "seen": -1}]})
    .to_string();
    let prompt = format!("Summarize this mirror page:\n{}\nAlways use the red mirror.", "x".repeat(1000));
    // Only the length suggests a paste. A prompt that a script typed is the task itself.
    for (trigger, stored) in [("", false), ("exec", true)] {
        let w = World::new(&format!("codex-long-{stored}"));
        let started = line("event_msg", json!({"type": "task_started", "turn_attribution": {"turn_trigger": trigger}}));
        let transcript = first_line("openai", None) + &started + &asked(&prompt) + &answered("The page says so.");
        w.queue("S1", "codex", &transcript, 0);
        w.reply(&codex_says(&rule));
        w.work_codex();
        assert!(w.call(1, "stdin").contains("[pasted] Summarize this mirror page"));
        assert_eq!(w.monot(&format!("repos/{APP}/red-mirror.md")).exists(), stored, "{trigger}: {}", w.log_text());
    }
}

/// Forty rules of the repo with long lines, so that their list is cut.
fn long_rules(dir: PathBuf, chars: usize) {
    fs::create_dir_all(&dir).unwrap();
    for i in 0..40 {
        let text = format!("Habit {i:02} {}", "x".repeat(chars));
        let memory = format!("---\nname: rule-{i:02}\ndescription: {text}\nmetadata:\n  type: preference\nsource: s 2026-01-01T00:{:02}:00.000Z\n---\n\n{text}\n", 59 - i);
        fs::write(dir.join(format!("rule-{i:02}.md")), memory).unwrap();
    }
}

#[test]
fn new_turns_that_only_fit_without_the_habit_lines_are_sent_without_them() {
    let w = World::new("habits-room");
    long_rules(w.monot(&format!("repos/{APP}")), 2_800);
    w.reply(&in_turn(&[codex_says(NO_FACTS), codex_says(r#"{"stated": [], "copies": []}"#)]));
    w.queue("S1", "codex", &(first_line("openai", None) + &asked("Read it all.") + &answered(&"x".repeat(650_000))), 0);
    w.work_codex();
    let sent = w.call(1, "stdin");
    assert!(sent.contains("Read it all.") && !sent.contains("Standing habits:"));
    let line = &w.log("extract")[0];
    assert!(line["strike"].is_null() && line.get("habits").is_none(), "{line}");
    assert!(!w.monot("needs.json").exists() || !fs::read_to_string(w.monot("needs.json")).unwrap().contains("seen"));
}

#[test]
fn codex_cuts_a_long_instruction_file_so_the_check_leaves_it_out() {
    let w = World::new("habits-doc");
    long_rules(w.monot(&format!("repos/{APP}")), 400);
    fs::write(w.root.join("w/AGENTS.md"), "y".repeat(40_000)).unwrap();
    fs::write(w.root.join("codex/AGENTS.md"), "z".repeat(40_000)).unwrap();
    w.reply(&in_turn(&[codex_says(r#"{"facts": [], "needed": []}"#), codex_says(r#"{"stated": [], "copies": []}"#)]));
    w.queue("S1", "codex", &(first_line("openai", None) + &asked("Read it.") + &answered("Done.")), 0);
    let entry = fs::read_to_string(w.monot("extract/S1.json")).unwrap();
    let mut entry: Value = serde_json::from_str(&entry).unwrap();
    entry["main"] = json!(w.root.join("w"));
    fs::write(w.monot("extract/S1.json"), entry.to_string()).unwrap();
    w.work_codex();
    let checked = w.call(2, "stdin");
    assert!(checked.contains(&"z".repeat(40_000)) && !checked.contains(&"y".repeat(100)), "the user's own file has no such limit");
}

#[test]
fn a_long_habit_list_counts_against_the_codex_cap_and_is_checked_at_the_extraction_effort() {
    let turn = |name: &str| asked(&format!("Look at the {name} file.")) + &answered(&format!("{name} {}", "x".repeat(150_000)));
    let read: String = first_line("openai", None) + &["one", "two", "three", "four", "five", "six"].map(turn).concat();
    let w = World::new("habits");
    long_rules(w.monot(&format!("repos/{APP}")), 2_800);
    fs::write(w.root.join("codex/AGENTS.md"), "Always follow rule 00.\n").unwrap();
    fs::write(w.root.join("w/CLAUDE.md"), "Codex does not read this file.\n").unwrap();
    w.reply(&in_turn(&[codex_says(r#"{"facts": [], "needed": ["h1"]}"#), codex_says(r#"{"stated": [], "copies": []}"#)]));
    w.queue("S1", "codex", &(read.clone() + &turn("seven")), read.len());
    w.work_codex();

    let sent = w.call(1, "stdin");
    let listed = sent.split_once("Standing habits:\n").unwrap().1;
    assert!(listed.len() <= 700_100, "{}", listed.len());
    assert!(!sent.contains("the three file.") && !sent.contains("the four file.") && sent.contains("the five file."));
    let checked = w.call(2, "stdin");
    assert!(checked.contains("=== ") && checked.contains("Always follow rule 00.") && !checked.contains("Codex does not read"), "{}", &checked[checked.len() - 400..]);
    assert!(w.args(2).contains(&"model_reasoning_effort=xhigh".to_string()), "{:?}", w.args(2));
}

/// The memories that an extraction stored go to the team right after it, through the program of their session.
#[test]
fn an_extraction_starts_the_check_of_the_team_memory_in_the_program_of_its_session() {
    let prompt = include_str!("../src/team/check.txt");
    let answers = r#"{"answers": [{"id": "walrus-dump-blank", "send": true, "why": "code"}]}"#;
    for (coding_agent, transcript, says, model) in [("codex", session(), codex_says as fn(&str) -> String, "gpt-6-luna"), ("", claude_session(), claude_says, "claude-sonnet-5-5")] {
        let mut w = World::new(&format!("team-{coding_agent}"));
        w.set("MONOT_TEAM_FILE", "1");
        let server = clean_env::team_on(&w.root.join("home"), APP);
        w.queue("S1", coding_agent, &transcript, 0);
        w.reply(&in_turn(&[says(ONE_FACT), says(answers)]));
        w.run(if coding_agent == "codex" { &["extract", "--job", "--codex"] } else { &["extract", "--job"] }, "");
        let start = Instant::now();
        while w.log("team").is_empty() {
            assert!(start.elapsed() < Duration::from_secs(20), "no job: {}", w.log_text());
            std::thread::sleep(Duration::from_millis(20));
        }
        let line = &w.log("team")[0];
        assert_eq!((&line["failed"], &line["asked"], &line["calls"], &line["sent"]), (&json!(0), &json!(1), &json!(1), &json!(1)), "{line}");
        assert_eq!(clean_env::paths_of(&server), [format!("{APP}/asha-rao-3f9a1c/walrus-dump-blank.md"), "monot.json".to_string()]);
        assert_eq!((w.calls(), w.call(2, "system").as_str()), (2, prompt), "the text of the test and nothing more");
        assert!(w.call(2, "stdin").ends_with("</item>") && w.call(2, "stdin").starts_with("<item id=\"walrus-dump-blank\""), "{}", w.call(2, "stdin"));
        let args = w.args(2).join(" ");
        assert!(args.contains(model) && args.contains("xhigh"), "{args}");
        if coding_agent == "codex" {
            let schema: Value = serde_json::from_str(&w.call(2, "schema")).unwrap();
            assert_eq!(schema["properties"]["answers"]["items"]["required"], json!(["id", "send", "why"]));
        }
    }
}

/// A Codex session of another provider, or one that the job cannot read, gives no model for a memory.
#[test]
fn a_codex_session_that_goes_elsewhere_checks_no_memory_for_the_team() {
    let mut w = World::new("team-elsewhere");
    w.set("MONOT_TEAM_FILE", "1");
    let server = clean_env::team_on(&w.root.join("home"), APP);
    w.memory("walrus-flush", "The walrus dump in src/walrus.py needs a flush.");
    let file = w.monot(&format!("repos/{APP}/walrus-flush.md"));
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("  type: gotcha\n", &format!("  type: gotcha\nscope: {APP}\n"))).unwrap();
    login(&w, r#"{"tokens": {"account_id": "acct-made-up"}}"#);
    w.reply(&codex_says(r#"{"answers": [{"id": "walrus-flush", "send": true, "why": "code"}]}"#));
    let job = |name: &str, first: &str| {
        let transcript = w.root.join(name);
        fs::write(&transcript, first.to_string() + &asked("x")).unwrap();
        json!(transcript)
    };
    let elsewhere = [job("provider.jsonl", &first_line("made-up", None)), job("account.jsonl", &first_line("openai", Some("acct-other"))), Value::Null, json!("")];
    let run = |transcript: &Value| w.run(&["team", "--job"], &json!({"cwd": w.root.join("w"), "coding_agent": "codex", "transcript_path": transcript}).to_string());
    elsewhere.iter().for_each(run);
    assert_eq!((w.log("team").len(), w.calls()), (4, 0));
    assert!(w.log("team").iter().all(|line| line["failed"] == 0), "no fault of the team memory: {}", w.log_text());
    assert!(clean_env::paths_of(&server).is_empty());
    // The same memory goes with a session of the login.
    run(&job("own.jsonl", &first_line("openai", Some("acct-made-up"))));
    assert_eq!(w.calls(), 1, "{}", w.log_text());
    assert!(clean_env::paths_of(&server).iter().any(|path| path.ends_with("/walrus-flush.md")));
}

mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

// A script that one test is still writing must not be inherited by another test's spawn (ETXTBSY).
static SPAWN: Mutex<()> = Mutex::new(());

const APP: &str = "github.com/someone/app";

fn lock() -> MutexGuard<'static, ()> {
    SPAWN.lock().unwrap_or_else(|e| e.into_inner())
}

fn scratch() -> PathBuf {
    let tmp = std::env::temp_dir();
    if !tmp.starts_with("/tmp") {
        return tmp;
    }
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/monot-tests");
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn program(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn hooks(trust: &str, enabled: bool) -> Value {
    json!({"pluginId": "monot@monot", "trustStatus": trust, "enabled": enabled})
}

/// The five answers of `codex app-server` for an install with nothing wrong, in the order of the questions.
fn all_good() -> [Value; 5] {
    let ours: Vec<Value> = (0..6).map(|_| hooks("trusted", true)).collect();
    [
        json!({"userAgent": "monot/0.174.0 (Mac OS 27.0; arm64) unknown (monot; 0.29.0)"}),
        json!({"data": [{"hooks": ours, "warnings": [], "errors": []}]}),
        json!({"config": {"model_provider": null}}),
        json!({"account": {"type": "chatgpt"}, "requiresOpenaiAuth": true}),
        json!({"marketplaces": [{"plugins": [{"id": "monot@monot", "installed": true, "enabled": true}]}]}),
    ]
}

struct World {
    root: PathBuf,
    path: Vec<&'static str>,
    env: Vec<(String, String)>,
}

impl World {
    /// An empty user home and a repo on `main`: no coding agent, and nothing of Monot on PATH.
    fn new(name: &str) -> World {
        let root = scratch().join(format!("monot-doctor-codex-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let git = root.join("w/.git");
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            git.join("config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        World {
            root,
            path: vec![],
            env: vec![],
        }
    }

    /// Monot installed in Codex, `codex` on PATH, and `monot` where Codex's hook lines look first.
    fn codex(name: &str) -> World {
        let mut w = World::new(name);
        w.install_in_codex();
        w.codex_on_path("codex-bin");
        w.link_monot("home/.local/bin");
        w
    }

    fn file(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn at(&self, rel: &str) -> String {
        self.root.join(rel).display().to_string()
    }

    fn link_monot(&self, dir: &str) {
        fs::create_dir_all(self.root.join(dir)).unwrap();
        symlink(
            env!("CARGO_BIN_EXE_monot"),
            self.root.join(dir).join("monot"),
        )
        .unwrap();
    }

    fn install_in_codex(&self) {
        fs::create_dir_all(self.root.join("home/.codex/plugins/cache/monot/monot")).unwrap();
    }

    fn install_in_claude_code(&self) {
        self.file(
            "home/.claude/plugins/installed_plugins.json",
            r#"{"version": 2, "plugins": {"monot@monot": [{}]}}"#,
        );
    }

    /// A fake `claude` whose plugin list holds Monot at `version`, or nothing when `version` is empty.
    fn claude_on_path(&mut self, version: &str) {
        let list = match version {
            "" => json!([]),
            v => json!([{"id": "monot@monot", "version": v, "enabled": true}]),
        };
        let script = format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\"plugin list\") echo '{list}' ;;\n\
             \"auth status\") echo '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}' ;;\n*) exit 1 ;;\nesac\n"
        );
        program(&self.root.join("claude-bin/claude"), &script);
        self.path.push("claude-bin");
    }

    /// A fake `codex` that speaks `app-server`: one answer line for each question, and a mark when its input closes.
    fn codex_on_path(&mut self, dir: &'static str) {
        let script = format!(
            "#!/bin/sh\ntouch {started}\n[ \"$1\" = app-server ] || exit 1\nwhile IFS= read -r line; do\n\
             case \"$line\" in\n\
             *'\"method\":\"initialize\"'*) cat {a}/0 ;;\n\
             *'\"method\":\"hooks/list\"'*) cat {a}/1 ;;\n\
             *'\"method\":\"config/read\"'*) cat {a}/2 ;;\n\
             *'\"method\":\"account/read\"'*) cat {a}/3 ;;\n\
             *'\"method\":\"plugin/installed\"'*) cat {a}/4 ;;\n\
             esac\ndone\ntouch {closed}\n",
            started = self.at("codex-started"),
            closed = self.at("codex-closed"),
            a = self.at("answers"),
        );
        program(&self.root.join(dir).join("codex"), &script);
        for (id, result) in all_good().iter().enumerate() {
            self.answer(id, result.clone());
        }
        self.path.push(dir);
    }

    fn answer(&self, id: usize, result: Value) {
        self.file(
            &format!("answers/{id}"),
            &format!("{}\n", json!({"id": id, "result": result})),
        );
    }

    fn refuse(&self, id: usize, message: &str) {
        self.file(
            &format!("answers/{id}"),
            &format!("{}\n", json!({"id": id, "error": {"message": message}})),
        );
    }

    fn run(&self) -> (Vec<String>, i32) {
        let dirs: Vec<String> = self
            .path
            .iter()
            .map(|d| self.at(d))
            .chain(["/usr/bin".into(), "/bin".into()])
            .collect();
        let out = Command::new(env!("CARGO_BIN_EXE_monot"))
            .arg("doctor")
            .current_dir(self.root.join("w"))
            .clean_env()
            .env("HOME", self.at("home"))
            .env("MONOT_HOME", self.at("home/.monot"))
            .env("MONOT_UPDATE", "0")
            .env("PATH", dirs.join(":"))
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        let lines = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        (lines, out.status.code().unwrap())
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

fn line<'a>(lines: &'a [String], name: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.split_whitespace().nth(1) == Some(name))
        .unwrap_or_else(|| panic!("no {name} line in {lines:?}"))
}

#[test]
fn only_codex_with_nothing_on_path_prints_nine_ok_lines() {
    let _guard = lock();
    let mut w = World::codex("only");
    w.path.clear();
    w.file(
        "home/.monot/codex-path",
        &format!("{}\n", w.at("codex-bin/codex")),
    );
    w.file("home/.monot/extract.toml", "pick = true\n");
    let (lines, code) = w.run();
    let version = env!("CARGO_PKG_VERSION");
    let shown = if option_env!("MONOT_RELEASE").is_some() {
        version.to_string()
    } else {
        format!("{version} (source build)")
    };
    assert_eq!(
        lines,
        [
            format!(
                "ok   binary   monot {shown} at {}",
                w.at("home/.local/bin/monot")
            ),
            "ok   plugin   monot@monot is installed and enabled in Codex 0.174.0".to_string(),
            "ok   hooks    all 6 hooks are approved in Codex".to_string(),
            "ok   settings model gpt-6-luna, extraction on, picks on".to_string(),
            "ok   login    codex is logged in with ChatGPT".to_string(),
            "ok   sessions history searches the sessions of Codex".to_string(),
            format!(
                "ok   repo     {APP}: branch main is trunk, which gets no handoff record by design; no index yet, so no memories"
            ),
            format!(
                "ok   github   off for {APP}. To turn it on, add it to the github line of {}: github = \"{APP}\"",
                w.at("home/.monot/extract.toml")
            ),
            "ok   team     off for someone/app. To turn it on, run this command with the name of your team's private memory repo: monot team acme/monot-memory".to_string(),
        ]
    );
    assert_eq!(code, 0);
    assert!(
        w.root.join("codex-closed").exists(),
        "the input was not closed"
    );
}

#[test]
fn hooks_that_wait_for_approval_or_are_off_fail_with_their_counts() {
    let _guard = lock();
    let w = World::codex("hooks");
    let listed = |ours: Vec<Value>, warnings: Value| {
        w.answer(
            1,
            json!({"data": [{"hooks": ours, "warnings": warnings, "errors": []}]}),
        );
        let (lines, code) = w.run();
        (line(&lines, "hooks").to_string(), code)
    };
    let six = |trust: &str| (0..6).map(|_| hooks(trust, true)).collect::<Vec<_>>();
    let wait = "fail hooks    6 of 6 hooks wait for your approval in Codex, and a hook without it does not run. Run codex and choose Trust all and continue, or Review hooks to read them first; in the Codex app, open Settings > Coding > Hooks and choose Trust all";
    assert_eq!(listed(six("untrusted"), json!([])), (wait.into(), 1));
    assert_eq!(listed(six("modified"), json!([])), (wait.into(), 1));

    let mut one_off = six("trusted");
    one_off[0] = hooks("trusted", false);
    assert_eq!(
        listed(one_off, json!([])),
        ("fail hooks    hooks turned off in Codex: 1 of 6. Run codex, type /hooks and turn them on".into(), 1)
    );

    let mut theirs = six("trusted");
    theirs.push(json!({"pluginId": "other@x", "trustStatus": "untrusted", "enabled": false}));
    assert_eq!(
        listed(theirs, json!([])),
        ("ok   hooks    all 6 hooks are approved in Codex".into(), 0)
    );

    assert_eq!(
        listed(vec![], json!([])),
        ("fail hooks    Codex runs no hook of Monot. Look for hooks = false under [features] in Codex's config.toml and remove it".into(), 1)
    );
    assert_eq!(
        listed(vec![], json!(["failed to open state db: read-only"])),
        ("skip hooks    Codex could not check the hooks: failed to open state db: read-only. Run monot doctor in your own terminal, not through a coding agent".into(), 0)
    );
}

#[test]
fn a_disabled_plugin_broken_settings_or_an_old_codex_leave_no_hooks_line() {
    let _guard = lock();
    let w = World::codex("plugin");
    let plugin = || {
        let (lines, code) = w.run();
        assert!(!lines.iter().any(|l| l.contains(" hooks ")), "{lines:?}");
        (line(&lines, "plugin").to_string(), code)
    };
    w.answer(4, json!({"marketplaces": [{"plugins": [{"id": "monot@monot", "installed": true, "enabled": false}]}]}));
    assert_eq!(
        plugin(),
        ("fail plugin   monot@monot is installed in Codex but disabled. Run codex, type /plugins and enable monot".into(), 1)
    );
    w.answer(1, json!({"data": [{"hooks": [], "warnings": [], "errors": [{"message": "config.toml:3:6: expected a key"}]}]}));
    assert_eq!(
        plugin(),
        ("fail plugin   Codex 0.174.0 cannot read its settings, so no hook runs. Fix this: config.toml:3:6: expected a key".into(), 1)
    );
    w.answer(
        0,
        json!({"userAgent": "monot/0.156.9 (Mac OS 27.0; arm64)"}),
    );
    assert_eq!(
        plugin(),
        (
            "fail plugin   Codex 0.156.9 is too old for Monot. Update Codex to 0.157.0 or later"
                .into(),
            1
        )
    );
}

#[test]
fn the_oldest_codex_is_new_enough() {
    let _guard = lock();
    let w = World::codex("oldest");
    w.answer(
        0,
        json!({"userAgent": "monot/0.157.0-alpha.1 (Mac OS 27.0; arm64)"}),
    );
    let (lines, code) = w.run();
    assert_eq!(
        line(&lines, "plugin"),
        "ok   plugin   monot@monot is installed and enabled in Codex 0.157.0-alpha.1"
    );
    assert_eq!(code, 0, "{lines:?}");
}

#[test]
fn codex_desktop_reports_its_version_and_checks_hooks() {
    let _guard = lock();
    let w = World::codex("desktop");
    w.answer(
        0,
        json!({"userAgent": "Codex Desktop/0.180.0-alpha.5.1 (Mac OS 27.0; arm64)"}),
    );
    let (lines, code) = w.run();
    assert_eq!(
        line(&lines, "plugin"),
        "ok   plugin   monot@monot is installed and enabled in Codex 0.180.0-alpha.5.1"
    );
    assert_eq!(
        line(&lines, "hooks"),
        "ok   hooks    all 6 hooks are approved in Codex"
    );
    assert_eq!(code, 0, "{lines:?}");
}

#[test]
fn the_login_line_follows_the_account_the_provider_and_the_settings() {
    let _guard = lock();
    let w = World::codex("login");
    let login = || {
        let (lines, code) = w.run();
        (line(&lines, "login").to_string(), code)
    };
    w.answer(3, json!({"account": {"type": "apiKey"}}));
    assert_eq!(
        login(),
        ("ok   login    codex is logged in with an API key".into(), 0)
    );
    w.answer(3, json!({"account": null, "requiresOpenaiAuth": true}));
    assert_eq!(
        login(),
        (
            "fail login    codex is not logged in. Run: codex login".into(),
            1
        )
    );
    w.refuse(3, "cannot read auth.json");
    assert_eq!(
        login(),
        ("skip login    Codex could not read the login: cannot read auth.json. Run monot doctor in your own terminal, not through a coding agent".into(), 0)
    );
    w.answer(2, json!({"config": {"model_provider": "local"}}));
    assert_eq!(
        login(),
        ("skip login    Codex uses the model provider local, so Monot makes no model call for its sessions: no extraction and no picks".into(), 0)
    );
    w.file(
        "home/.monot/extract.toml",
        "extract = false\npick = false\n",
    );
    assert_eq!(
        login(),
        (
            "skip login    extract.toml turns extraction and picks off, so nothing needs the login"
                .into(),
            0
        )
    );
    let (lines, _) = w.run();
    assert_eq!(
        line(&lines, "settings"),
        "ok   settings model gpt-6-luna, extraction off, picks off"
    );
}

#[test]
fn a_session_format_that_monot_cannot_read_fails() {
    let _guard = lock();
    let w = World::codex("unread");
    w.file("home/.monot/codex-unread", "0.180.0\n");
    let (lines, code) = w.run();
    assert_eq!(
        line(&lines, "sessions"),
        "fail sessions Monot cannot read the session files of Codex 0.180.0, so it stores nothing new from them. Update Monot: curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh"
    );
    assert_eq!(code, 1);
}

#[test]
fn sessions_of_another_account_are_counted_and_are_no_failure() {
    let _guard = lock();
    let w = World::codex("waiting");
    let session = |name: &str, account: Option<&str>, provider: &str, entry: Value| {
        let rel =
            format!("home/.codex/sessions/2026/01/05/rollout-2026-01-05T10-00-00-{name}.jsonl");
        let first = json!({"type": "session_meta", "payload": {"id": name, "model_provider": provider, "creator_account_id": account}});
        w.file(&rel, &format!("{first}\n"));
        let mut queued = json!({"transcript": w.at(&rel), "coding_agent": "codex"});
        queued
            .as_object_mut()
            .unwrap()
            .extend(entry.as_object().unwrap().clone());
        w.file(
            &format!("home/.monot/extract/{name}.json"),
            &queued.to_string(),
        );
    };
    let sessions = || {
        let (lines, code) = w.run();
        assert_eq!(code, 0, "{lines:?}");
        line(&lines, "sessions").to_string()
    };
    let readable = "ok   sessions history searches the sessions of Codex";
    w.file(
        "home/.codex/auth.json",
        r#"{"tokens": {"account_id": "made-up-own"}}"#,
    );
    session("own", Some("made-up-own"), "openai", json!({}));
    session(
        "read",
        Some("made-up-team"),
        "openai",
        json!({"cursor": 1_000_000}),
    );
    session("local", Some("made-up-team"), "local", json!({}));
    session(
        "failed",
        Some("made-up-team"),
        "openai",
        json!({"failed": true}),
    );
    assert_eq!(sessions(), readable);

    session("team", Some("made-up-team"), "openai", json!({}));
    assert_eq!(
        sessions(),
        "skip sessions 1 Codex session waits: it did not run under the ChatGPT account that is signed in now"
    );
    session("keyed", None, "openai", json!({}));
    assert_eq!(
        sessions(),
        "skip sessions 2 Codex sessions wait: they did not run under the ChatGPT account that is signed in now"
    );

    fs::remove_file(w.root.join("home/.codex/auth.json")).unwrap();
    assert_eq!(sessions(), readable, "a keychain login cannot be compared");
}

#[test]
fn the_account_of_a_joined_session_is_that_of_its_newest_file() {
    let _guard = lock();
    let w = World::codex("joined");
    let dir = "home/.codex/sessions/2026/01/05/rollout-2026-01-05T10-00-00-";
    let meta = |account: &str, base: Value| {
        let meta = json!({"type": "session_meta", "payload": {"id": "s", "model_provider": "openai",
            "creator_account_id": account, "history_base": base}});
        format!("{meta}\n")
    };
    let older = meta("made-up-team", Value::Null);
    w.file(&format!("{dir}s.jsonl"), &older);
    let base = json!({"thread_id": "s", "end_byte_offset": older.len()});
    w.file(&format!("{dir}s_new.jsonl"), &meta("made-up-own", base));
    let queued = json!({"transcript": w.at(&format!("{dir}s_new.jsonl")), "coding_agent": "codex"});
    w.file("home/.monot/extract/s.json", &queued.to_string());
    w.file(
        "home/.codex/auth.json",
        r#"{"tokens": {"account_id": "made-up-own"}}"#,
    );
    let (lines, _) = w.run();
    assert_eq!(
        line(&lines, "sessions"),
        "ok   sessions history searches the sessions of Codex"
    );
}

#[test]
fn a_codex_that_gives_no_answer_skips_hooks_and_login_and_exits_0() {
    let _guard = lock();
    let w = World::codex("silent");
    let want = |w: &World| {
        let (lines, code) = w.run();
        let silent = "codex app-server did not answer. Run monot doctor in your own terminal, not through a coding agent";
        assert_eq!(
            line(&lines, "plugin"),
            "ok   plugin   monot@monot is installed in Codex"
        );
        assert_eq!(line(&lines, "hooks"), format!("skip hooks    {silent}"));
        assert_eq!(line(&lines, "login"), format!("skip login    {silent}"));
        assert_eq!(code, 0, "{lines:?}");
    };
    program(&w.root.join("codex-bin/codex"), "#!/bin/sh\nexit 1\n");
    want(&w);
    program(
        &w.root.join("codex-bin/codex"),
        "#!/bin/sh\nexec sleep 60\n",
    );
    let started = Instant::now();
    want(&w);
    let waited = started.elapsed().as_secs();
    assert!((10..30).contains(&waited), "waited {waited} s");
}

#[test]
fn without_a_codex_program_the_plugin_line_comes_from_the_disk() {
    let _guard = lock();
    let mut w = World::codex("no-program");
    w.path.clear();
    w.file(
        "home/.monot/codex-path",
        &format!("{}\n", w.at("gone/codex")),
    );
    let (lines, code) = w.run();
    let why = "codex is not on PATH, and no Codex session has told Monot where it is. Open a session in Codex, approve Monot's hooks there, then run monot doctor again";
    assert_eq!(
        line(&lines, "plugin"),
        "ok   plugin   monot@monot is installed in Codex"
    );
    assert_eq!(line(&lines, "hooks"), format!("skip hooks    {why}"));
    assert_eq!(line(&lines, "login"), format!("skip login    {why}"));
    assert_eq!(code, 0, "{lines:?}");
}

#[test]
fn with_both_coding_agents_claude_code_comes_first_and_path_must_find_monot() {
    let _guard = lock();
    let mut w = World::codex("both");
    w.install_in_claude_code();
    w.claude_on_path(env!("CARGO_PKG_VERSION"));
    w.link_monot("bin");
    w.path.push("bin");
    let (lines, code) = w.run();
    let names: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.split_whitespace().nth(1))
        .collect();
    assert_eq!(
        names,
        [
            "binary", "plugin", "plugin", "hooks", "settings", "login", "login", "sessions", "repo", "github", "team"
        ]
    );
    assert!(lines[1].ends_with("in Claude Code"), "{lines:?}");
    assert!(lines[2].ends_with("in Codex 0.174.0"), "{lines:?}");
    assert_eq!(lines[5], "ok   login    claude is logged in with claude.ai");
    assert_eq!(lines[6], "ok   login    codex is logged in with ChatGPT");
    assert_eq!(
        lines[7],
        "ok   sessions history searches the sessions of Claude Code and Codex"
    );
    assert_eq!(code, 0, "{lines:?}");

    w.file("home/.monot/extract.toml", "pick = true\n");
    let (lines, _) = w.run();
    assert_eq!(
        line(&lines, "settings"),
        "ok   settings model claude-sonnet-5-5 and gpt-6-luna, extraction on, picks on"
    );
    w.file(
        "home/.monot/extract.toml",
        "codex_model = \"gpt-made-up\"\n",
    );
    let (lines, _) = w.run();
    assert_eq!(
        line(&lines, "settings"),
        "ok   settings model claude-sonnet-5-5 and gpt-made-up, extraction on, picks off"
    );

    w.path.retain(|d| *d != "bin");
    let (lines, code) = w.run();
    assert!(
        line(&lines, "binary").starts_with("fail binary   monot is not on PATH"),
        "{lines:?}"
    );
    assert_eq!(code, 1);
}

#[test]
fn a_claude_code_user_without_monot_in_codex_gets_seven_lines_and_no_codex_is_started() {
    let _guard = lock();
    let mut w = World::new("claude-only");
    w.install_in_claude_code();
    w.claude_on_path(env!("CARGO_PKG_VERSION"));
    w.codex_on_path("codex-bin");
    w.link_monot("bin");
    w.path.push("bin");
    let seven = |w: &World| {
        let (lines, code) = w.run();
        assert_eq!(lines.len(), 7, "{lines:?}");
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("odex ") || l.ends_with("Codex")),
            "{lines:?}"
        );
        assert_eq!(code, 0, "{lines:?}");
        assert!(
            !w.root.join("codex-started").exists(),
            "doctor started codex"
        );
    };
    seven(&w);
    assert!(!w.root.join("home/.codex").exists(), "doctor made ~/.codex");
    fs::create_dir_all(w.root.join("home/.codex")).unwrap();
    seven(&w);
}

#[test]
fn monot_in_neither_with_claude_on_path_is_told_to_install_it_in_claude_code() {
    let _guard = lock();
    let mut w = World::new("neither-claude");
    w.claude_on_path("");
    w.link_monot("bin");
    w.path.push("bin");
    fs::create_dir_all(w.root.join("home/.codex")).unwrap();
    let (lines, code) = w.run();
    assert_eq!(lines.len(), 7, "{lines:?}");
    assert_eq!(
        line(&lines, "plugin"),
        "fail plugin   monot@monot is not installed. Run: claude plugin marketplace add rajnandan1/monot && claude plugin install monot@monot"
    );
    assert_eq!(code, 1);
}

#[test]
fn monot_in_neither_without_claude_gets_one_plugin_line_that_names_no_install_command() {
    let _guard = lock();
    let mut w = World::new("neither");
    w.link_monot("home/.local/bin");
    let none = "fail plugin   Monot is in no coding agent. To add it to Claude Code, Codex or OpenCode, follow https://monot.dev/docs/install.html";
    let want = |w: &World| {
        let (lines, code) = w.run();
        let names: Vec<&str> = lines
            .iter()
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect();
        assert_eq!(names, ["binary", "plugin", "settings", "repo", "github", "team"], "{lines:?}");
        assert!(lines[0].starts_with("ok "), "{lines:?}");
        assert_eq!(lines[1], none);
        assert_eq!(code, 1);
        assert!(
            !w.root.join("codex-started").exists(),
            "doctor started codex"
        );
    };
    fs::create_dir_all(w.root.join("home/.codex")).unwrap();
    want(&w);
    fs::remove_dir(w.root.join("home/.codex")).unwrap();
    w.codex_on_path("codex-bin");
    want(&w);
    assert!(!w.root.join("home/.codex").exists(), "doctor made ~/.codex");
}

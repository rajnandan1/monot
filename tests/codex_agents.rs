mod clean_env;

use clean_env::CleanEnv;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

// macOS sets close-on-exec on a new pipe in a second step, so a parallel test's spawn can inherit it.
static SPAWN: Mutex<()> = Mutex::new(());

const APP: &str = "github.com/someone/app";
const GOAL: &str = "Build the walrus export for ABC-12, please do it step by step";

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

/// A repo on `feat/x` with a hand-made `.git`, a user home and a Codex home, all under one throwaway folder.
struct World {
    root: PathBuf,
    home: PathBuf,
    folder: PathBuf,
    env: Vec<(&'static str, PathBuf)>,
}

impl World {
    fn new(name: &str) -> World {
        let root = scratch().join(format!("monot-codex-agents-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let (folder, home) = (root.join("w"), root.join("home"));
        fs::create_dir_all(folder.join(".git/refs/heads/feat")).unwrap();
        fs::create_dir_all(folder.join(".git/objects")).unwrap();
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        fs::write(folder.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        fs::create_dir_all(home.join(".monot")).unwrap();
        fs::write(
            home.join(".monot/extract.toml"),
            "extract = false\npick = false\n",
        )
        .unwrap();
        // No test may reach a real model: both programs that Monot could call fail at once.
        fs::create_dir_all(root.join("bin")).unwrap();
        for program in ["claude", "codex"] {
            let path = root.join("bin").join(program);
            fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let env = vec![
            ("HOME", home.clone()),
            ("MONOT_HOME", home.join(".monot")),
            ("CODEX_HOME", root.join("codex")),
        ];
        World {
            root,
            home,
            folder,
            env,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_monot"));
        cmd.args(args)
            .clean_env()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .env("MONOT_UPDATE", "0")
            .env("MONOT_POLL", "0")
            .current_dir(&self.folder);
        cmd
    }

    fn run(&self, args: &[&str], input: &Value) -> String {
        let mut cmd = self.command(args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let guard = SPAWN.lock().unwrap();
        let mut child = cmd.spawn().unwrap();
        drop(guard);
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes());
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        String::from_utf8(out.stdout).unwrap()
    }

    fn record_path(&self) -> PathBuf {
        self.home
            .join(".monot/repos")
            .join(APP)
            .join("handoffs/feat--x.md")
    }

    fn record(&self) -> String {
        fs::read_to_string(self.record_path()).unwrap_or_default()
    }

    fn log(&self) -> Vec<Value> {
        fs::read_to_string(self.home.join(".monot/log/monot.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The `how` of every record push to the session, oldest first.
    fn pushes(&self, s: &Sess) -> Vec<String> {
        self.log()
            .iter()
            .filter(|l| l["event"] == "pushed" && l["session"] == s.sid.as_str())
            .map(|l| l["how"].as_str().unwrap().to_string())
            .collect()
    }

    fn start(&self, s: &Sess, source: &str) {
        let mut args = vec!["handoff"];
        args.extend(s.codex.then_some("--codex"));
        self.run(
            &args,
            &s.input(
                self,
                json!({"hook_event_name": "SessionStart", "source": source}),
            ),
        );
    }

    fn session(&self, sid: &str, codex: bool) -> Sess {
        let path = if codex {
            self.root
                .join("codex/sessions/2026/01/05")
                .join(format!("rollout-2026-01-05T10-00-00-{sid}.jsonl"))
        } else {
            self.home
                .join(".claude-transcripts")
                .join(format!("{sid}.jsonl"))
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let s = Sess {
            sid: sid.into(),
            codex,
            path,
            n: 0,
            ask: String::new(),
        };
        if codex {
            s.append(&json!({"timestamp": "2026-01-05T10:00:00.000Z", "type": "session_meta", "payload": {
                "id": sid, "source": "cli", "originator": "codex-tui", "cli_version": "0.180.0", "model_provider": "openai",
                "cwd": self.folder, "history_mode": "paginated", "git": {"branch": "feat/x"}}}));
        } else {
            fs::write(&s.path, "").unwrap();
        }
        self.start(&s, "startup");
        s
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// One session of Claude Code or of Codex.
struct Sess {
    sid: String,
    codex: bool,
    path: PathBuf,
    n: usize,
    ask: String,
}

impl Sess {
    fn input(&self, w: &World, extra: Value) -> Value {
        let mut input = json!({"session_id": self.sid, "transcript_path": self.path, "cwd": w.folder.join("src")});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        input
    }

    fn append(&self, line: &Value) {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// The prompt hook: what it hands the session, empty when it says nothing.
    fn prompt(&mut self, w: &World, ask: &str) -> String {
        self.n += 1;
        self.ask = ask.into();
        let mut args = vec!["recall"];
        args.extend(self.codex.then_some("--codex"));
        let turn = format!("turn-{}", self.n);
        let out = w.run(
            &args,
            &self.input(
                w,
                json!({"hook_event_name": "UserPromptSubmit", "prompt": ask,
            "prompt_id": turn, "turn_id": turn}),
            ),
        );
        serde_json::from_str::<Value>(&out)
            .map(|v| {
                v["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .unwrap_or_default()
    }

    /// The answer to the last prompt: the transcript lines, then the Stop's writer in the foreground.
    fn answer(&mut self, w: &World, answer: &str) {
        let (ask, id) = (&self.ask, format!("turn-{}", self.n));
        if self.codex {
            let line = |payload: Value| json!({"timestamp": "2026-01-05T10:00:01.000Z", "type": "event_msg", "payload": payload});
            self.append(&line(json!({"type": "task_started", "turn_id": id})));
            for item in [
                json!({"type": "UserMessage", "content": [{"type": "text", "text": ask}]}),
                json!({"type": "AgentMessage", "content": [{"type": "Text", "text": answer}]}),
            ] {
                self.append(&line(
                    json!({"type": "item_completed", "turn_id": id, "item": item}),
                ));
            }
        } else {
            self.append(&json!({"type": "user", "uuid": format!("{id}u"), "message": {"role": "user", "content": ask}}));
            self.append(&json!({"type": "assistant", "uuid": format!("{id}a"), "message": {"id": id, "role": "assistant",
                "content": [{"type": "text", "text": answer}]}}));
        }
        let mut job = self.input(w, json!({"hook_event_name": "Stop", "stop_hook_active": false,
            "last_assistant_message": answer, "transcript_len": fs::metadata(&self.path).unwrap().len()}));
        if self.codex {
            job["coding_agent"] = json!("codex");
        }
        w.run(&["capture", "--job"], &job);
    }

    fn turn(&mut self, w: &World, ask: &str, answer: &str) -> String {
        let out = self.prompt(w, ask);
        self.answer(w, answer);
        out
    }
}

/// Who the first line of a push names: `an earlier`, `a Codex` or `a Claude Code`; empty when nothing is pushed.
fn by(out: &str) -> &str {
    out.strip_prefix("Handoff record for branch feat/x, last written ")
        .and_then(|r| r.split_once(" by ")?.1.split_once(" session on this task"))
        .map_or("", |(who, _)| who)
}

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "aaaaaaaa-0000-4000-8000-000000000002";
const C: &str = "01a1c000-0000-7000-8000-000000000001";
const D: &str = "01a1c000-0000-7000-8000-000000000002";
const E: &str = "01a1c000-0000-7000-8000-000000000003";

/// A record of another branch that the ticket ABC-99 names.
fn other_ticket(w: &World) {
    let path = w.record_path().with_file_name("feat--abc-99.md");
    fs::write(
        path,
        format!(
            "---\nrepo: {APP}\nbranch: feat/abc-99\nfolder: /w\naliases: ABC-99\nwriters: s\n\
        updated_at: {0}\nanswered_at: {0}\n---\n## Last answer\nThe other task.\n",
            now()
        ),
    )
    .unwrap();
}

/// A time that is inside the record's 7 days.
fn now() -> String {
    let out = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%S.000Z"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn a_prompt_that_names_another_ticket_gets_that_record_first_and_the_return_next() {
    for resume in [false, true] {
        let w = World::new(&format!("ticket-first-{resume}"));
        let mut a = w.session(A, false);
        a.turn(&w, GOAL, "Step 1 done.");
        w.session(C, true)
            .turn(&w, "go on with ABC-12", "Step 2 done.");
        other_ticket(&w);
        if resume {
            w.start(&a, "resume");
        }
        let first = a.turn(&w, "what is the state of ABC-99?", "Read it.");
        assert!(
            first.starts_with("Handoff record for branch feat/abc-99,"),
            "{first}"
        );
        // The turn above made its own answer the last one, so Codex answers again.
        w.session(D, true)
            .turn(&w, "go on with ABC-12", "Step 3 done.");
        assert_eq!(by(&a.prompt(&w, "what is next?")), "a Codex");
        assert_eq!(w.pushes(&a), ["alias", "return"]);
    }
}

#[test]
fn the_return_waits_for_the_next_prompt_behind_another_ticket() {
    let w = World::new("return-waits");
    let mut a = w.session(A, false);
    a.turn(&w, GOAL, "Step 1 done.");
    w.session(C, true)
        .turn(&w, "go on with ABC-12", "Step 2 done.");
    other_ticket(&w);
    assert!(
        a.prompt(&w, "what is the state of ABC-99?")
            .contains("feat/abc-99")
    );
    assert_eq!(by(&a.prompt(&w, "and here, what is next?")), "a Codex");
    assert_eq!(w.pushes(&a), ["alias", "return"]);
}

#[test]
fn a_resumed_or_forked_session_gets_the_other_programs_answer() {
    for (source, codex) in [("resume", false), ("resume", true), ("fork", true)] {
        let w = World::new(&format!("{source}-{codex}"));
        let (first, other) = if codex { (C, A) } else { (A, C) };
        // The session that comes back never had the record.
        let mut back = w.session(first, codex);
        let mut them = w.session(other, !codex);
        them.turn(&w, GOAL, "Step 1 done.");
        w.start(&back, source);
        let who = if codex { "a Claude Code" } else { "a Codex" };
        assert_eq!(
            by(&back.prompt(&w, "what is next?")),
            who,
            "{source} {codex}"
        );
        assert_eq!(w.pushes(&back), ["return"]);
    }
}

#[test]
fn a_resumed_session_of_the_same_program_gets_nothing_as_before() {
    for codex in [false, true] {
        let w = World::new(&format!("same-resume-{codex}"));
        let (first, second) = if codex { (C, D) } else { (A, B) };
        let mut a = w.session(first, codex);
        w.session(second, codex).turn(&w, GOAL, "Step 1 done.");
        w.start(&a, "resume");
        assert_eq!(a.prompt(&w, "what is next on ABC-12?"), "");
    }
}

#[test]
fn a_record_idle_for_7_days_does_not_return() {
    let w = World::new("idle");
    let mut a = w.session(A, false);
    a.turn(&w, GOAL, "Step 1 done.");
    w.session(C, true)
        .turn(&w, "go on with ABC-12", "Step 2 done.");
    let text = w.record();
    let updated = text
        .lines()
        .find(|l| l.starts_with("updated_at: "))
        .unwrap();
    fs::write(
        w.record_path(),
        text.replace(updated, "updated_at: 2026-01-01T00:00:00.000Z"),
    )
    .unwrap();
    assert_eq!(a.prompt(&w, "what is next?"), "");
}

#[test]
fn two_sessions_of_one_program_behave_as_before() {
    for codex in [false, true] {
        let w = World::new(&format!("same-{codex}"));
        let (first, second) = if codex { (C, D) } else { (A, B) };
        let mut a = w.session(first, codex);
        a.turn(&w, GOAL, "Step 1 done.");
        let mut b = w.session(second, codex);
        assert_eq!(
            by(&b.turn(&w, "go on with ABC-12", "Step 2 done.")),
            "an earlier"
        );
        b.turn(&w, "and step 3 as well", "Step 3 done.");
        assert_eq!(
            a.turn(&w, "what is next?", "Nothing."),
            "",
            "the first session had the record already"
        );
        assert_eq!(b.prompt(&w, "what is next?"), "");
        assert!(
            !w.record().contains("answered_by") || codex,
            "{}",
            w.record()
        );
        assert_eq!(w.pushes(&a), Vec::<String>::new());
    }
}

#[test]
fn both_open_on_one_branch_the_last_answer_wins_and_each_gets_the_others() {
    let w = World::new("both-open");
    let mut a = w.session(A, false);
    let mut c = w.session(C, true);
    a.turn(&w, GOAL, "Opened PR #41.");
    c.turn(&w, "go on with ABC-12", "Opened PR #42.");
    assert!(
        w.record().contains("prs: #42, #41")
            && w.record().contains("## Last answer\nOpened PR #42.")
    );
    let to_a = a.turn(&w, "what is next?", "Opened PR #43.");
    assert!(
        by(&to_a) == "a Codex" && to_a.contains("Opened PR #42."),
        "{to_a}"
    );
    let to_c = c.turn(&w, "what is next?", "Opened PR #44.");
    assert!(
        by(&to_c) == "a Claude Code" && to_c.contains("Opened PR #43."),
        "{to_c}"
    );
    // 800 tokens at 2.6 characters each, and the header line.
    assert!(to_c.chars().count() < 2600, "{}", to_c.chars().count());
    assert!(w.record().contains("#41") && w.record().contains("#44"));
}

/// Monot's mark in each coding agent's own folders.
fn install(w: &World, claude: bool, codex: bool) {
    if claude {
        let dir = w.home.join(".claude/plugins");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("installed_plugins.json"),
            r#"{"version": 2, "plugins": {"monot@monot": [{}]}}"#,
        )
        .unwrap();
    }
    if codex {
        fs::create_dir_all(w.root.join("codex/plugins/cache/monot/monot/local")).unwrap();
    }
}

#[test]
fn claude_codes_memory_files_reach_a_codex_session_only_when_monot_is_in_claude_code_too() {
    for claude in [true, false] {
        let w = World::new(&format!("builtin-{claude}"));
        install(&w, claude, true);
        let slug: String = w
            .folder
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let memory = w.home.join(".claude/projects").join(&slug).join("memory");
        fs::create_dir_all(&memory).unwrap();
        fs::write(
            memory.join("walrus.md"),
            "---\nname: walrus\ndescription: The ABC-12 exporter keeps empty rows\n\
            metadata:\n  type: project\n---\nThe finance team asked for that.\n",
        )
        .unwrap();
        fs::write(
            memory.join("MEMORY.md"),
            "- the ABC-12 exporter index line\n",
        )
        .unwrap();
        // The gate stays silent in an index of a few memories.
        for f in [
            "otter", "heron", "lynx", "badger", "finch", "gecko", "ibis", "jackal", "koala",
            "lemur", "marmot",
        ] {
            fs::write(
                memory.join(format!("{f}.md")),
                format!("---\nname: {f}\ndescription: The {f} job needs a warm cache\n---\nx\n"),
            )
            .unwrap();
        }
        let ask = "what does the exporter of ABC-12 do with empty rows?";
        let in_codex = w.session(C, true).prompt(&w, ask);
        assert_eq!(
            in_codex.contains(&format!("builtin/{slug}/walrus")),
            claude,
            "{in_codex}"
        );
        assert!(!in_codex.contains("MEMORY"), "{in_codex}");
        let in_claude = w.session(A, false).prompt(&w, ask);
        assert!(
            in_claude.contains(&format!("builtin/{slug}/walrus")),
            "as before: {in_claude}"
        );
    }
}

/// The files that get the suggested line, for a folder that starts with `files`: `->` marks a symlink.
fn apply(
    name: &str,
    claude: bool,
    codex: bool,
    files: &[(&str, &str)],
    config: &str,
) -> Vec<String> {
    let w = World::new(&format!("apply-{name}"));
    install(&w, claude, codex);
    fs::create_dir_all(w.root.join("codex")).unwrap();
    fs::write(w.root.join("codex/config.toml"), config).unwrap();
    for (file, text) in files {
        let path = w.folder.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        match text.strip_prefix("->") {
            Some(target) => std::os::unix::fs::symlink(target, path).unwrap(),
            None => fs::write(path, text).unwrap(),
        }
    }
    let list = w.home.join(".monot/repos").join(APP);
    fs::create_dir_all(&list).unwrap();
    fs::write(
        list.join("claude-md-suggestions.md"),
        "- Run the linter. (s1, 2026-12-01)\n",
    )
    .unwrap();
    w.command(&["suggestions"]).output().unwrap();
    let out = w
        .command(&["suggestions", "--apply", "1"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got: Vec<String> = ["CLAUDE.md", ".claude/CLAUDE.md", "AGENTS.md"]
        .into_iter()
        .filter(|f| {
            let path = w.folder.join(f);
            !path.is_symlink()
                && fs::read_to_string(path).is_ok_and(|t| t.ends_with("- Run the linter.\n"))
        })
        .map(String::from)
        .collect();
    let said: String = got
        .iter()
        .map(|f| format!("Added to {}: Run the linter.\n", w.folder.join(f).display()))
        .collect();
    let mut printed: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    let mut wanted: Vec<&str> = said.lines().collect();
    printed.sort_unstable();
    wanted.sort_unstable();
    assert_eq!(printed, wanted, "{name}");
    assert_eq!(
        fs::read_to_string(list.join("claude-md-suggestions.md")).unwrap(),
        "",
        "{name}"
    );
    got
}

#[test]
fn a_suggested_line_goes_into_the_file_that_each_program_with_monot_reads() {
    const C: &str = "CLAUDE.md";
    const G: &str = "AGENTS.md";
    let folders: [(&str, &[(&str, &str)]); 6] = [
        ("neither", &[]),
        ("agents", &[(G, "# a\n")]),
        ("claude", &[(C, "# c\n")]),
        ("separate", &[(G, "# a\n"), (C, "# c\n")]),
        ("imports", &[(G, "# a\n"), (C, "@AGENTS.md\n")]),
        ("links", &[(G, "# a\n"), (C, "->AGENTS.md")]),
    ];
    // Monot in Claude Code, in Codex; then the files for each folder above.
    let table: [(bool, bool, [&[&str]; 6]); 4] = [
        (false, false, [&[G], &[G], &[C], &[C], &[C], &[G]]),
        (true, false, [&[G], &[G], &[C], &[C], &[C], &[G]]),
        (false, true, [&[G], &[G], &[G], &[G], &[G], &[G]]),
        (true, true, [&[G], &[G], &[C, G], &[C, G], &[G], &[G]]),
    ];
    for (claude, codex, cells) in table {
        for ((folder, files), want) in folders.iter().zip(cells) {
            let name = format!("{folder}-{claude}-{codex}");
            assert_eq!(apply(&name, claude, codex, files, ""), want, "{name}");
        }
    }
}

#[test]
fn codex_reads_claude_md_when_its_settings_name_it_and_no_agents_md_is_there() {
    const SET: &str = "project_doc_fallback_filenames = [\"CLAUDE.md\"]\n";
    let only: &[(&str, &str)] = &[("CLAUDE.md", "# c\n")];
    let both: &[(&str, &str)] = &[("CLAUDE.md", "# c\n"), ("AGENTS.md", "# a\n")];
    for claude in [false, true] {
        assert_eq!(
            apply(&format!("fallback-{claude}"), claude, true, only, SET),
            ["CLAUDE.md"]
        );
    }
    assert_eq!(
        apply("fallback-agents", false, true, both, SET),
        ["AGENTS.md"]
    );
    assert_eq!(
        apply("fallback-comment", false, true, only, &format!("# {SET}")),
        ["AGENTS.md"]
    );
}

#[test]
fn dot_claude_counts_as_claude_md_when_the_folder_has_no_other() {
    let dot: &[(&str, &str)] = &[(".claude/CLAUDE.md", "# c\n")];
    let with_agents: &[(&str, &str)] = &[(".claude/CLAUDE.md", "# c\n"), ("AGENTS.md", "# a\n")];
    let imports: &[(&str, &str)] = &[
        (".claude/CLAUDE.md", "@../AGENTS.md\n"),
        ("AGENTS.md", "# a\n"),
    ];
    assert_eq!(
        apply("dot-both", true, true, dot, ""),
        [".claude/CLAUDE.md", "AGENTS.md"]
    );
    assert_eq!(
        apply("dot-both-agents", true, true, with_agents, ""),
        [".claude/CLAUDE.md", "AGENTS.md"]
    );
    assert_eq!(
        apply("dot-codex", false, true, with_agents, ""),
        ["AGENTS.md"]
    );
    assert_eq!(apply("dot-imports", true, true, imports, ""), ["AGENTS.md"]);
    // Claude Code alone keeps the files of the release before Codex.
    assert_eq!(apply("dot-claude", true, false, dot, ""), ["CLAUDE.md"]);
    assert_eq!(
        apply("dot-claude-agents", true, false, with_agents, ""),
        ["CLAUDE.md"]
    );
}

#[test]
fn apply_never_replaces_an_agents_md_that_it_cannot_read() {
    let w = World::new("unreadable");
    install(&w, true, true);
    fs::write(w.folder.join("CLAUDE.md"), "# c\n").unwrap();
    fs::write(w.folder.join("AGENTS.md"), [0xff, 0xfe]).unwrap();
    let list = w.home.join(".monot/repos").join(APP);
    fs::create_dir_all(&list).unwrap();
    fs::write(
        list.join("claude-md-suggestions.md"),
        "- Run the linter. (s1, 2026-12-01)\n",
    )
    .unwrap();
    w.command(&["suggestions"]).output().unwrap();
    let out = w
        .command(&["suggestions", "--apply", "1"])
        .output()
        .unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("AGENTS.md: "));
    assert_eq!(fs::read(w.folder.join("AGENTS.md")).unwrap(), [0xff, 0xfe]);
    assert_eq!(
        fs::read_to_string(w.folder.join("CLAUDE.md")).unwrap(),
        "# c\n",
        "nothing is half applied"
    );
}

#[test]
fn codex_gets_the_typed_rules_of_a_repo_first() {
    let w = World::new("rule-order");
    let repo = w.home.join(".monot/repos").join(APP);
    fs::create_dir_all(&repo).unwrap();
    for (name, day, by) in [("from-a-brief", 9, "by: brief\n"), ("typed", 1, "by: you\n"), ("old", 5, "")] {
        fs::write(
            repo.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: Rule {name}\nmetadata:\n  type: preference\nsource: s 2026-01-0{day}T00:00:00.000Z\n{by}---\n\nRule {name}.\n"),
        )
        .unwrap();
    }
    let s = w.session(C, true);
    let out = w.run(&["habits", "--codex"], &s.input(&w, json!({"source": "startup"})));
    let out: Value = serde_json::from_str(&out).unwrap();
    let list = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    let at = |name: &str| list.find(&format!("- {APP}/{name}: ")).unwrap_or_else(|| panic!("{name}: {list}"));
    assert!(at("typed") < at("old") && at("old") < at("from-a-brief"), "{list}");
    assert!(list.contains("When two lines of this repo disagree, follow the earlier one."), "{list}");
    assert!(list.contains("mcp__monot__recall") && !list.contains("Claude"), "{list}");
}

/// Codex names a file only inside a shell command or an apply_patch.
#[test]
fn codex_gets_a_left_out_rule_from_a_shell_command_and_from_a_patch() {
    let w = World::new("rule-midwork");
    let repo = w.home.join(".monot/repos").join(APP);
    fs::create_dir_all(&repo).unwrap();
    let rule = |name: &str, month: u32, day: u32, when: &str, description: &str| {
        let head = format!("---\nname: {name}\ndescription: {description}\nmetadata:\n  type: preference\nsource: s 2026-{month:02}-{day:02}T00:00:00.000Z\nby: you\n{when}---\n\n{description}\n");
        fs::write(repo.join(format!("{name}.md")), head).unwrap();
    };
    for i in 0..80 {
        rule(&format!("filler-{i:02}"), 5, 1 + i % 28, "", &format!("Habit filler {i:02} for this repo, written out in full so that the list grows past the hook cap"));
    }
    for (name, when) in [("shell", "when: file:web/**\n"), ("patched", "when: file:db/**\n"), ("moved", "when: file:api/**\n")] {
        rule(name, 1, 1, when, &format!("Rule {name}"));
    }
    let s = w.session(C, true);
    w.run(&["habits", "--codex"], &s.input(&w, json!({"source": "startup"})));
    let call = |tool: &str, command: &str| {
        let extra = json!({"hook_event_name": "PostToolUse", "turn_id": "turn-1", "tool_name": tool, "tool_input": {"command": command}});
        w.run(&["deliver", "--codex"], &s.input(&w, extra))
    };
    let text = |out: String| {
        let out: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string()
    };
    assert!(text(call("Bash", "sed -n 1,5p ../web/a.js")).contains(&format!("({APP}/shell)")));
    let patch = "*** Begin Patch\n*** Update File: db/schema.sql\n*** Move to: api/schema.sql\n@@\n-a\n+b\n*** End Patch";
    let both = text(call("apply_patch", patch));
    assert!(both.contains(&format!("({APP}/patched)")) && both.contains(&format!("({APP}/moved)")), "{both}");

    // A subagent never saw the start list, so it gets also a rule that is there. Its hook names the main session.
    rule("listed", 6, 1, "when: file:web/**\n", "Rule listed");
    let main = w.session("00000000-0000-7000-8000-00000000000e", true);
    w.run(&["habits", "--codex"], &main.input(&w, json!({"source": "startup"})));
    let sub = w.session("00000000-0000-7000-8000-00000000000f", true);
    let first = fs::read_to_string(&sub.path).unwrap();
    fs::write(&sub.path, first.replace("\"source\":\"cli\"", "\"source\":{\"subagent\":{\"thread_spawn\":{}}}")).unwrap();
    let read = |agent: Value| {
        let extra = json!({"session_id": main.sid, "agent_id": agent, "hook_event_name": "PostToolUse", "turn_id": "turn-1", "tool_name": "Bash", "tool_input": {"command": "cat ../web/a.js"}});
        w.run(&["deliver", "--codex"], &sub.input(&w, extra))
    };
    let given = text(read(json!(sub.sid)));
    assert!(given.contains(&format!("({APP}/shell)")) && given.contains(&format!("({APP}/listed)")), "{given}");
    assert_eq!(read(json!(sub.sid)), "", "each rule comes once to each subagent");
    assert_eq!(read(Value::Null), "", "a review or other work of Codex itself");

    // A fork starts without its own start list, so it takes the rule file of its parent.
    let fork = w.session(D, true);
    assert!(!w.home.join(".monot/sessions").join(format!("{D}.rules")).exists());
    let meta = fs::read_to_string(&fork.path).unwrap();
    fs::write(&fork.path, meta.replace("\"source\":\"cli\"", &format!("\"forked_from_id\":\"{C}\",\"source\":\"cli\""))).unwrap();
    w.run(&["habits", "--codex"], &fork.input(&w, json!({"hook_event_name": "SessionStart", "source": "fork"})));
    let extra = json!({"hook_event_name": "PostToolUse", "turn_id": "turn-1", "tool_name": "Bash", "tool_input": {"command": "cat ../web/a.js"}});
    assert!(text(w.run(&["deliver", "--codex"], &fork.input(&w, extra))).contains(&format!("({APP}/shell)")));
}

#[test]
fn codex_gets_a_grep_match_from_a_search_of_past_sessions() {
    let w = World::new("grep-match");
    let repo = w.home.join(".monot/repos").join(APP);
    fs::create_dir_all(&repo).unwrap();
    let memory = |name: &str, text: &str| {
        let head = format!("---\nname: {name}\ndescription: {text}\nmetadata:\n  type: decision\nsource: s 2026-01-02T00:00:00.000Z\n---\n\n{text}\n");
        fs::write(repo.join(format!("{name}.md")), head).unwrap();
    };
    for i in 0..40 {
        memory(&format!("filler-{i}"), &format!("Module {i} keeps its own queue and cache."));
    }
    memory("walrus-write", "The walrus.write permission stays off for every role.");
    let s = w.session(C, true);
    let call = |tool: &str, command: &str| {
        let extra = json!({"hook_event_name": "PostToolUse", "turn_id": "turn-1", "tool_name": tool, "tool_input": {"command": command}});
        w.run(&["deliver", "--codex"], &s.input(&w, extra))
    };
    let own = format!("rg walrus.write ~/.codex/sessions/2026/01/05/rollout-2026-01-05T10-00-00-{C}.jsonl");
    assert_eq!(call("Bash", &own), "", "the session's own transcript");
    let patch = "*** Begin Patch\n*** Update File: find.sh\n@@\n rg walrus.write ~/.codex/sessions\n+exit 0\n*** End Patch";
    assert_eq!(call("apply_patch", patch), "", "a patch runs no search");
    let out = call("Bash", &format!("rg walrus.write {}", w.home.with_file_name("codex").join("sessions").display()));
    assert!(out.contains(&format!("{APP}/walrus-write: ")) && out.contains("mcp__monot__recall"), "{out}");
}

#[test]
fn a_home_without_claude_runs_every_hook_and_creates_nothing_there() {
    let w = World::new("solo");
    install(&w, false, true);
    let mut a = w.session(C, true);
    a.turn(&w, GOAL, "Step 1 done.");
    let mut b = w.session(D, true);
    assert_eq!(
        by(&b.turn(&w, "go on with ABC-12", "Step 2 done.")),
        "an earlier"
    );
    for hook in ["habits", "deliver", "extract"] {
        w.run(&[hook, "--codex"], &b.input(&w, json!({"tool_name": "shell", "prompt_id": "turn-1", "turn_id": "turn-1", "reason": "other"})));
    }
    fs::write(
        w.home
            .join(".monot/repos")
            .join(APP)
            .join("claude-md-suggestions.md"),
        "- Run the linter. (s, 2026-12-01)\n",
    )
    .unwrap();
    w.command(&["suggestions"]).output().unwrap();
    assert!(
        w.command(&["suggestions", "--apply", "1"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(w.folder.join("AGENTS.md").is_file() && !w.folder.join("CLAUDE.md").exists());
    let errors: Vec<Value> = w
        .log()
        .into_iter()
        .filter(|l| l["event"] == "error")
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(!w.home.join(".claude").exists());
}

#[test]
fn a_branch_goes_from_claude_code_to_codex_and_back_to_the_same_open_session() {
    let w = World::new("there-and-back");
    let mut a = w.session(A, false);
    assert_eq!(a.turn(&w, GOAL, "Step 1 done."), "");
    assert!(!w.record().contains("answered_by"), "{}", w.record());

    let mut c = w.session(C, true);
    assert_eq!(
        by(&c.turn(&w, "go on with ABC-12", "Step 2 done, code QZ7.")),
        "a Claude Code"
    );
    assert!(
        w.record().contains("\nanswered_by: codex\n---\n"),
        "{}",
        w.record()
    );

    let back = a.prompt(&w, "what is next?");
    assert!(by(&back) == "a Codex" && back.contains("QZ7"), "{back}");
    assert_eq!(
        a.prompt(&w, "what is next, typed again"),
        "",
        "an interrupted prompt does not bring it twice"
    );
    a.answer(&w, "Linter is clean.");
    assert!(!w.record().contains("answered_by"), "{}", w.record());
    assert_eq!(
        a.turn(&w, "run the linter once more", "Still clean."),
        "",
        "nobody else answered"
    );

    let again = c.prompt(&w, "what did we change since?");
    assert!(
        by(&again) == "a Claude Code" && again.contains("Still clean."),
        "{again}"
    );
    assert_eq!(w.pushes(&a), ["return"]);
    assert_eq!(w.pushes(&c), ["alias", "return"]);
}

#[test]
fn a_task_name_is_read_below_the_context_of_codex_desktop() {
    let w = World::new("wrapped-name");
    w.session(C, true).turn(&w, &desktop("src/accounts.py", "Nightly sync. Skip guests."), "Skipped.");
    assert!(w.record().contains("## Goal\nNightly sync. Skip guests.\n"), "{}", w.record());
    let ctx = w.session(D, true).prompt(&w, &desktop("src/accounts.py", "Resume nightly sync."));
    assert!(ctx.contains("## Last answer\nSkipped."), "{ctx}");
}

/// A Codex Desktop prompt: the IDE context with one open tab for each word of `tabs`, then what the person typed.
fn desktop(tabs: &str, typed: &str) -> String {
    let tabs: String = tabs.split(' ').map(|t| format!("- {t}: {t}\n")).collect();
    format!("# Context from my IDE setup:\n\n## Open tabs:\n{tabs}\n## My request for Codex:\n{typed}\n")
}

#[test]
fn a_long_context_of_codex_desktop_hides_neither_the_task_name_nor_a_correction() {
    let w = World::new("wrapped-long");
    // Longer than the 400 characters that Last ask keeps.
    let tabs = ["src/accounts.py"; 20].join(" ");
    let goal = "Nightly sync: import the new accounts at midnight.";
    w.session(C, true).turn(&w, &desktop(&tabs, goal), "Scheduled.");
    let mut d = w.session(D, true);
    let ctx = d.prompt(&w, &desktop(&tabs, "Resume nightly sync."));
    assert!(ctx.contains(&format!("## Goal\n{goal}\n")) && ctx.contains("## Last answer\nScheduled."), "{ctx}");
    let change = "Change nightly sync to noon.";
    d.turn(&w, &desktop(&tabs, change), "Done.");
    let ctx = w.session(E, true).prompt(&w, &desktop(&tabs, "Resume nightly sync."));
    assert!(ctx.contains(&format!("## Last ask\n{change}\n## Last answer\nDone.")), "{ctx}");
}

#[test]
fn an_open_tab_with_a_name_like_a_ticket_does_not_keep_a_side_question_as_the_goal() {
    let w = World::new("wrapped-ticket");
    let mut c = w.session(C, true);
    c.turn(&w, &desktop("docs/DOC-42.md", "Is the cleanup setting still on in the settings file?"), "Yes.");
    let goal = "Nightly sync. Import the new accounts at midnight.";
    c.turn(&w, &desktop("docs/DOC-42.md", goal), "Scheduled.");
    let ctx = w.session(D, true).prompt(&w, "Resume nightly sync.");
    assert!(ctx.contains(&format!("## Goal\n{goal}\n")) && ctx.contains("## Last answer\nScheduled."), "{ctx}");
}

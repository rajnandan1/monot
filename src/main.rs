mod cli;
mod codex;
mod dashboard;
mod doctor;
mod extract;
mod git;
mod github;
mod grep;
mod history;
mod index;
mod mcp;
mod opencode;
mod pick;
mod record;
mod rules;
mod scan;
mod stats;
mod turn;
mod update;
mod why;

use record::Record;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const INSTALL: &str =
    "curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh";
/// A prompt this long is pasted material: in the replay it named the branch's record in 1 right and 5 wrong pushes (issue 9).
const PASTED_CHARS: usize = 2000;

/// The lines that take `--codex` at the end: the six hooks and the MCP server of the Codex plugin, the Codex worker,
/// and an import that the user types.
const CODEX_LINES: [&[&str]; 9] = [
    &["handoff"],
    &["habits"],
    &["recall"],
    &["deliver"],
    &["capture"],
    &["extract"],
    &["mcp"],
    &["extract", "--job"],
    &["import"],
];

/// How a process knows that it serves a Codex session: `--codex` on its line, or `coding_agent` in a job's input.
#[derive(PartialEq)]
enum Codex {
    Hook,
    Job,
}

static CODEX: OnceLock<Codex> = OnceLock::new();

pub(crate) fn codex() -> bool {
    CODEX.get().is_some()
}

/// The lines that take `--opencode` at the end. The OpenCode plugin runs every one but the import that the user types.
/// Its jobs make their model calls through the plugin, so the plugin runs them too.
const OPENCODE_LINES: [&[&str]; 11] = [
    &["recall"],
    &["handoff"],
    &["deliver"],
    &["capture"],
    &["extract"],
    &["off"],
    &["mcp"],
    &["extract", "--job"],
    &["pick", "--job"],
    &["import", "--job"],
    &["import"],
];

/// Set in a process that serves an OpenCode session: by `--opencode` on its line, or `coding_agent` in a job's input.
static OPENCODE: OnceLock<()> = OnceLock::new();

pub(crate) fn opencode() -> bool {
    OPENCODE.get().is_some()
}

pub(crate) fn claude_code() -> bool {
    !codex() && !opencode()
}

/// One of Monot's own fixed texts in the words of the session's coding agent. Never a memory, a record or a transcript.
pub(crate) fn said(text: &str) -> String {
    // OpenCode's models reach an MCP tool from the code that they give to its `execute` tool.
    let (tool, name) = match (codex(), opencode()) {
        (true, _) => ("mcp__monot__", "Codex"),
        (_, true) => ("tools.monot.", "OpenCode"),
        _ => return text.to_string(),
    };
    text.replace("mcp__plugin_monot_monot__", tool)
        .replace("Claude Code", name)
        .replace("Claude", name)
        .replace("CLAUDE.md", "AGENTS.md")
}

/// Every path exits 0: exit 2 on UserPromptSubmit would erase the user's prompt (ticket 18).
fn main() {
    let started = now_ms();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let _ = std::panic::catch_unwind(|| run(&args, started));
    std::process::exit(0);
}

fn run(args: &[String], started: u128) {
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Some((&"--codex", line)) = args.split_last()
        && CODEX_LINES.contains(&line)
    {
        let _ = CODEX.set(if line.ends_with(&["--job"]) {
            Codex::Job
        } else {
            Codex::Hook
        });
        args.pop();
    }
    if let Some((&"--opencode", line)) = args.split_last()
        && OPENCODE_LINES.contains(&line)
    {
        let _ = OPENCODE.set(());
        args.pop();
    }
    if args == ["version"] {
        println!("{}", update::version());
        return;
    }
    if args == ["mcp"] {
        if let Err(e) = mcp::serve() {
            log(json!({"event": "error", "cmd": "mcp", "error": e.to_string()}));
        }
        return;
    }
    if let Some(result) = user_command(&args) {
        match result {
            Ok(text) => print!("{text}"),
            Err(e) => {
                eprintln!("monot: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    // A hook has 5 s, so all of its waits for the index end together after 4 s. A job has no timeout.
    if !args.contains(&"--job") {
        let _ = index::WAITS_END.set(Instant::now() + Duration::from_secs(4));
    }
    if CODEX.get() == Some(&Codex::Hook) {
        return codex_hook(&args, started);
    }
    if opencode() && !args.contains(&"--job") {
        if let Err(e) = opencode_hook(&args, started) {
            log(json!({"event": "error", "cmd": args.join(" "), "error": e.to_string()}));
        }
        // Tells the plugin that this program knows OpenCode, also when there is nothing to say.
        opencode::send(&json!({}));
        return;
    }
    if session_skipped() {
        if args == ["handoff"] && monot_off() {
            leave_out();
        }
        return;
    }
    let result = match args.as_slice() {
        ["handoff"] => handoff().map(|out| emit(&out)),
        ["habits"] => habits(),
        ["recall"] => recall(started),
        ["capture"] => capture_hook(),
        ["capture", "--job"] => capture_job(),
        ["extract"] => extract_hook(),
        ["extract", "--job"] => extract::work(),
        ["pick", "--job"] => pick::job(started),
        ["deliver"] => pick::deliver(started),
        ["update", "--job"] => update::job(),
        ["github", "--job"] => github::job(),
        ["import", "--job"] => extract::import::job(),
        ["stats", "--job"] => stats::job(),
        _ => return,
    };
    if let Err(e) = result {
        log(json!({"event": "error", "cmd": args.join(" "), "error": e.to_string()}));
    }
}

/// Commands the user types: they print their result, and a failure exits 1 with the reason on stderr.
fn user_command(args: &[&str]) -> Option<std::result::Result<String, String>> {
    let cwd = || std::env::current_dir().unwrap_or_default();
    Some(match args {
        ["restore"] | ["restore", "--help" | "-h"] => Ok(cli::RESTORE_HELP.into()),
        ["restore", address] => cli::restore(address, None, &home(), &user_home(), now_secs()),
        ["restore", address, "--to", to] => {
            let done = cli::restore(address, Some(to), &home(), &user_home(), now_secs());
            if done.is_ok() {
                log(json!({"event": "restore", "address": address, "to": to}));
            }
            done
        }
        ["restore", ..] => Err(cli::RESTORE_HELP.into()),
        ["suggestions", "--help" | "-h"] => Ok(cli::SUGGESTIONS_HELP.into()),
        ["suggestions"] => cli::suggestions_in(&cwd(), &home(), None, None),
        ["suggestions", flag @ ("--apply" | "--drop"), n] => {
            cli::suggestions_in(&cwd(), &home(), Some(&user_home()), Some((flag, n)))
        }
        ["suggestions", ..] => Err(cli::SUGGESTIONS_HELP.into()),
        // Only the server of a session can make the model call, so a terminal cannot start this one.
        ["import"] if opencode() || !codex() && opencode::installed(&user_home()) && !codex::installed_in_claude_code(&user_home()) => Ok("To import this repo's old OpenCode sessions, type monot import in an OpenCode session. The import uses the model of that session.\n".into()),
        ["import"] => extract::import::start(json!({"cwd": cwd()})).map(|text| text + "\n").map_err(|e| e.to_string()),
        ["import", "--job"] => return None,
        ["import", "--help" | "-h"] => Ok(extract::import::HELP.into()),
        ["import", ..] => Err(extract::import::HELP.into()),
        ["dashboard"] => dashboard::run(&home(), &cwd()).map(|()| String::new()),
        ["dashboard", "--help" | "-h"] => Ok(dashboard::HELP.into()),
        ["dashboard", ..] => Err(dashboard::HELP.into()),
        ["doctor"] => {
            let env = doctor::Env {
                path: &std::env::var_os("PATH").unwrap_or_default(),
                exe: &std::env::current_exe().unwrap_or_default(),
                home: &home(),
                user_home: &user_home(),
                cwd: &cwd(),
                claude: "claude",
            };
            let (text, passed) = doctor::run(&env);
            print!("{text}");
            if !passed {
                std::process::exit(1);
            }
            Ok(String::new())
        }
        ["doctor", "--help" | "-h"] => Ok(doctor::HELP.into()),
        ["doctor", ..] => Err(doctor::HELP.into()),
        ["stats", "--help" | "-h"] => Ok(stats::HELP.into()),
        ["stats", rest @ ..] if rest != ["--job"] => stats::cli(rest),
        ["why"] => why::cli("5"),
        ["why", "--help" | "-h"] => Ok(why::HELP.into()),
        ["why", n] => why::cli(n),
        ["why", ..] => Err(why::HELP.into()),
        _ => return None,
    })
}

/// Ticket 15: an opted-out, headless or scratchpad session writes nothing anywhere. The last two rules read Claude
/// Code's variables, so they do not apply in Codex and OpenCode.
fn session_skipped() -> bool {
    let var = |k| std::env::var(k).unwrap_or_default();
    let project = var("CLAUDE_PROJECT_DIR");
    monot_off()
        || claude_code()
            && (var("CLAUDE_CODE_ENTRYPOINT") == "sdk-cli"
                || ["/private/tmp/claude-", "/tmp/claude-"]
                    .iter()
                    .any(|p| project.starts_with(p)))
}

fn monot_off() -> bool {
    std::env::var("MONOT").as_deref() == Ok("0")
}

/// A session that the user keeps from Monot stays out of a later `monot import` too, and gives no model call what the user
/// asks from now on. `MONOT=0` never creates the home.
fn leave_out() {
    if !home().is_dir() {
        return;
    }
    let keep = || {
        let input = read_input()?;
        let sid = session_id(&input)?;
        extract::import::leave_out(&sid).and(extract::hide(&sid, &input, true))
    };
    if let Err(e) = keep() {
        log(json!({"event": "error", "cmd": "handoff", "error": e.to_string()}));
    }
}

/// A Codex hook does nothing in a session that the first line of its transcript skips, except that the session start
/// hook always prints one JSON object.
fn codex_hook(args: &[&str], started: u128) {
    if args == ["handoff"] {
        let out = std::panic::catch_unwind(codex_handoff)
            .unwrap_or_else(|panic| Err(format!("panic: {}", panic_text(&panic)).into()))
            .unwrap_or_else(|e| {
                log(json!({"event": "error", "cmd": "handoff", "error": e.to_string()}));
                json!({})
            });
        println!("{out}");
        return;
    }
    let result = codex_skipped(args).and_then(|skipped| match (skipped, args) {
        (true, _) => Ok(()),
        (_, ["habits"]) => habits(),
        (_, ["recall"]) => recall(started),
        (_, ["capture"]) => capture_hook(),
        (_, ["extract"]) => extract_hook(),
        (_, ["deliver"]) => pick::deliver(started),
        _ => Ok(()),
    });
    if let Err(e) = result {
        log(json!({"event": "error", "cmd": args.join(" "), "error": e.to_string()}));
    }
}

fn panic_text(panic: &Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

fn codex_skipped(args: &[&str]) -> Result<bool> {
    if monot_off() {
        return Ok(true);
    }
    let input = read_input()?;
    // A subagent's transcript is skipped, but its hook names the session that it works for, whose rules it gets.
    let subagent = args == ["deliver"] && !input["agent_id"].is_null();
    Ok(!subagent && codex::skip(first_line(&input, true).as_ref()).is_some())
}

/// The first line of the session's transcript. A path whose first line cannot be read writes a log line when `tell`.
fn first_line(input: &Value, tell: bool) -> Option<codex::Meta> {
    let path = input["transcript_path"]
        .as_str()
        .filter(|p| !p.is_empty())?;
    let mut line = vec![];
    let read =
        fs::File::open(path).and_then(|f| std::io::BufReader::new(f).read_until(b'\n', &mut line));
    let meta = read.ok().and_then(|_| codex::meta(&line));
    if meta.is_none() && tell {
        log(
            json!({"event": "skipped", "session": input["session_id"], "reason": "unreadable first line"}),
        );
    }
    meta
}

/// `MONOT=0` wins over the version line because it is the user's own choice, and a skipped session hears neither.
fn codex_handoff() -> Result<Value> {
    let input = read_input()?;
    let off = monot_off();
    let meta = first_line(&input, !off);
    let skip = codex::skip(meta.as_ref());
    let line = match (&skip, &meta) {
        (Some(codex::Skip::TooOld) | None, Some(meta)) if off => {
            leave_out();
            if meta.source == "vscode" && meta.originator == "codex-tui" {
                "Monot is off in every session of Codex's background server, because the server was started with \
                 MONOT=0. To turn Monot on again, run: codex app-server daemon stop. That also ends the Codex sessions \
                 that are running."
            } else {
                "Monot is off in this session, because Codex was started with MONOT=0."
            }
        }
        (Some(codex::Skip::TooOld), _) => {
            "Monot needs Codex 0.157.0 or later. Update Codex to turn it on."
        }
        (None, _) => return codex_start(),
        _ => return Ok(json!({})),
    };
    Ok(json!({"systemMessage": line}))
}

/// OpenCode has no hook for a session start, so its prompt hook does that work first when it is due. A session where
/// Monot does nothing gets nothing, except one line in its first prompt that says why when the user can change that.
fn opencode_hook(args: &[&str], started: u128) -> Result<()> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    let (skip, first) = (input["skip"].as_str(), input["source"] == "startup" && args == ["recall"]);
    let tell = |line: &str| emit(&json!({"systemMessage": line}));
    match (args, skip) {
        _ if monot_off() && args != ["off"] => {
            if args == ["recall"] {
                leave_out();
            }
            if first && skip.is_none() {
                tell("Monot is off in every session of this OpenCode server, because the server was started with MONOT=0.");
            }
        }
        (["off"], _) => {
            opencode::turn_off(&sid)?;
            pick::end_session(&sid);
            extract::drop_entry(&sid)?;
            extract::import::leave_out(&sid)?;
            tell(
                "Monot is off in this session from now on. It brings no memories and reads nothing more of this \
                 session. What it saved from it before stays.",
            );
        }
        // Also for a session that is deleted, which has no row left.
        (["extract"], _) => extract_hook()?,
        (["recall"], Some("unread")) => opencode_unread(&sid, &input)?,
        (_, Some("too_old")) if first => tell(opencode::TOO_OLD),
        (_, Some(_)) => {}
        // The plugin asks again before the next step.
        (["handoff"], None) if input["source"].is_null() => opencode::send(&json!({"later": true})),
        // The plugin runs `handoff` between two steps after a compaction, and `recall` for each prompt.
        (["recall" | "handoff"], None) => {
            if input["source"].is_string() {
                emit(&handoff()?);
                if let Err(e) = habits() {
                    log(json!({"event": "error", "cmd": "habits", "error": e.to_string()}));
                }
            }
            if args == ["recall"] {
                extract::hide(&sid, &input, false)?;
                recall(started)?;
            }
        }
        (["deliver"], None) => pick::deliver(started)?,
        (["capture"], None) => {
            pick::end_turn(&sid);
            capture_job()?;
        }
        _ => {}
    }
    Ok(())
}

/// Monot cannot read the session's database, or the session is not in it: said once for each version of OpenCode.
/// `opencode-unread` holds that version until a session can be read again.
fn opencode_unread(sid: &str, input: &Value) -> Result<()> {
    let version = input["version"].as_str().unwrap_or("");
    log(json!({"event": "unread", "session": sid, "opencode_version": version, "error": input["error"]}));
    let marker = home().join("opencode-unread");
    if input["passing"] == true {
        return Ok(());
    }
    if fs::read_to_string(&marker).is_ok_and(|told| told.trim() == version) {
        return Ok(());
    }
    write_atomic(&marker, version)?;
    let line = match opencode::too_old(version) {
        true => opencode::TOO_OLD.to_string(),
        false => format!("Monot cannot read the sessions of OpenCode {version}, so it is off in them. An update of Monot will fix this."),
    };
    emit(&json!({"systemMessage": line}));
    Ok(())
}

/// A hook's answer. Claude Code and Codex read one JSON object, and OpenCode's plugin reads one line for each message.
pub(crate) fn emit(out: &Value) {
    if opencode() {
        return opencode::tell(out);
    }
    if *out != json!({}) {
        println!("{out}");
    }
}

fn codex_start() -> Result<Value> {
    #[cfg(debug_assertions)]
    if std::env::var_os("MONOT_PANIC").is_some() {
        panic!("MONOT_PANIC is set");
    }
    handoff()
}

/// SessionStart: each step runs even when one before it fails, and each failure is logged. The first-session notice
/// of Codex and OpenCode comes after the default settings, which decide whether extraction or picks are on.
fn handoff() -> Result<Value> {
    let shown = start_session();
    let steps = [
        close_home(&home()).map_err(Into::into),
        extract::default_settings(&home()).map_err(Into::into),
        codex_path(),
        if opencode() { opencode::note_database() } else { Ok(()) },
        detach(&["extract", "--job"], None),
        detach(&["update", "--job"], None),
        detach(&["stats", "--job"], None),
        read_input().map_or(Ok(()), |input| github::start(&input)),
    ];
    let mut out = json!({});
    let notices = match shown {
        Ok(shown) => {
            out = shown;
            vec![first_notice(), import_notice()]
        }
        Err(e) => vec![Err(e)],
    };
    for e in steps.into_iter().filter_map(Result::err) {
        log(json!({"event": "error", "cmd": "handoff", "error": e.to_string()}));
    }
    for notice in notices {
        match notice {
            Ok(None) => {}
            Ok(Some(notice)) => {
                let due = out["systemMessage"]
                    .as_str()
                    .map_or(notice.clone(), |d| format!("{d}\n{notice}"));
                out["systemMessage"] = json!(due);
            }
            Err(e) => log(json!({"event": "error", "cmd": "handoff", "error": e.to_string()})),
        }
    }
    Ok(out)
}

/// What an import saved, or else the offer of one.
fn import_notice() -> Result<Option<String>> {
    let input = read_input()?;
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    match repo.and_then(|r| extract::import::take_message(&r.identity)) {
        Some(text) => Ok(Some(text)),
        None => extract::import::offer(&input),
    }
}

fn close_home(home: &Path) -> std::io::Result<()> {
    let mut permissions = match fs::metadata(home) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        meta => meta?.permissions(),
    };
    if permissions.mode() & 0o077 != 0 {
        permissions.set_mode(permissions.mode() & !0o077);
        fs::set_permissions(home, permissions)?;
    }
    Ok(())
}

/// The Codex session start hook keeps the path of `codex` for `monot doctor`, rewritten only when it changed.
fn codex_path() -> Result<()> {
    let Some(program) = codex().then(codex::program).flatten() else {
        return Ok(());
    };
    let file = home().join("codex-path");
    let line = format!("{}\n", program.to_string_lossy());
    if fs::read_to_string(&file).ok().as_deref() != Some(line.as_str()) {
        write_atomic(&file, &line)?;
    }
    Ok(())
}

/// Once for each home, in the first Codex session and the first OpenCode session while extraction or picks are on.
fn first_notice() -> Result<Option<String>> {
    if claude_code() {
        return Ok(None);
    }
    let (file, through) = match codex() {
        true => ("codex-notice", "calls through your own codex login"),
        false => ("opencode-notice", "calls with the model and the login of each session"),
    };
    let marker = home().join(file);
    let on = extract::Settings::load(&home()).is_ok_and(|s| s.extract || s.pick);
    if !on || marker.exists() {
        return Ok(None);
    }
    write_atomic(&marker, "")?;
    let settings = match std::env::var_os("MONOT_HOME") {
        Some(h) if !h.is_empty() => home().join("extract.toml").display().to_string(),
        _ => "~/.monot/extract.toml".to_string(),
    };
    Ok(Some(format!(
        "Monot stores memories after your sessions and picks fitting ones while you work. For both it makes background \
         {through}. They count toward your plan's limits, or are billed with an API key. To \
         turn them off, set `extract = false` and `pick = false` in {settings}."
    )))
}

/// While Monot cannot read Codex's session files: `codex-unread` holds the version of that Codex.
fn codex_unread() -> Option<String> {
    let version = fs::read_to_string(home().join("codex-unread")).ok()?;
    Some(format!(
        "Monot cannot read the session files of Codex {}, so it stores nothing new from your Codex sessions. What it \
         stored before still works. An update of Monot will fix this.",
        version.trim()
    ))
}

/// Stays under Claude Code's 10,000-character hook cap.
const HABIT_LIST_MAX_CHARS: usize = 9_900;

/// Ends the line of a repo rule that the person's typed words do not hold.
const PASTED_MARK: &str = " (from pasted text)";

/// SessionStart: the habit list on startup, clear and compact: global preferences first, newest change first, then the
/// repo's in the order of `index::repo_rules`, cut to fit the hook cap. On resume and fork the context still holds it.
fn habits() -> Result<()> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    let source = input["source"].as_str().unwrap_or("startup");
    // A resumed conversation already holds its list. A fork of it has a new id, and needs its rule file only.
    let starts = matches!(source, "startup" | "clear" | "compact");
    if !starts && (!matches!(source, "resume" | "fork") || rules::armed(&sid)) {
        return Ok(());
    }
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let (ix, scopes) = index::open_for(&home(), &user_home(), repo.as_ref())?;
    let own = repo.as_ref().map(|r| format!("{}/", r.identity));
    let now = now_ms() as i64;
    let (mut list, rest): (Vec<_>, Vec<_>) = ix.all(&scopes)?.into_iter().partition(|c| c.address.starts_with("global/"));
    list.retain(|c| c.kind == "preference" && index::flag_note(c, now).is_none());
    list.sort_by_key(|c| (std::cmp::Reverse(index::changed_at(c).to_string()), c.address.clone()));
    let global = list.len();
    let rules = own.as_ref().map(|own| index::repo_rules(&home(), rest, own, now)).unwrap_or_default();
    let ranks: Vec<index::Rank> = rules.iter().map(|(m, _)| m.by).collect();
    let folder = repo.as_ref().map(|r| r.folder.as_path());
    let list: Vec<&index::Candidate> = list.iter().chain(rules.iter().map(|(_, c)| c)).collect();
    if list.is_empty() {
        return rules::arm(&sid, folder, &rules, 0);
    }
    let (here, order) = own.map_or((String::new(), ""), |o| {
        (format!("; {o} ones apply in this repo"), " When two lines of this repo disagree, follow the earlier one.")
    });
    // The repo's rules follow the global lines, and are sorted so that the pasted ones come last.
    let first_pasted = global + ranks.iter().position(|r| *r == index::Rank::Brief).unwrap_or(ranks.len());
    let lines: Vec<String> = list
        .iter()
        .enumerate()
        .map(|(i, c)| format!("- {}: {}{}", c.address, c.description, if i < first_pasted { "" } else { PASTED_MARK }))
        .collect();
    let cut = if ranks.is_empty() {
        ", the ones changed longest ago."
    } else {
        ". Cut first are this repo's lines that are not from the user's own words, then ones of unknown origin, then the \
         user's own, then global ones; in each group the ones changed longest ago go first. Monot shows a left-out rule of this \
         repo that names files or commands when the work touches them."
    };
    let text_of = |shown: usize| {
        let both = global > 0 && shown > global;
        // Else the sentence that puts repo lines first would also put a pasted one over a global line.
        let also = if both { ", also to a global line" } else { "" };
        let gives_way = if shown > first_pasted { format!(" A line marked{PASTED_MARK} gives way to every other line{also}.") } else { String::new() };
        let local = if both { " When a line of this repo and a global line disagree, follow the line of this repo." } else { "" };
        let head = format!(
            "{}\n{}",
            said(&format!(
                "Monot: the user's standing habits. global/ ones apply in every repo{here}. Follow a habit when the task touches it. \
                 For a line that says to read the rule, call mcp__plugin_monot_monot__recall with `query` set to its address first.{order}{local}{gives_way}"
            )),
            lines[..shown].join("\n")
        );
        match lines.len() - shown {
            0 => head,
            left => format!(
                "{head}\n{}",
                said(&format!(
                    "{left} more habits did not fit{cut} To look for one, call mcp__plugin_monot_monot__recall with words of the task as `query`."
                ))
            ),
        }
    };
    let mut shown = lines.len();
    if text_of(shown).chars().count() > HABIT_LIST_MAX_CHARS {
        shown = 0;
        while shown < lines.len() && text_of(shown + 1).chars().count() <= HABIT_LIST_MAX_CHARS {
            shown += 1;
        }
    }
    let (seen, left_out) = ranks.split_at(shown.saturating_sub(global));
    // The context holds the list of an earlier day, so none of today's rules counts as listed in it.
    if !starts {
        return rules::arm(&sid, folder, &rules, 0);
    }
    let text = text_of(shown);
    let count = |ranks: &[index::Rank]| {
        let of = |rank| ranks.iter().filter(|r| **r == rank).count();
        json!({"you": of(index::Rank::You), "unknown": of(index::Rank::Unknown), "brief": of(index::Rank::Brief)})
    };
    log(json!({"event": "habits", "session": sid, "lines": shown, "global": shown.min(global), "repo": seen.len(),
               "rules": count(seen), "rules_left_out": count(left_out),
               "chars": text.chars().count(), "left_out": lines.len() - shown}));
    emit(&json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}));
    rules::arm(&sid, folder, &rules, seen.len())
}

/// What is due, the history line and the hot cache, in one JSON object. Only Claude Code tells Monot its plugin's version.
fn start_session() -> Result<Value> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    let due: Vec<String> = update::take_message()
        .into_iter()
        .chain(if codex() { codex_unread() } else { None })
        .chain(if claude_code() { update::version_mismatch() } else { None })
        .collect();
    let hot = begin(&input, &sid);
    if let Err(e) = &hot {
        log(json!({"event": "error", "cmd": "handoff", "error": e.to_string()}));
    }
    let in_repo = git::Repo::find(input["cwd"].as_str().unwrap_or("")).is_some();
    let history = said(index::HISTORY_LINE);
    let context: Vec<&str> = in_repo
        .then_some(history.as_str())
        .into_iter()
        .chain(hot.as_ref().ok().and_then(Option::as_deref))
        .collect();
    let mut out = json!({});
    if !due.is_empty() {
        out["systemMessage"] = json!(due.join("\n"));
    }
    if !context.is_empty() {
        out["hookSpecificOutput"] = json!({"hookEventName": "SessionStart", "additionalContext": context.join("\n\n")});
    }
    Ok(out)
}

/// Record where the session starts, add the hot cache on startup, clear and compact, retire idle records.
fn begin(input: &Value, sid: &str) -> Result<Option<String>> {
    let source = input["source"].as_str().unwrap_or("startup");
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let identity = repo.as_ref().map(|r| r.identity.clone()).unwrap_or_default();
    let (_lock, mut s) = load_session(sid)?;
    match source {
        "compact" => {
            // The emptied ledger pushes each handoff record again, and the session still knows the ones it had.
            let had = ["held", "ledger"].iter().filter_map(|key| s[*key].as_array()).flatten();
            let held: HashSet<&str> = had.filter_map(Value::as_str).filter(|a| a.contains("/handoffs/")).collect();
            s["held"] = json!(held);
            s["ledger"] = json!([]);
            s["picks"] = json!(0);
            s["grepped"] = json!([]);
            log(json!({"event": "ledger_cleared", "session": sid}));
        }
        "resume" => {}
        "fork" if claude_code() => {}
        _ => {
            let branch = repo.as_ref().and_then(|r| r.branch().ok().flatten()).unwrap_or_default();
            s = json!({"branch": branch, "repo": identity, "turns": 0, "ledger": [],
                       "worktree": repo.as_ref().map(|r| r.folder.to_string_lossy())});
            if !claude_code() {
                fork_copy(input, sid, &mut s);
            }
        }
    }
    s["source"] = json!(source);
    if opencode() {
        s["compacted"] = input["compacted"].clone();
    }
    let mut text = None;
    if matches!(source, "startup" | "clear" | "compact") && extract::hot_on(&extract::settings_text(&home())) {
        match hot(repo.as_ref(), sid, &mut s) {
            Ok(found) => text = found,
            Err(e) => log(json!({"event": "error", "cmd": "handoff hot", "error": e.to_string()})),
        }
    }
    save_session(sid, &s)?;
    sweep();
    if source == "resume" {
        extract::mark_ended(sid, false).and(extract::hide(sid, input, false))?;
    }
    Ok(text)
}

/// A fork in Codex or OpenCode starts with a copy of its old session's context, so it takes that session's ledger and
/// waiting turns, and its turn count on the same branch.
fn fork_copy(input: &Value, sid: &str, s: &mut Value) {
    let parent = match opencode() {
        true => input["forked_from"].as_str().map(str::to_string),
        false => first_line(input, false).and_then(|m| m.forked_from_id),
    };
    let Some(parent) = parent.filter(|p| plain(p) && p != sid) else {
        return;
    };
    let old: Value = fs::read_to_string(home().join("sessions").join(format!("{parent}.json")))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if old["repo"] != s["repo"] {
        return;
    }
    for key in ["ledger", "held"] {
        if old[key].is_array() {
            s[key] = old[key].clone();
        }
    }
    if old["given"].is_array() {
        s["given"] = old["given"].clone();
    }
    if old["waiting"].is_string() {
        s["waiting"] = old["waiting"].clone();
    }
    if old["branch"] == s["branch"] {
        s["turns"] = old["turns"].clone();
    }
}

/// The hot cache: up to 3 memories of the session's scopes that the used signal said yes to in the most sessions,
/// each written to the session ledger, so recall never injects it again in this context window. A `hot` log line is
/// neither an injection nor a pick, so the uses file never counts it.
fn hot(repo: Option<&git::Repo>, sid: &str, s: &mut Value) -> Result<Option<String>> {
    let (ix, scopes) = index::open_for(&home(), &user_home(), repo)?;
    let ranked = ix.hot(&scopes)?;
    let now = now_ms() as i64;
    let lines = index::fit(
        ranked.iter().filter(|c| {
            !seen(s, &c.address) && index::flag_note(c, now).is_none() && drop_reason(c, sid, repo).is_none()
        }),
        index::HOT_FRAME.chars().count(),
        index::HOT_CHARS,
    );
    if lines.is_empty() {
        return Ok(None);
    }
    for (c, line) in &lines {
        see(s, &c.address);
        log(json!({"event": "hot", "session": sid, "memory": c.address, "chars": line.chars().count(),
                   "identifiers": index::identifiers(c, line)}));
    }
    let block: Vec<&str> = lines.iter().map(|(_, l)| l.as_str()).collect();
    Ok(Some(format!(
        "{}\n{}",
        said(index::HOT_FRAME),
        block.join("\n")
    )))
}

/// Ticket 08: a record idle for 7 days retires; session and status files that old are deleted.
fn sweep() {
    let now = now_secs();
    let mut dirs = vec![];
    handoff_dirs(&home().join("repos"), &mut dirs);
    for dir in dirs {
        // Do not retire a record while another session replaces it. SessionStart
        // can leave a busy directory for the next sweep.
        let Ok(lock) = record::lock_file(&dir) else { continue };
        if lock.try_lock().is_err() {
            continue;
        }
        for (path, rec) in record::live(&dir) {
            if rec.stale(now) && record::retire(&path, now).is_ok() {
                log(json!({"event": "retired", "address": address_of(&identity_of(&dir), &path)}));
            }
        }
    }
    for sub in ["sessions", "status"] {
        for entry in fs::read_dir(home().join(sub))
            .into_iter()
            .flatten()
            .flatten()
        {
            let age = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a.as_secs() > record::RETIRE_SECS) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn handoff_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        match entry.file_name().to_str() {
            Some("handoffs") => out.push(entry.path()),
            Some("replaced") => {}
            _ => handoff_dirs(&entry.path(), out),
        }
    }
}

/// A handoff folder's repo identity: its path between `repos/` and `/handoffs`.
fn identity_of(dir: &Path) -> String {
    dir.parent()
        .and_then(|p| p.strip_prefix(home().join("repos")).ok())
        .map_or_else(String::new, |p| p.to_string_lossy().into_owned())
}

/// The live records of the sibling repos (issue 14), the other repos with the same repo owner, each with its repo
/// identity. A repo with no remote has no repo owner, so it has no sibling repo.
fn siblings(identity: &str) -> Vec<(String, PathBuf, Record)> {
    let Some(owner) = git::owner(identity) else {
        return vec![];
    };
    let mut dirs = vec![];
    handoff_dirs(&home().join("repos"), &mut dirs);
    // ken: reads every sibling record at each call, about 0.02 ms a record; an index of aliases at about 250 live records (5 ms).
    dirs.iter()
        .map(|dir| (identity_of(dir), dir))
        .filter(|(other, _)| other != identity && git::owner(other) == Some(owner))
        .flat_map(|(other, dir)| {
            record::live(dir)
                .into_iter()
                .map(move |(path, rec)| (other.clone(), path, rec))
        })
        .collect()
}

/// The guard of a lower-case ticket (issue 14): the aliases of the live records of a repo and of its sibling repos.
fn known(identity: &str) -> HashSet<String> {
    let own = record::live(&record::dir(&home(), identity));
    own.into_iter()
        .map(|(_, rec)| rec)
        .chain(siblings(identity).into_iter().map(|(_, _, rec)| rec))
        .flat_map(|rec| rec.aliases)
        .collect()
}

/// The identifiers of a pushed record that a session would not name anyway: not its branch, its repo identity or a
/// part of it, or a path in the session's folder.
fn push_identifiers(body: &str, branch: &str, repo: &git::Repo) -> Vec<String> {
    let folder = repo.folder.strip_prefix("/").unwrap_or(&repo.folder);
    let mut ids = index::identifiers_in(body);
    ids.retain(|id| {
        let id = id.trim_matches('`').trim_start_matches('/').trim_end_matches(['.', '/']);
        id != branch && !repo.identity.contains(id) && !Path::new(id).starts_with(folder)
    });
    ids
}

/// UserPromptSubmit: push the task's handoff record once the prompt proves the task (ticket 12), then
/// search the level-2 memories for the prompt (ticket 15's order).
fn recall(started: u128) -> Result<()> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    let prompt = input["prompt"].as_str().unwrap_or("");
    if input["agent_id"].is_null() && extract::import::asked(prompt) {
        let command = input["command"] == true;
        let reason = extract::import::start(input)?;
        // OpenCode cannot keep a prompt from the model, so the model learns that there is nothing to do. The command
        // `/monot import` starts no turn, and there the model would read this with the next prompt.
        emit(&if command {
            json!({"systemMessage": reason})
        } else if opencode() {
            json!({"systemMessage": reason, "hookSpecificOutput": {"additionalContext":
                format!("The user asked Monot, not you, for this import, and Monot has answered: {reason} Say only that, in one sentence.")}})
        } else {
            json!({"decision": "block", "reason": reason})
        });
        return Ok(());
    }
    let (_lock, mut s) = load_session(&sid)?;
    let cron = is_cron(&s, prompt);
    let wakes = if codex() {
        codex::wake_up(prompt, "")
    } else {
        turn::wake_up(&input, prompt)
    };
    let skip = if !input["agent_id"].is_null() {
        Some("subagent")
    } else if turn::is_notification(prompt) {
        Some("notification")
    } else if cron || wakes {
        Some("wake_up")
    } else {
        None
    };
    let total = s["injections"].as_u64().unwrap_or(0);
    if let Some(reason) = skip {
        log(
            json!({"event": "skipped", "session": sid, "reason": reason, "prompt_hash": fnv(prompt)}),
        );
        return status(&sid, &s, "skipped");
    }
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let mut context = vec![];
    let mut injected = vec![];
    let mut checked = s["merged"].take();
    let head = std::cell::OnceCell::new();
    if let Some(repo) = &repo
        && let Some((identity, path, rec, how, file)) = route(repo, &s, &mut checked, &sid, prompt, &head)
    {
        let address = address_of(&identity, &path);
        let text = fs::read_to_string(&path)?;
        let body = text.split_once("\n---\n").map_or(text.as_str(), |(_, b)| b);
        let written = rec.written();
        let reflects = if identity != repo.identity {
            format!(
                "It reflects what was true then in another repo, {identity}, in the folder {}. Its paths are paths of \
                 that repo, not of this one; check them in that folder before acting on it.",
                rec.folder
            )
        } else if how == "file" {
            format!(
                "It reflects what was true then on that branch, in the folder {}; check its paths there before \
                 acting on it.",
                rec.folder
            )
        } else {
            "It reflects what was true then; check the working tree before acting on it."
                .to_string()
        };
        let header = if how == "file" {
            format!(
                "Handoff record of another task, not this session's: branch {}, last written {written} ({address}). \
                 It names {file}, the file that this prompt names.",
                rec.branch
            )
        } else {
            let by = match rec.answered_by.as_str() {
                _ if !rec.from_other() => "an earlier",
                "codex" => "a Codex",
                "opencode" => "an OpenCode",
                _ => "a Claude Code",
            };
            format!(
                "Handoff record for branch {}, last written {written} by {by} session on this task ({address}).",
                rec.branch
            )
        };
        // A partial write moves the retirement clock but leaves the earlier answer intact.
        let caution = if !rec.answered_at.is_empty() && rec.updated_at > rec.answered_at {
            " A later turn updated this record without replacing the answer. Check history for newer user instructions before relying on it."
        } else {
            ""
        };
        let pushed = format!("{header} {reflects}{caution}\n\n{body}");
        log(json!({"event": "pushed", "session": sid, "address": address, "how": how,
                   "branch": rec.branch, "aliases": rec.aliases, "chars": pushed.chars().count(),
                   "identifiers": push_identifiers(body, &rec.branch, repo)}));
        context.push(pushed);
        see(&mut s, &address);
        if rec.from_other() {
            match s["given"].as_array_mut() {
                Some(given) => given.push(json!(written)),
                None => s["given"] = json!([written]),
            }
        }
        injected.push(address);
    }
    s["merged"] = checked;
    let mut searched = json!({});
    let mut gate_chars = 0;
    let toml = extract::settings_text(&home());
    let query = index::query_of(prompt);
    match query {
        Err(reason) => log(
            json!({"event": "skipped", "session": sid, "reason": reason, "prompt_hash": fnv(prompt)}),
        ),
        Ok(query) => match level2(query, repo.as_ref(), &sid, &s, extract::demote_on(&toml), None) {
            Ok((lines, detail)) => {
                if !lines.is_empty() {
                    let block: Vec<&str> = lines.iter().map(|(_, l)| l.as_str()).collect();
                    let lines = format!("{}\n{}", said(index::FRAME), block.join("\n"));
                    gate_chars = lines.chars().count();
                    context.push(lines);
                }
                for (address, _) in lines {
                    see(&mut s, &address);
                    injected.push(address);
                }
                searched = detail;
            }
            Err(e) => log(json!({"event": "error", "cmd": "recall search", "error": e.to_string()})),
        },
    }
    let branch = head.get().map(|b| b.as_ref().ok().and_then(|b| b.as_deref()).unwrap_or_default());
    if query != Err("empty-args")
        && let Err(e) = pick::start(&input, &s, &toml, branch)
    {
        log(json!({"event": "error", "cmd": "recall pick", "error": e.to_string()}));
    }
    let mut out = json!({});
    if !context.is_empty() {
        out["hookSpecificOutput"] = json!({"hookEventName": "UserPromptSubmit", "additionalContext": context.join("\n\n")});
    }
    if let Some(text) = repo.as_ref().and_then(|r| extract::import::take_message(&r.identity)) {
        out["systemMessage"] = json!(text);
    }
    emit(&out);
    let total = total + injected.len() as u64;
    s["injections"] = json!(total);
    save_session(&sid, &s)?;
    let ended = now_ms();
    let mut line = json!({"event": "recall", "session": sid, "started_at": started, "ended_at": ended,
                          "prompt_hash": fnv(prompt), "injected": injected, "chars": gate_chars});
    if let (Some(line), Some(searched)) = (line.as_object_mut(), searched.as_object()) {
        line.extend(searched.clone());
    }
    if let Some(repo) = &repo {
        line["repo"] = json!(repo.identity);
    }
    if let Some(id) = pick::prompt_id(&input) {
        line["prompt_id"] = json!(id);
    }
    if let Err(reason) = query {
        line["skip"] = json!(reason);
    }
    log(line);
    status(&sid, &s, &format!("{} ms", ended - started))
}

/// Ticket 15's last steps: drop what must not be injected (ticket 09), keep at most 3 lines that pass the gate and are not echoes (issue 19).
/// The lines are chosen first; then each, best first, takes its whole memory if that fits in the room they leave in the 400-token budget.
/// With `demote`, the gate passes a never-used memory only through the identifier rule.
/// With `only`, just the memories that it accepts are left.
fn level2(
    query: &str,
    repo: Option<&git::Repo>,
    sid: &str,
    s: &Value,
    demote: bool,
    only: Option<&dyn Fn(&index::Candidate) -> bool>,
) -> Result<(Vec<(String, String)>, Value)> {
    let terms = index::terms(query);
    let (ix, scopes) = index::open_for(&home(), &user_home(), repo)?;
    let mut gone: HashMap<&str, Vec<String>> = HashMap::new();
    let mut kept = vec![];
    for c in ix.search(&terms, &scopes, 10)? {
        let reason = if seen(s, &c.address) {
            Some("ledger")
        } else if index::flag_note(&c, now_ms() as i64).is_some() {
            Some("flagged")
        } else {
            drop_reason(&c, sid, repo)
        };
        match reason {
            Some(r) => gone.entry(r).or_default().push(c.address),
            None => kept.push(c),
        }
    }
    kept.truncate(5);
    let (size, scores) = ix.scores(&terms, &kept)?;
    let (echoes, mut passing): (Vec<_>, Vec<_>) = index::gate(&kept, &scores, size, query, demote)
        .into_iter()
        .partition(|(c, _)| index::echo(c, query));
    if !echoes.is_empty() {
        gone.insert("echo", echoes.iter().map(|(c, _)| c.address.clone()).collect());
    }
    if demote {
        let gated = |c: &index::Candidate| echoes.iter().chain(&passing).any(|(g, _)| g.address == c.address);
        let demoted: Vec<String> = index::gate(&kept, &scores, size, query, false)
            .into_iter()
            .filter(|(c, _)| !gated(c))
            .map(|(c, _)| c.address.clone())
            .collect();
        if !demoted.is_empty() {
            gone.insert("demoted", demoted);
        }
    }
    if let Some(only) = only {
        passing.retain(|(c, _)| only(c));
    }
    let dropped: HashMap<&str, usize> = gone.iter().map(|(reason, addresses)| (*reason, addresses.len())).collect();
    let lines = index::fit(passing.iter().map(|(c, _)| *c), index::FRAME.chars().count(), index::MAX_CHARS);
    let vias: serde_json::Map<String, Value> = passing
        .iter()
        .filter(|(c, _)| lines.iter().any(|(l, _)| std::ptr::eq(*l, *c)))
        .map(|(c, via)| (c.address.clone(), json!(via)))
        .collect();
    let no_room: Vec<String> = passing
        .iter()
        .filter(|(c, _)| !lines.iter().any(|(l, _)| std::ptr::eq(*l, *c)))
        .map(|(c, _)| c.address.clone())
        .collect();
    if !no_room.is_empty() {
        gone.insert("no_room", no_room);
    }
    let identifiers: serde_json::Map<String, Value> = lines
        .iter()
        .map(|(c, line)| (c.address.clone(), json!(index::identifiers(c, line))))
        .collect();
    let lines: Vec<(String, String)> = lines
        .into_iter()
        .map(|(c, line)| (c.address.clone(), line))
        .collect();
    let candidates: Vec<Value> = kept
        .iter()
        .zip(&scores)
        .map(|(c, score)| json!({"address": c.address, "score": (score * 1000.0).round() / 1000.0,
                                 "bm25": (c.bm25 * 100.0).round() / 100.0, "text_hash": c.text_hash}))
        .collect();
    Ok((
        lines,
        json!({"terms": terms.len(), "index_size": size, "candidates": candidates, "dropped": dropped, "via": vias,
               "dropped_addresses": gone,
               "echoes": echoes.iter().map(|(c, _)| &c.address).collect::<Vec<_>>(), "identifiers": identifiers}),
    ))
}

/// Ticket 09's drops after the ledger, for recall and the pick alike: the session's own memory, an expired one, and a
/// pointer that rotted.
fn drop_reason(c: &index::Candidate, sid: &str, repo: Option<&git::Repo>) -> Option<&'static str> {
    let own = |stamp: &str| stamp.split_whitespace().next() == Some(sid);
    if own(&c.source) || own(&c.updated) {
        Some("own")
    } else if !c.expires.is_empty() && c.expires.as_str() <= &record::iso(now_secs())[..10] {
        Some("expired")
    } else if c.kind == "pointer"
        && index::rotted(&c.body, repo.map(|r| r.folder.as_path()), &user_home())
    {
        Some("rot")
    } else {
        None
    }
}

/// The record to push, if any, with its repo identity and route: an alias the prompt names first (several records may
/// share a ticket: the newest wins, and the one written from this folder breaks a tie, ticket 12), then the newest
/// record of a sibling repo with the alias (issue 14), then the branch's record once the branch is settled, or before
/// that when the prompt names one of its paths, PR numbers or commits (issue 9). Last, the File route (issue 26): the
/// newest record of another branch or a sibling repo that names a document the prompt names, with that path as typed.
/// The Return route comes after the alias and sibling routes: the session had the branch's record, or was resumed,
/// and the other coding agent has answered since. A resumed session gets nothing when no return is due.
fn route(
    repo: &git::Repo,
    s: &Value,
    checked: &mut Value,
    sid: &str,
    prompt: &str,
    head: &std::cell::OnceCell<Result<Option<String>>>,
) -> Option<(String, PathBuf, Record, &'static str, String)> {
    let source = s["source"].as_str().unwrap_or("startup");
    let resumed = matches!(source, "resume" | "fork");
    let now = now_secs();
    let dir = record::dir(&home(), &repo.identity);
    let checkout = || head.get_or_init(|| repo.branch()).as_ref().ok();
    let current = || checkout()?.as_deref().filter(|b| git::is_task(b));
    let named = turn::named_tickets(prompt, || known(&repo.identity));
    // A plain prompt can only return a seen record, settle the session's task or bring a record that it names.
    // Check the worktree only when a record qualifies: another session can switch it.
    let mut candidates = if !dir.is_dir() {
        vec![]
    } else if resumed || source == "compact" || !named.is_empty() || !turn::named_paths(prompt).is_empty()
        || !turn::prs_in(prompt).is_empty() || turn::commits_in(prompt).next().is_some()
    {
        record::live(&dir)
    } else {
        let prefix = format!("{}/handoffs/", repo.identity);
        let seen_here = s["ledger"].as_array().into_iter().flatten()
            .filter_map(|entry| entry.as_str()?.strip_prefix(&prefix))
            .filter(|stem| !stem.contains('/'))
            .map(|stem| dir.join(format!("{stem}.md")));
        let task = s["branch"].as_str().filter(|b| git::is_task(b))
            .map(|b| dir.join(format!("{}.md", record::stem(b))))
            .filter(|path| !seen(s, &address_of(&repo.identity, path)));
        let mut found = record::candidates(&dir, seen_here.chain(task));
        // The branch can change before a turn updates `s["branch"]`, so the checked-out branch's record qualifies
        // too when the prompt names it. Git runs only if the prompt names a record of another branch.
        // ken: reads every live record on a plain prompt; index the names if a repo holds many.
        if prompt.chars().count() < PASTED_CHARS {
            let (folder, user) = (repo.folder.to_string_lossy(), user_home());
            found.extend(record::live(&dir).into_iter().filter(|(path, r)| {
                s["branch"] != r.branch.as_str()
                    && git::is_task(&r.branch)
                    && !seen(s, &address_of(&repo.identity, path))
                    && r.named_in(prompt, &folder, &user.to_string_lossy())
                    && current() == Some(r.branch.as_str())
            }));
        }
        found
    };
    // A session from before conflicts were shared migrates on its next capture.
    if let Some(conflicts) = s["conflicts"].as_object() {
        candidates.retain(|(path, _)| !conflicts.contains_key(&address_of(&repo.identity, path)));
    }
    let back = candidates.iter().position(|(path, rec)| {
        let had = resumed || seen(s, &address_of(&repo.identity, path));
        let given = s["given"].as_array().is_some_and(|g| g.iter().any(|t| t == rec.written()));
        had && rec.from_other() && !given && !rec.stale(now) && current() == Some(rec.branch.as_str())
    });
    if resumed && back.is_none() {
        return None;
    }
    let usable = |identity: &str, path: &Path, r: &Record| {
        let own = !r.writers.is_empty() && r.writers.iter().all(|w| w == sid);
        r.branch != git::REFTABLE_STUB
            && !r.stale(now)
            && (!own || matches!(source, "clear" | "compact"))
            && !seen(s, &address_of(identity, path))
    };
    let names = |r: &Record| r.aliases.iter().any(|a| named.contains(a));
    if !named.is_empty() {
        let hit = candidates.iter().enumerate()
            .filter(|(_, (p, r))| usable(&repo.identity, p, r) && names(r))
            .max_by_key(|(_, (_, r))| {
                (
                    r.updated_at.clone(),
                    r.folder == repo.folder.to_string_lossy(),
                )
            });
        if let Some((i, _)) = hit {
            let (path, rec) = candidates.swap_remove(i);
            return Some((repo.identity.clone(), path, rec, "alias", String::new()));
        }
        let hit = siblings(&repo.identity)
            .into_iter()
            .filter(|(identity, p, r)| usable(identity, p, r) && names(r))
            .max_by_key(|(_, _, r)| r.updated_at.clone());
        if let Some((identity, path, rec)) = hit {
            return Some((identity, path, rec, "sibling", String::new()));
        }
    }
    if let Some(i) = back {
        let (path, rec) = candidates.swap_remove(i);
        return Some((repo.identity.clone(), path, rec, "return", String::new()));
    }
    for (i, (path, rec)) in candidates.iter().enumerate() {
        if !usable(&repo.identity, path, rec) || named.iter().any(|t| !rec.aliases.contains(t)) {
            continue;
        }
        let branch = rec.branch.as_str();
        let settled = source == "compact"
            || (s["branch"] == branch && s["turns"].as_u64().unwrap_or(0) >= 1);
        let how = if source == "compact" {
            "compact"
        } else if settled {
            "settle"
        } else if prompt.chars().count() < PASTED_CHARS
            && rec.named_in(
                prompt,
                &repo.folder.to_string_lossy(),
                &user_home().to_string_lossy(),
            )
        {
            "identifier"
        } else {
            continue;
        };
        if current() == Some(branch)
            && (rec.writers.iter().any(|writer| writer == sid) || !merged(repo, branch, checked))
        {
            let (path, rec) = candidates.swap_remove(i);
            return Some((repo.identity.clone(), path, rec, how, String::new()));
        }
    }
    if prompt.chars().count() >= PASTED_CHARS {
        return None;
    }
    let docs = turn::named_docs(prompt, &repo.folder, &user_home());
    if docs.is_empty() {
        return None;
    }
    candidates.into_iter()
        .map(|(p, r)| (repo.identity.clone(), p, r))
        .chain(siblings(&repo.identity))
        .filter(|(identity, p, r)| usable(identity, p, r))
        .filter_map(|(identity, p, r)| {
            let text = fs::read_to_string(&p).ok()?;
            let body = text.split_once("\n---\n").map_or(text.as_str(), |(_, b)| b);
            let (typed, _) = docs
                .iter()
                .find(|(_, file)| r.names_file(body, file, &user_home()))?;
            (identity != repo.identity || checkout()?.as_deref() != Some(r.branch.as_str()))
                .then(|| (identity, p, r, typed.clone()))
        })
        .max_by_key(|(_, _, r, _)| r.updated_at.clone())
        .map(|(identity, p, r, typed)| (identity, p, r, "file", typed))
}

/// Stop: drop the turn's picks, then hand the turn to a detached writer and return at once (tickets 01 and 06). The
/// picks go first, in the hook itself, so the next prompt's job cannot race them.
fn capture_hook() -> Result<()> {
    let mut job = read_input()?;
    let sid = session_id(&job)?;
    pick::end_turn(&sid);
    remember_crons(&sid, &job)?;
    let transcript = job["transcript_path"].as_str().unwrap_or("").to_string();
    job["transcript_len"] = json!(fs::metadata(&transcript).map_or(0, |m| m.len()));
    detach(&["capture", "--job"], Some(&job))
}

/// A scheduled fire reaches the prompt hook as a plain prompt, so the Stop hook keeps a hash of each scheduled one.
/// Claude Code clips a long one in `session_crons` and ends it `… [+N chars]`, so its entry also has the length kept.
fn remember_crons(sid: &str, job: &Value) -> Result<()> {
    let Some(crons) = job["session_crons"].as_array() else {
        return Ok(());
    };
    let (_lock, mut s) = load_session(sid)?;
    s["crons"] = crons.iter().filter_map(|c| c["prompt"].as_str()).map(cron_entry).collect();
    save_session(sid, &s)
}

fn cron_entry(prompt: &str) -> Value {
    match prompt.rsplit_once("… [+") {
        Some((head, rest)) if rest.ends_with(" chars]") => json!([head.chars().count(), fnv(head)]),
        _ => json!([null, fnv(prompt)]),
    }
}

fn is_cron(s: &Value, prompt: &str) -> bool {
    s["crons"].as_array().into_iter().flatten().any(|c| match c[0].as_u64() {
        Some(kept) => {
            let mut rest = prompt.chars();
            let head: String = rest.by_ref().take(kept as usize).collect();
            rest.next().is_some() && c[1] == fnv(&head).as_str()
        }
        None => c[1] == fnv(prompt).as_str(),
    })
}

/// SessionEnd: delete the session's picks, mark it ended and start the extraction worker, then return (ticket 17). The
/// plugin of OpenCode calls it for an archived or deleted session, and its database holds which of the two it is.
fn extract_hook() -> Result<()> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    pick::end_session(&sid);
    if !opencode() {
        extract::mark_ended(&sid, true)?;
    }
    detach(&["extract", "--job"], None)
}

/// A child in its own process group with null output, started through the binary's own path (ticket 18), with `input` on
/// its stdin. For a Codex session it gets `MONOT_CODEX`, and the worker it starts is the Codex worker. In Codex and
/// OpenCode it gets no `CLAUDE_*` variable. OpenCode's plugin runs each job that calls a model.
fn detach(args: &[&str], input: Option<&Value>) -> Result<()> {
    if opencode() && OPENCODE_LINES.contains(&args) {
        opencode::send(&json!({"job": args, "input": input}));
        return Ok(());
    }
    let mut cmd = Command::new(exe()?);
    cmd.args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if !claude_code() {
        for (key, _) in
            std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("CLAUDE_"))
        {
            cmd.env_remove(key);
        }
    }
    if codex() {
        if args == ["extract", "--job"] {
            cmd.arg("--codex");
        }
        if let Some(program) = codex::program() {
            cmd.env("MONOT_CODEX", program);
        }
    }
    let mut child = cmd.spawn()?;
    if let Some(input) = input {
        child.stdin.take().ok_or("no stdin")?.write_all(input.to_string().as_bytes())?;
    }
    Ok(())
}

/// The detached writer: settle bookkeeping for the session, then the turn into its task's record. The secret scan compiles
/// before the session lock, so a prompt that waits for the lock does not wait for it, except after a turn on trunk.
fn capture_job() -> Result<()> {
    let job = read_input()?;
    let sid = session_id(&job)?;
    let path = job["transcript_path"].as_str().unwrap_or("");
    let last_message = job["last_assistant_message"].as_str().unwrap_or("");
    let (turn, counts, inherited) = if codex() {
        codex_turn(&job, &sid, path, last_message)?
    } else if opencode() {
        let Some(turn) = opencode_turn(&job, &sid, path)? else {
            return Ok(());
        };
        let counts = turn.real;
        (turn, counts, 0)
    } else {
        // ken: reads the whole transcript (p90 5 MB, max 12 MB here); read the tail if transcripts grow past ~100 MB.
        let mut data = fs::read(path)?;
        data.truncate(
            job["transcript_len"]
                .as_u64()
                .map_or(data.len(), |n| n as usize),
        );
        let Some(turn) = turn::last_turn(&data, last_message) else {
            return Ok(());
        };
        let counts = turn.real;
        (turn, counts, 0)
    };
    let repo = git::Repo::find(job["cwd"].as_str().unwrap_or(""));
    let head = repo.as_ref().map_or(Ok(None), git::Repo::branch);
    if let Some(repo) = &repo {
        extract::enqueue(&sid, path, repo)?;
        if !claude_code() {
            // End the last known branch even when Git failed. Otherwise history
            // attributes this turn to the preceding task.
            let branch = head.as_ref().ok().and_then(|b| b.as_deref()).unwrap_or_default();
            let noted = (turn.at > 0).then_some((turn.at, branch));
            extract::follow(&sid, path, inherited, noted)?;
        }
    }
    // A failed ref read or a handoff collision must not stop the other background jobs.
    let counts = counts && job["stop_hook_active"] != true;
    let result = head.and_then(|name| capture_record(repo, name.unwrap_or_default(), &sid, &turn, counts));
    detach(&["extract", "--job"], None)?;
    github::start(&job)?;
    result
}

/// The last turn of an OpenCode session, None after `/monot off`. The `monot import` that a user typed is no turn of their
/// work, but OpenCode cannot keep it from the model.
fn opencode_turn(job: &Value, sid: &str, path: &str) -> Result<Option<turn::Turn>> {
    let mut session = opencode::read(Path::new(path))?;
    let turn = session.turns.pop().map(|(t, _)| t);
    // The user can turn Monot off while this reads a long session.
    if turn.as_ref().is_some_and(|t| extract::import::asked(&t.ask)) || opencode::off(Path::new(path))? {
        return Ok(None);
    }
    if job["ended"] == "idle" && session.blank {
        opencode_unread(sid, job)?;
    } else {
        let _ = fs::remove_file(home().join("opencode-unread"));
    }
    Ok(turn)
}

fn capture_record(repo: Option<git::Repo>, head: String, sid: &str, turn: &turn::Turn, counts: bool) -> Result<()> {
    let detached = repo.is_some() && head.is_empty();
    let scanner = (detached || git::is_task(&head)).then(scan::Scanner::new);
    let (_lock, mut s) = load_session(sid)?;
    let last = s["branch"].as_str().filter(|b| *b != git::REFTABLE_STUB).map(str::to_string);
    let same_repo = s["repo"]
        .as_str()
        .is_some_and(|kept| repo.as_ref().is_none_or(|r| r.identity == kept));
    let branch = match &last {
        Some(kept) if same_repo && !git::is_task(&head) => kept.clone(),
        _ => head.clone(),
    };
    let scanner = scanner.or_else(|| git::is_task(&branch).then(scan::Scanner::new));
    if last.as_deref() != Some(branch.as_str()) {
        s["turns"] = json!(0);
    }
    let mut moved_from = None;
    if let (Some(old), Some(repo)) = (last.filter(|o| !o.is_empty() && *o != branch), &repo) {
        if same_repo && s["worktree"] == repo.folder.to_string_lossy().as_ref()
            && git::is_task(&old) && git::is_task(&branch)
        {
            moved_from = repo.renamed(&old, &branch)?;
        }
        log(json!({"event": "hop", "session": sid, "from": old, "to": branch, "renamed": moved_from.is_some()}));
    }
    s["branch"] = json!(branch);
    if let Some(repo) = &repo {
        s["repo"] = json!(repo.identity);
        if branch == head {
            s["worktree"] = json!(repo.folder.to_string_lossy());
        }
    }
    if counts {
        let turns = s["turns"].as_u64().unwrap_or(0) + 1;
        s["turns"] = json!(turns);
        if turns == 1 && git::is_task(&branch) {
            log(json!({"event": "settled", "session": sid, "branch": branch}));
        }
    }
    let mut result = Ok(());
    if let (Some(repo), Some(scanner)) = (&repo, &scanner) {
        result = write_record(repo, &branch, branch == head, moved_from.as_ref(), sid, turn, scanner, &mut s);
        // Retry a failed filesystem move from the previous name on the next turn.
        if result.is_err() && moved_from.is_some() {
            return result;
        }
        if branch != head && git::is_task(&branch) {
            log(json!({"event": "trunk", "session": sid, "branch": branch}));
        }
    }
    // A protected or damaged handoff must not roll back the session's branch or turns.
    save_session(sid, &s)?;
    result
}

/// The last turn of a Codex session at its Stop, whether it counts, and the bytes from older files. A transcript that
/// gives no turn still counts one, with the hook's last answer and no ask, as a wake-up turn writes the record.
fn codex_turn(job: &Value, sid: &str, path: &str, last: &str) -> Result<(turn::Turn, bool, u64)> {
    let joined = codex::read(Path::new(path))?;
    if joined.missing {
        log(json!({"event": "older_file_missing", "session": sid, "transcript": path}));
    }
    let mut data = joined.data;
    if let Some(len) = job["transcript_len"].as_u64().filter(|&n| n > 0) {
        data.truncate((joined.inherited + len) as usize);
    }
    let found = codex::turns(&data).pop().map(|(t, _)| t);
    let last = last.trim();
    let holds = |t: &turn::Turn| {
        last.is_empty()
            || t.events
                .iter()
                .any(|e| matches!(e, turn::Event::Text(said) if said.trim() == last))
    };
    let meta = first_line(job, false).or_else(|| codex::meta(&data));
    codex_compare(sid, meta.as_ref(), found.as_ref().is_some_and(holds));
    let counts = found.as_ref().is_none_or(|t| t.real);
    let mut turn = found.unwrap_or_default();
    if !holds(&turn) {
        turn.events.push(turn::Event::Text(last.to_string()));
    }
    Ok((turn, counts, joined.inherited))
}

/// A Stop whose transcript gives no turn or lacks the hook's last answer is unread. Only a paginated transcript writes
/// `codex-unread`, and only a readable Stop removes it.
fn codex_compare(sid: &str, meta: Option<&codex::Meta>, read: bool) {
    let marker = home().join("codex-unread");
    let (version, mode) = meta.map_or(("", ""), |m| {
        (m.cli_version.as_str(), m.history_mode.as_str())
    });
    if read && mode != "legacy" {
        let _ = fs::remove_file(marker);
        return;
    }
    log(json!({"event": "unread", "session": sid, "codex_version": version, "history_mode": mode}));
    if mode == "paginated"
        && let Err(e) = write_atomic(&marker, version)
    {
        log(json!({"event": "error", "cmd": "capture unread", "error": e.to_string()}));
    }
}

/// `Repo::merged_task`, kept in the session until the branch's head moves: its git commands are too slow for every prompt.
fn merged(repo: &git::Repo, branch: &str, checked: &mut Value) -> bool {
    let Some(head) = repo.head(branch) else {
        return false;
    };
    if checked[0] != branch || checked[1] != head.as_str() {
        *checked = json!([branch, head, repo.merged_task(branch)]);
    }
    checked[2] == true
}

fn read_record(path: &Path) -> Result<Option<Record>> {
    match fs::read_to_string(path) {
        Ok(text) if text.is_empty() => Ok(None),
        Ok(text) => Ok(Some(Record::parse(&text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A session that has not had an existing record (pushed or created, also before a compaction) merges partially,
/// so the record's last ask and answer stay the earlier session's until the push.
fn write_record(
    repo: &git::Repo,
    branch: &str,
    current: bool,
    moved_from: Option<&git::Rename>,
    sid: &str,
    turn: &turn::Turn,
    scanner: &scan::Scanner,
    s: &mut Value,
) -> Result<()> {
    let dir = record::dir(&home(), &repo.identity);
    let holds = !git::is_task(branch);
    let mut path = dir.join(format!("{}.md", record::stem(branch)));
    let had_record = current && !holds && path.try_exists()?;
    let home_dir = user_home();
    let mut found = turn.mine(&repo.folder.to_string_lossy(), &home_dir.to_string_lossy(), |p| {
        turn::resolve(p, &repo.folder, &home_dir).exists()
    });
    // The eval scratch repo contains no objects from the recorded transcript.
    let check_commits = !found.commits.is_empty() && std::env::var("MONOT_REPLAY_TRANSCRIPT").as_deref() != Ok("1");
    if check_commits {
        // A `gh pr` command can print a merge commit the local repo has not fetched yet.
        let in_repo = repo.commits(found.commits.clone());
        found.commits.retain(|c| in_repo.contains(c) || turn.gh_printed(c));
    }
    if turn.real {
        for t in turn::named_tickets(&turn.ask, || known(&repo.identity)) {
            if !found.aliases.contains(&t) {
                found.aliases.push(t);
            }
        }
    }
    // Other sessions can publish while Git checks this turn's commits. Read
    // the handoff under the same lock as the rename and the final write.
    let _lock;
    let mut branch = branch;
    let now;
    let concurrent;
    let mut moved_from = moved_from;
    if !holds {
        create_private_dir(&dir)?;
        _lock = record::lock_file(&dir)?;
        let waited = _lock.try_lock().is_err();
        if waited {
            _lock.lock()?;
        }
        // Follow a concurrent rename, but keep the original task on a checkout.
        if current && (check_commits || waited || (had_record && !path.try_exists()?)) {
            now = repo.branch()?;
            if let Some(new) = now.as_deref()
                && new != branch && git::is_task(new)
                && let Some(rename) = repo.renamed(branch, new)?
            {
                let first_moved = match moved_from {
                    Some(first) => follow_move(repo, &dir, first, branch, s)?,
                    None => true,
                };
                if first_moved {
                    concurrent = rename;
                    moved_from = Some(&concurrent);
                }
                branch = new;
                path = dir.join(format!("{}.md", record::stem(branch)));
                s["branch"] = json!(branch);
            }
        }
        if !prepare_handoff(repo, &dir, moved_from, branch, s)? {
            return Ok(());
        }
    }
    let address = address_of(&repo.identity, &path);
    let old = if holds { None } else { read_record(&path)? };
    if let Some(rec) = &old && rec.branch != branch {
        let error = if rec.branch.is_empty() {
            format!("handoff for {branch} has no branch header")
        } else {
            format!("handoff for {branch} belongs to {}", rec.branch)
        };
        log(json!({"event": "error", "cmd": "capture --job", "error": error}));
        return Ok(());
    }
    let fresh = old.is_none();
    let held = s["held"].as_array().is_some_and(|h| h.iter().any(|a| a == address.as_str()));
    let full = fresh || held || seen(s, &address);
    let waiting = s["waiting"].as_str().map(Record::parse).filter(|p| p.repo == repo.identity);
    let now = record::iso_ms(now_ms());
    if current && !holds
        && !old
            .as_ref()
            .is_some_and(|r| r.writers.iter().any(|writer| writer == sid))
        && merged(repo, branch, &mut s["merged"])
    {
        return Ok(());
    }
    let mut rec = match old {
        Some(mut rec) => {
            if let Some(turns) = waiting {
                rec.add_identifiers(turns, sid, &now);
            }
            rec
        }
        None => Record {
            repo: repo.identity.clone(),
            branch: branch.to_string(),
            folder: repo.folder.display().to_string(),
            ..waiting.unwrap_or_default()
        },
    };
    let clean = |text: &str, section: &str| {
        let (out, rules) = scanner.redact(text);
        for rule in rules {
            log(json!({"event": "redacted", "session": sid, "rule": rule, "section": section}));
        }
        out
    };
    found.commands = found.commands.iter().map(|c| clean(c, "command")).collect();
    let ask = if full && turn.real { clean(&turn.ask, "last_ask") } else { String::new() };
    let answer = if full { clean(&turn.answer(), "last_answer") } else { String::new() };
    rec.merge(&found, &ask, &answer, full, sid, &now);
    if holds {
        s["waiting"] = json!(rec.render());
        return Ok(());
    }
    write_atomic(&path, &rec.render())?;
    if let Some(o) = s.as_object_mut() {
        o.remove("waiting");
    }
    if fresh {
        see(s, &address);
    }
    Ok(())
}

/// Follow the original handoff through a further rename, or retry it after
/// either side of a collision was moved aside. All sessions share this map.
fn prepare_handoff(repo: &git::Repo, dir: &Path, previous: Option<&git::Rename>, branch: &str, s: &mut Value) -> Result<bool> {
    let original = record::conflicts(dir)?;
    let address = |name: &str| format!("{}/handoffs/{}", repo.identity, record::stem(name));
    let key = address(previous.map_or(branch, |r| &r.source));
    let saved = &s["conflicts"][&key];
    if previous.is_none() && original.is_empty() && saved.is_null() {
        return Ok(true);
    }
    let mut pending = original.clone();
    let mut rename = previous.cloned();
    if !pending.is_empty() || !saved.is_null() {
        let history = repo.renames(branch)?;
        // A new session has no previous branch. The destination's reflog
        // identifies the original move even after a second rename.
        let matched = pending.iter().find(|(_, event)| history.contains(event)).map(|(k, _)| k.clone());
        if let Some(target) = matched {
            rename = pending.remove(&target);
        } else if let Some(old) = saved.as_str() {
            // Before conflicts were shared, a session stored just the source.
            rename = history.into_iter().find(|r| r.source == old);
        } else if saved.is_object() {
            // Another session resolved the conflict. It may have moved the
            // source to this branch or to the intermediate branch.
            if let Some(event) = history.iter().find(|r| *saved == json!(r)) {
                if follow_move(repo, dir, event, branch, s)? {
                    rename = None;
                } else if let Some(next) = previous {
                    follow_move(repo, dir, event, &next.source, s)?;
                }
            }
        }
        if let Some(event) = pending.get(branch) {
            // Only the clone that recorded the conflict can disprove it.
            if rename.as_ref().is_some_and(|r| r.source == event.source) {
                rename = None;
            }
            let dest = dir.join(format!("{}.md", record::stem(branch)));
            if !repo.owns(event) || (rename.is_none() && dest.try_exists()?) {
                return Ok(false);
            }
            pending.remove(branch);
        }
        if record::reserved(&pending, &record::stem(branch)) {
            return Ok(false);
        }
        rename = rename.filter(|r| !record::reserved(&pending, &record::stem(&r.source)));
    }
    let mut ready = true;
    if let Some(event) = &rename {
        ready = move_handoff(repo, dir, event, branch, s)?;
        if !ready {
            pending.insert(branch.to_string(), event.clone());
        }
    }
    if pending != original {
        write_atomic(&dir.join(".conflicts.json"), &serde_json::to_vec(&pending)?)?;
        if let Some(event) = pending.get(branch) {
            let old = &event.source;
            log(json!({"event": "error", "cmd": "capture --job",
                       "error": format!("cannot move handoff from {old} to {branch}: destination exists")}));
        }
    }
    if let Some(entries) = s.get_mut("conflicts").and_then(Value::as_object_mut) {
        entries.remove(&key);
    }
    if !ready {
        s["conflicts"][address(branch)] = json!(rename);
    }
    Ok(ready)
}

/// A matching name alone cannot distinguish a moved record from a kept destination.
fn follow_move(repo: &git::Repo, dir: &Path, event: &git::Rename, new: &str, s: &mut Value) -> Result<bool> {
    let to = dir.join(format!("{}.md", record::stem(new)));
    if read_record(&to)?.is_some_and(|r| r.branch == new && r.moved_by.as_ref() == Some(event)) {
        let from = dir.join(format!("{}.md", record::stem(&event.source)));
        move_ledger(s, &address_of(&repo.identity, &from), &address_of(&repo.identity, &to));
        return Ok(true);
    }
    Ok(false)
}

/// Move only the source branch's record and ledger entry. False means both files exist.
fn move_handoff(repo: &git::Repo, dir: &Path, event: &git::Rename, new: &str, s: &mut Value) -> Result<bool> {
    let old = event.source.as_str();
    let (from, to) = (
        dir.join(format!("{}.md", record::stem(old))),
        dir.join(format!("{}.md", record::stem(new))),
    );
    let (old_address, new_address) = (
        address_of(&repo.identity, &from),
        address_of(&repo.identity, &to),
    );
    let dest = read_record(&to)?;
    if let Some(rec) = &dest && rec.branch == new && let Some(moved) = &rec.moved_by {
        if moved == event {
            move_ledger(s, &old_address, &new_address);
            return Ok(true);
        }
        // The session last saw an intermediate name. Another session already
        // moved the original handoff here, leaving the displaced file alone.
        if repo.renames(new)?.contains(moved) {
            return Ok(true);
        }
    }
    let mut rec = match read_record(&from)? {
        Some(rec) if rec.branch.is_empty() => return Ok(dest.is_none()),
        // feat/a and feat--a can share a file. Only its owner can move it.
        Some(rec) if rec.branch != old => return Ok(true),
        Some(rec) => {
            let same = from == to || (to.try_exists()? && from.canonicalize()? == to.canonicalize()?);
            if !same {
                if dest.is_some() {
                    return Ok(false);
                }
                fs::rename(&from, &to)?;
            }
            rec
        }
        // A previous writer may have stopped between the move and the header update.
        None => match dest {
            Some(rec) if rec.branch == old => rec,
            _ => return Ok(true),
        },
    };
    rec.branch = new.to_string();
    rec.moved_by = Some(event.clone());
    write_atomic(&to, &rec.render())?;
    move_ledger(s, &old_address, &new_address);
    Ok(true)
}

fn move_ledger(s: &mut Value, old: &str, new: &str) {
    for key in ["ledger", "held"] {
        if let Some(list) = s.get_mut(key).and_then(Value::as_array_mut) {
            for entry in list.iter_mut().filter(|entry| **entry == old) {
                *entry = json!(new);
            }
        }
    }
}

/// Ticket 19: a record's address is its file's path under the repos root, without `.md`.
fn address_of(identity: &str, path: &Path) -> String {
    format!(
        "{identity}/handoffs/{}",
        path.file_stem().unwrap_or_default().to_string_lossy()
    )
}

/// The session ledger: addresses this context window was pushed or created, reset on clear and compact.
fn seen(s: &Value, address: &str) -> bool {
    s["ledger"]
        .as_array()
        .is_some_and(|l| l.iter().any(|a| a == address))
}

fn see(s: &mut Value, address: &str) {
    match s["ledger"].as_array_mut() {
        Some(ledger) => ledger.push(json!(address)),
        None => s["ledger"] = json!([address]),
    }
}

/// This binary's path. Linux names a running binary that an update replaced `<path> (deleted)`; the new one is at `<path>`.
fn exe() -> std::io::Result<PathBuf> {
    let path = std::env::current_exe()?;
    let replaced = path.to_str().and_then(|p| p.strip_suffix(" (deleted)")).map(PathBuf::from);
    Ok(replaced.unwrap_or(path))
}

fn home() -> PathBuf {
    match std::env::var_os("MONOT_HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => user_home().join(".monot"),
    }
}

fn user_home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// The hook's input, read once. A hook of Codex or OpenCode adds `coding_agent`, so the jobs that get the input learn it.
fn read_input() -> Result<Value> {
    static INPUT: OnceLock<Value> = OnceLock::new();
    if let Some(input) = INPUT.get() {
        return Ok(input.clone());
    }
    if opencode() {
        let input = opencode::input()?;
        return Ok(INPUT.get_or_init(|| input).clone());
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    let mut input: Value = serde_json::from_str(&text)?;
    if codex() {
        if let Some(fields) = input.as_object_mut() {
            fields.insert("coding_agent".into(), json!("codex"));
        }
    } else if input["coding_agent"] == "codex" {
        let _ = CODEX.set(Codex::Job);
    } else if input["coding_agent"] == "opencode" {
        let _ = OPENCODE.set(());
    }
    Ok(INPUT.get_or_init(|| input).clone())
}

fn session_id(input: &Value) -> Result<String> {
    let sid = input["session_id"].as_str().unwrap_or("");
    if plain(sid) {
        Ok(sid.to_string())
    } else {
        Err("no usable session_id".into())
    }
}

/// Session and prompt ids name files, so only a plain id is accepted.
fn plain(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The session state, locked until the returned file drops: the hooks and the detached writer each read, change
/// and save it whole, so each keeps the lock from this read to its save.
fn load_session(sid: &str) -> Result<(fs::File, Value)> {
    let dir = home().join("sessions");
    create_private_dir(&dir)?;
    let lock = fs::File::create(dir.join(format!("{sid}.lock")))?;
    lock.lock()?;
    let text = fs::read_to_string(dir.join(format!("{sid}.json"))).unwrap_or_default();
    let s = serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    Ok((lock, s))
}

fn save_session(sid: &str, s: &Value) -> Result<()> {
    Ok(write_atomic(
        &home().join("sessions").join(format!("{sid}.json")),
        &s.to_string(),
    )?)
}

/// Ticket 18: one line for the user's own statusline script. `took` is the time of the last prompt, or `skipped`. A
/// count of 0 is left out, except the first one. `picked` is not `picks`, the calls that `pick_cap` limits.
fn status(sid: &str, s: &Value, took: &str) -> Result<()> {
    let n = |key: &str| s[key].as_u64().unwrap_or(0);
    let mut line = format!("recall {}", n("injections"));
    for (name, key) in [("picks", "picked"), ("lookups", "lookups"), ("saved", "saved")] {
        if n(key) > 0 {
            line += &format!(" · {name} {}", n(key));
        }
    }
    Ok(write_atomic(
        &home().join("status").join(sid),
        &format!("{line} · {took}\n"),
    )?)
}

/// Adds `n` to a count of the status line and writes the line again, with the time that it already shows. A session
/// without a status line had no prompt, so it gets no state.
fn count(sid: &str, key: &str, n: u64) {
    let path = home().join("status").join(sid);
    if n == 0 || !plain(sid) || !path.exists() {
        return;
    }
    let counted = || -> Result<()> {
        let (_lock, mut s) = load_session(sid)?;
        let line = fs::read_to_string(&path)?;
        s[key] = json!(s[key].as_u64().unwrap_or(0) + n);
        save_session(sid, &s)?;
        let took = line.trim_end().rsplit(" · ").next().unwrap_or("");
        status(sid, &s, took)
    };
    if let Err(e) = counted() {
        log(json!({"event": "error", "cmd": "status", "session": sid, "error": e.to_string()}));
    }
}

fn log(mut event: Value) {
    event["at"] = json!(now_ms());
    if !claude_code() {
        event["coding_agent"] = json!(record::coding_agent());
    }
    let path = home().join("log").join("monot.jsonl");
    let _ = create_private_dir(&home().join("log"));
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{event}\n").as_bytes());
    }
}

pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Temp file, then rename: two detached writers can race on one record.
pub fn write_atomic(path: &Path, text: &(impl AsRef<[u8]> + ?Sized)) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        create_private_dir(dir)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// FNV-1a 64: the log joins a line to its prompt without holding the prompt's text.
pub fn fnv(text: &str) -> String {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{h:016x}")
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn now_secs() -> u64 {
    (now_ms() / 1000) as u64
}

#[cfg(test)]
mod tests {
    #[test]
    fn plugin_version_matches_the_binary() {
        let plugin: serde_json::Value =
            serde_json::from_str(include_str!("../plugin/.claude-plugin/plugin.json")).unwrap();
        assert_eq!(plugin["version"], env!("CARGO_PKG_VERSION"));
    }

    /// Spec 3.10: before Claude Code 2.1.257 an event it does not know turns off every hook of the plugin.
    #[test]
    fn hooks_json_names_only_known_events_and_the_tool_hook() {
        let hooks: serde_json::Value =
            serde_json::from_str(include_str!("../plugin/hooks/hooks.json")).unwrap();
        let mut events: Vec<&str> = hooks["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        events.sort();
        assert_eq!(
            events,
            ["PostToolUse", "PostToolUseFailure", "SessionEnd", "SessionStart", "Stop", "UserPromptSubmit"]
        );
        let deliver = serde_json::json!([{"hooks": [{"type": "command", "command": "command -v monot >/dev/null 2>&1 || exit 0; exec monot deliver", "timeout": 5}]}]);
        assert_eq!((&hooks["hooks"]["PostToolUse"], &hooks["hooks"]["PostToolUseFailure"]), (&deliver, &deliver));
    }

    #[test]
    fn without_monot_on_path_only_the_install_message_shows() {
        let hooks: serde_json::Value =
            serde_json::from_str(include_str!("../plugin/hooks/hooks.json")).unwrap();
        let groups = hooks["hooks"].as_object().unwrap().values();
        for hook in groups
            .flat_map(|g| g.as_array().unwrap())
            .flat_map(|g| g["hooks"].as_array().unwrap())
        {
            assert!(hook["args"].is_null(), "not a shell line: {hook}");
            let line = hook["command"].as_str().unwrap();
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", line])
                .env("PATH", "/nowhere")
                .output()
                .unwrap();
            assert!(
                out.status.success() && out.stderr.is_empty(),
                "{line}: {out:?}"
            );
            let shown = String::from_utf8(out.stdout).unwrap();
            assert_eq!(
                shown.contains("Monot is off"),
                line.ends_with("exec monot handoff"),
                "{line}: {shown}"
            );
        }
    }

    #[test]
    fn fnv_is_stable() {
        assert_eq!(super::fnv(""), "cbf29ce484222325");
        assert_eq!(super::fnv("a"), "af63dc4c8601ec8c");
    }
}

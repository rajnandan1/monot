mod cli;
mod dashboard;
mod extract;
mod git;
mod history;
mod index;
mod mcp;
mod pick;
mod record;
mod scan;
mod stats;
mod turn;
mod update;

use record::Record;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const INSTALL: &str =
    "curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh";
/// A prompt this long is pasted material: in the replay it named the branch's record in 1 right and 5 wrong pushes (issue 9).
const PASTED_CHARS: usize = 2000;

/// Every path exits 0: exit 2 on UserPromptSubmit would erase the user's prompt (ticket 18).
fn main() {
    let started = now_ms();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let _ = std::panic::catch_unwind(|| run(&args, started));
    std::process::exit(0);
}

fn run(args: &[String], started: u128) {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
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
    if session_skipped() {
        return;
    }
    let result = match args.as_slice() {
        ["handoff"] => handoff(),
        ["habits"] => habits(),
        ["recall"] => recall(started),
        ["capture"] => capture_hook(),
        ["capture", "--job"] => capture_job(),
        ["extract"] => extract_hook(),
        ["extract", "--job"] => extract::work(),
        ["pick", "--job"] => pick::job(started),
        ["deliver"] => pick::deliver(started),
        ["update", "--job"] => update::job(),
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
        ["suggestions"] => cli::suggestions(&cwd(), &home(), None),
        ["suggestions", flag @ ("--apply" | "--drop"), n] => cli::suggestions(&cwd(), &home(), Some((flag, n))),
        ["suggestions", ..] => Err(cli::SUGGESTIONS_HELP.into()),
        ["dashboard"] => dashboard::run(&home(), &cwd()).map(|()| String::new()),
        ["dashboard", "--help" | "-h"] => Ok(dashboard::HELP.into()),
        ["dashboard", ..] => Err(dashboard::HELP.into()),
        ["stats", "--help" | "-h"] => Ok(stats::HELP.into()),
        ["stats", rest @ ..] if rest != ["--job"] => stats::cli(rest),
        _ => return None,
    })
}

/// Ticket 15: an opted-out, headless or scratchpad session writes nothing anywhere.
fn session_skipped() -> bool {
    let var = |k| std::env::var(k).unwrap_or_default();
    let project = var("CLAUDE_PROJECT_DIR");
    var("MONOT") == "0"
        || var("CLAUDE_CODE_ENTRYPOINT") == "sdk-cli"
        || ["/private/tmp/claude-", "/tmp/claude-"]
            .iter()
            .any(|p| project.starts_with(p))
}

/// SessionStart: each step runs even when one before it fails, and each failure is logged.
fn handoff() -> Result<()> {
    let steps = [
        start_session(),
        extract::default_settings(&home()).map_err(Into::into),
        detach(&["extract", "--job"], Stdio::null()).map(drop),
        detach(&["update", "--job"], Stdio::null()).map(drop),
        detach(&["stats", "--job"], Stdio::null()).map(drop),
    ];
    for e in steps.into_iter().filter_map(Result::err) {
        log(json!({"event": "error", "cmd": "handoff", "error": e.to_string()}));
    }
    Ok(())
}

/// SessionStart: the habit list, one line per preference the session may use, on startup, clear and compact. On
/// resume and fork the context still holds the earlier list.
// ken: no line cap; past the 10,000-char hook cap Claude Code saves the list to a file and Claude greps it. Cap when the live check shows misses.
fn habits() -> Result<()> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    if !matches!(input["source"].as_str().unwrap_or("startup"), "startup" | "clear" | "compact") {
        return Ok(());
    }
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let (ix, scopes) = index::open_for(&home(), &user_home(), repo.as_ref())?;
    let own = repo.as_ref().map(|r| format!("{}/", r.identity));
    let now = now_ms() as i64;
    let mut list: Vec<_> = ix
        .all(&scopes)?
        .into_iter()
        .filter(|c| c.kind == "preference" && index::flag_note(c, now).is_none())
        .filter(|c| c.address.starts_with("global/") || own.as_deref().is_some_and(|o| c.address.starts_with(o)))
        .collect();
    if list.is_empty() {
        return Ok(());
    }
    list.sort_by_key(|c| (!c.address.starts_with("global/"), c.address.clone()));
    let here = own.map_or(String::new(), |o| format!("; {o} ones apply in this repo"));
    let lines: Vec<String> = list.iter().map(|c| format!("- {}: {}", c.address, c.description)).collect();
    let text = format!(
        "Monot: the user's standing habits. global/ ones apply in every repo{here}. Follow a habit when the task touches it. \
         For a line that says to read the rule, call mcp__plugin_monot_monot__recall with `query` set to its address first.\n{}",
        lines.join("\n")
    );
    let global = list.iter().filter(|c| c.address.starts_with("global/")).count();
    log(json!({"event": "habits", "session": sid, "lines": list.len(), "global": global, "repo": list.len() - global,
               "chars": text.chars().count()}));
    println!("{}", json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}));
    Ok(())
}

/// Show what is due, the history line and the hot cache, in one JSON object.
fn start_session() -> Result<()> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    let due: Vec<String> = update::take_message()
        .into_iter()
        .chain(update::version_mismatch())
        .collect();
    let hot = begin(&input, &sid);
    let in_repo = git::Repo::find(input["cwd"].as_str().unwrap_or("")).is_some();
    let context: Vec<&str> = in_repo
        .then_some(index::HISTORY_LINE)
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
    if out != json!({}) {
        println!("{out}");
    }
    hot.map(drop)
}

/// Record where the session starts, add the hot cache on startup, clear and compact, retire idle records.
fn begin(input: &Value, sid: &str) -> Result<Option<String>> {
    let source = input["source"].as_str().unwrap_or("startup");
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let branch = repo.as_ref().and_then(|r| r.branch()).unwrap_or_default();
    let identity = repo.as_ref().map(|r| r.identity.clone()).unwrap_or_default();
    let (_lock, mut s) = load_session(sid)?;
    match source {
        "compact" => {
            s["ledger"] = json!([]);
            s["picks"] = json!(0);
            log(json!({"event": "ledger_cleared", "session": sid}));
        }
        "resume" | "fork" => {}
        _ => s = json!({"branch": branch, "repo": identity, "turns": 0, "ledger": []}),
    }
    s["source"] = json!(source);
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
        extract::mark_ended(sid, false)?;
    }
    Ok(text)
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
    Ok(Some(format!("{}\n{}", index::HOT_FRAME, block.join("\n"))))
}

/// Ticket 08: a record idle for 7 days retires; session and status files that old are deleted.
fn sweep() {
    let now = now_secs();
    let mut dirs = vec![];
    handoff_dirs(&home().join("repos"), &mut dirs);
    for dir in dirs {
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
    let (_lock, mut s) = load_session(&sid)?;
    let cron = is_cron(&s, prompt);
    let skip = if !input["agent_id"].is_null() {
        Some("subagent")
    } else if turn::is_notification(prompt) {
        Some("notification")
    } else if cron || turn::wake_up(&input, prompt) {
        Some("wake_up")
    } else {
        None
    };
    let total = s["injections"].as_u64().unwrap_or(0);
    if let Some(reason) = skip {
        log(
            json!({"event": "skipped", "session": sid, "reason": reason, "prompt_hash": fnv(prompt)}),
        );
        return status(&sid, &format!("recall {total} · skipped"));
    }
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let mut context = vec![];
    let mut injected = vec![];
    if let Some(repo) = &repo
        && let Some((identity, path, rec, how, file)) = route(repo, &s, &sid, prompt)
    {
        let address = address_of(&identity, &path);
        let text = fs::read_to_string(&path)?;
        let body = text.split_once("\n---\n").map_or(text.as_str(), |(_, b)| b);
        let written = if rec.answered_at.is_empty() { &rec.updated_at } else { &rec.answered_at };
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
            format!(
                "Handoff record for branch {}, last written {written} by an earlier session on this task ({address}).",
                rec.branch
            )
        };
        let pushed = format!("{header} {reflects}\n\n{body}");
        log(json!({"event": "pushed", "session": sid, "address": address, "how": how,
                   "branch": rec.branch, "aliases": rec.aliases, "chars": pushed.chars().count(),
                   "identifiers": push_identifiers(body, &rec.branch, repo)}));
        context.push(pushed);
        see(&mut s, &address);
        injected.push(address);
    }
    let mut searched = json!({});
    let mut gate_chars = 0;
    let toml = extract::settings_text(&home());
    let query = index::query_of(prompt);
    match query {
        Err(reason) => log(
            json!({"event": "skipped", "session": sid, "reason": reason, "prompt_hash": fnv(prompt)}),
        ),
        Ok(query) => match level2(query, repo.as_ref(), &sid, &s, extract::demote_on(&toml)) {
            Ok((lines, detail)) => {
                if !lines.is_empty() {
                    let block: Vec<&str> = lines.iter().map(|(_, l)| l.as_str()).collect();
                    let lines = format!("{}\n{}", index::FRAME, block.join("\n"));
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
    if query != Err("empty-args")
        && let Err(e) = pick::start(&input, &s, &toml)
    {
        log(json!({"event": "error", "cmd": "recall pick", "error": e.to_string()}));
    }
    if !context.is_empty() {
        println!(
            "{}",
            json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": context.join("\n\n")}})
        );
    }
    let total = total + injected.len() as u64;
    s["injections"] = json!(total);
    save_session(&sid, &s)?;
    let ended = now_ms();
    let mut line = json!({"event": "recall", "session": sid, "started_at": started, "ended_at": ended,
                          "prompt_hash": fnv(prompt), "injected": injected, "chars": gate_chars});
    if let (Some(line), Some(searched)) = (line.as_object_mut(), searched.as_object()) {
        line.extend(searched.clone());
    }
    log(line);
    status(&sid, &format!("recall {total} · {} ms", ended - started))
}

/// Ticket 15's last steps: drop what must not be injected (ticket 09), keep at most 3 lines that pass the gate and are not echoes (issue 19).
/// The lines are chosen first; then each, best first, takes its whole memory if that fits in the room they leave in the 400-token budget.
/// With `demote`, the gate passes a never-used memory only through the identifier rule.
fn level2(
    query: &str,
    repo: Option<&git::Repo>,
    sid: &str,
    s: &Value,
    demote: bool,
) -> Result<(Vec<(String, String)>, Value)> {
    let terms = index::terms(query);
    let (ix, scopes) = index::open_for(&home(), &user_home(), repo)?;
    let mut dropped: HashMap<&str, usize> = HashMap::new();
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
            Some(r) => *dropped.entry(r).or_default() += 1,
            None => kept.push(c),
        }
    }
    kept.truncate(5);
    let (size, scores) = ix.scores(&terms, &kept)?;
    let (echoes, passing): (Vec<_>, Vec<_>) = index::gate(&kept, &scores, size, query, demote)
        .into_iter()
        .partition(|(c, _)| index::echo(c, query));
    if !echoes.is_empty() {
        dropped.insert("echo", echoes.len());
    }
    let demoted = if demote {
        let passed = index::gate(&kept, &scores, size, query, false).len();
        passed - echoes.len() - passing.len()
    } else {
        0
    };
    if demoted > 0 {
        dropped.insert("demoted", demoted);
    }
    let lines = index::fit(passing.iter().map(|(c, _)| *c), index::FRAME.chars().count(), index::MAX_CHARS);
    let vias: serde_json::Map<String, Value> = passing
        .iter()
        .filter(|(c, _)| lines.iter().any(|(l, _)| std::ptr::eq(*l, *c)))
        .map(|(c, via)| (c.address.clone(), json!(via)))
        .collect();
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
fn route(
    repo: &git::Repo,
    s: &Value,
    sid: &str,
    prompt: &str,
) -> Option<(String, PathBuf, Record, &'static str, String)> {
    let source = s["source"].as_str().unwrap_or("startup");
    if matches!(source, "resume" | "fork") {
        return None;
    }
    let now = now_secs();
    let usable = |identity: &str, path: &Path, r: &Record| {
        let own = !r.writers.is_empty() && r.writers.iter().all(|w| w == sid);
        !r.stale(now)
            && (!own || matches!(source, "clear" | "compact"))
            && !seen(s, &address_of(identity, path))
    };
    let dir = record::dir(&home(), &repo.identity);
    let named = turn::named_tickets(prompt, || known(&repo.identity));
    let names = |r: &Record| r.aliases.iter().any(|a| named.contains(a));
    if !named.is_empty() {
        let hit = record::live(&dir)
            .into_iter()
            .filter(|(p, r)| usable(&repo.identity, p, r) && names(r))
            .max_by_key(|(_, r)| {
                (
                    r.updated_at.clone(),
                    r.folder == repo.folder.to_string_lossy(),
                )
            });
        if let Some((path, rec)) = hit {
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
    let branch = repo.branch().filter(|b| git::is_task(b));
    let own = branch
        .as_ref()
        .map(|b| dir.join(format!("{}.md", record::stem(b))));
    let mine = || {
        let (branch, path) = (branch.as_deref()?, own.clone()?);
        let rec = Record::parse(&fs::read_to_string(&path).ok()?);
        if repo.merged_task(branch) {
            return None;
        }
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
            return None;
        };
        let foreign = named.iter().any(|t| !rec.aliases.contains(t));
        (!foreign && usable(&repo.identity, &path, &rec)).then_some((path, rec, how))
    };
    if let Some((path, rec, how)) = mine() {
        return Some((repo.identity.clone(), path, rec, how, String::new()));
    }
    if prompt.chars().count() >= PASTED_CHARS {
        return None;
    }
    let docs = turn::named_docs(prompt, &repo.folder, &user_home());
    if docs.is_empty() {
        return None;
    }
    record::live(&dir)
        .into_iter()
        .filter(|(p, _)| Some(p) != own.as_ref())
        .map(|(p, r)| (repo.identity.clone(), p, r))
        .chain(siblings(&repo.identity))
        .filter(|(identity, p, r)| usable(identity, p, r))
        .filter_map(|(identity, p, r)| {
            let text = fs::read_to_string(&p).ok()?;
            let body = text.split_once("\n---\n").map_or(text.as_str(), |(_, b)| b);
            let (typed, _) = docs
                .iter()
                .find(|(_, file)| r.names_file(body, file, &user_home()))?;
            Some((identity, p, r, typed.clone()))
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
    detach(&["capture", "--job"], Stdio::piped())?
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(job.to_string().as_bytes())?;
    Ok(())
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

/// SessionEnd: delete the session's picks, mark it ended and start the extraction worker, then return (ticket 17).
fn extract_hook() -> Result<()> {
    let input = read_input()?;
    let sid = session_id(&input)?;
    pick::end_session(&sid);
    extract::mark_ended(&sid, true)?;
    detach(&["extract", "--job"], Stdio::null())?;
    Ok(())
}

/// A child in its own process group with null output, started through the binary's own path (ticket 18).
fn detach(args: &[&str], stdin: Stdio) -> Result<std::process::Child> {
    Ok(Command::new(exe()?)
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?)
}

/// The detached writer: settle bookkeeping for the session, then the turn into its task's record. The secret scan compiles
/// before the session lock, so a prompt that waits for the lock does not wait for it, except after a turn on trunk.
fn capture_job() -> Result<()> {
    let job = read_input()?;
    let sid = session_id(&job)?;
    // ken: reads the whole transcript (p90 5 MB, max 12 MB here); read the tail if transcripts grow past ~100 MB.
    let mut data = fs::read(job["transcript_path"].as_str().unwrap_or(""))?;
    data.truncate(
        job["transcript_len"]
            .as_u64()
            .map_or(data.len(), |n| n as usize),
    );
    let Some(turn) = turn::last_turn(&data, job["last_assistant_message"].as_str().unwrap_or(""))
    else {
        return Ok(());
    };
    let repo = git::Repo::find(job["cwd"].as_str().unwrap_or(""));
    if let Some(repo) = &repo {
        extract::enqueue(&sid, job["transcript_path"].as_str().unwrap_or(""), repo)?;
    }
    let head = repo.as_ref().and_then(|r| r.branch()).unwrap_or_default();
    let scanner = git::is_task(&head).then(scan::Scanner::new);
    let (_lock, mut s) = load_session(&sid)?;
    let last = s["branch"].as_str().map(str::to_string);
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
    if let (Some(old), Some(repo)) = (last.filter(|o| !o.is_empty() && *o != branch), &repo) {
        let renamed = git::is_task(&old) && git::is_task(&branch) && !repo.has_branch(&old);
        log(json!({"event": "hop", "session": sid, "from": old, "to": branch, "renamed": renamed}));
        if renamed {
            rename(repo, &old, &branch, &mut s)?;
        }
    }
    s["branch"] = json!(branch);
    if let Some(repo) = &repo {
        s["repo"] = json!(repo.identity);
    }
    if turn.real && job["stop_hook_active"] != true {
        let turns = s["turns"].as_u64().unwrap_or(0) + 1;
        s["turns"] = json!(turns);
        if turns == 1 && git::is_task(&branch) {
            log(json!({"event": "settled", "session": sid, "branch": branch}));
        }
    }
    if let (Some(repo), Some(scanner)) = (&repo, &scanner)
        && !(branch == head && repo.merged_task(&branch))
    {
        write_record(repo, &branch, &sid, &turn, scanner, &mut s)?;
        if branch != head {
            log(json!({"event": "trunk", "session": sid, "branch": branch}));
        }
    }
    save_session(&sid, &s)?;
    detach(&["extract", "--job"], Stdio::null())?;
    Ok(())
}

/// A context window that has not seen an existing record (neither pushed nor created it) merges partially,
/// so the record's last ask and answer stay the earlier session's until the push.
fn write_record(
    repo: &git::Repo,
    branch: &str,
    sid: &str,
    turn: &turn::Turn,
    scanner: &scan::Scanner,
    s: &mut Value,
) -> Result<()> {
    let path = record::dir(&home(), &repo.identity).join(format!("{}.md", record::stem(branch)));
    let address = address_of(&repo.identity, &path);
    let existing = fs::read_to_string(&path).ok();
    let full = existing.is_none() || seen(s, &address);
    let mut rec = match &existing {
        Some(text) => Record::parse(text),
        None => Record {
            repo: repo.identity.clone(),
            branch: branch.to_string(),
            folder: repo.folder.display().to_string(),
            ..Default::default()
        },
    };
    let clean = |text: &str, section: &str| {
        let (out, rules) = scanner.redact(text);
        for rule in rules {
            log(json!({"event": "redacted", "session": sid, "rule": rule, "section": section}));
        }
        out
    };
    let mut found = turn.mine(
        &repo.folder.to_string_lossy(),
        &user_home().to_string_lossy(),
    );
    if turn.real {
        for t in turn::named_tickets(&turn.ask, || known(&repo.identity)) {
            if !found.aliases.contains(&t) {
                found.aliases.push(t);
            }
        }
    }
    found.commands = found.commands.iter().map(|c| clean(c, "command")).collect();
    let ask = if full && turn.real { clean(&turn.ask, "last_ask") } else { String::new() };
    let answer = if full { clean(&turn.answer(), "last_answer") } else { String::new() };
    rec.merge(&found, &ask, &answer, full, sid, &record::iso_ms(now_ms()));
    write_atomic(&path, &rec.render())?;
    if existing.is_none() {
        see(s, &address);
    }
    Ok(())
}

/// Ticket 12: the old ref is gone, so the branch was renamed and its record follows it.
fn rename(repo: &git::Repo, old: &str, new: &str, s: &mut Value) -> Result<()> {
    let dir = record::dir(&home(), &repo.identity);
    let (from, to) = (
        dir.join(format!("{}.md", record::stem(old))),
        dir.join(format!("{}.md", record::stem(new))),
    );
    if !from.is_file() || to.exists() {
        return Ok(());
    }
    let mut rec = Record::parse(&fs::read_to_string(&from)?);
    rec.branch = new.to_string();
    write_atomic(&to, &rec.render())?;
    fs::remove_file(&from)?;
    let (old_address, new_address) = (
        address_of(&repo.identity, &from),
        address_of(&repo.identity, &to),
    );
    if let Some(ledger) = s["ledger"].as_array_mut() {
        ledger
            .iter_mut()
            .filter(|a| **a == old_address.as_str())
            .for_each(|a| *a = json!(new_address));
    }
    Ok(())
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

fn read_input() -> Result<Value> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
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
    fs::create_dir_all(&dir)?;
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

/// Ticket 18: one line for the user's own statusline script.
fn status(sid: &str, line: &str) -> Result<()> {
    Ok(write_atomic(
        &home().join("status").join(sid),
        &format!("{line}\n"),
    )?)
}

fn log(mut event: Value) {
    event["at"] = json!(now_ms());
    let path = home().join("log").join("monot.jsonl");
    let _ = fs::create_dir_all(home().join("log"));
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{event}\n").as_bytes());
    }
}

/// Temp file, then rename: two detached writers can race on one record.
pub fn write_atomic(path: &Path, text: &(impl AsRef<[u8]> + ?Sized)) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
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
            ["PostToolUse", "SessionEnd", "SessionStart", "Stop", "UserPromptSubmit"]
        );
        assert_eq!(
            hooks["hooks"]["PostToolUse"],
            serde_json::json!([{"hooks": [{"type": "command", "command": "monot", "args": ["deliver"], "timeout": 5}]}])
        );
    }

    #[test]
    fn fnv_is_stable() {
        assert_eq!(super::fnv(""), "cbf29ce484222325");
        assert_eq!(super::fnv("a"), "af63dc4c8601ec8c");
    }
}

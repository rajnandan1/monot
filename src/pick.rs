use crate::extract::{self, Fail, Settings};
use crate::{codex, git, index, scan, turn};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// 16,000 tokens at 2.0 characters a token, the system prompt included (spec 3.3).
const MAX_INPUT: usize = 32_000;
/// Past this many memories, a request lists only those that best match the prompt and the newest turn (issue #23).
const MAX_LISTED: usize = 50;
/// `PICK_SYSTEM["strict"]` of ticket 07's prototype, quoted in spec 3.4.
const SYSTEM: &str = "You pick memories for a coding assistant (Claude Code) that is about to act on the user's prompt. \
    You get the list of memories (id, name and description), the session so far, newest turn first, and the prompt. \
    Pick at most one memory, and only one that states a fact, decision, pointer or gotcha that the assistant needs to \
    act on this prompt and that neither the prompt nor the session already contains. A memory about the same project \
    but another task, or one that only repeats what the prompt or the session says, is a wrong pick. Most prompts need \
    no memory: pick none unless you are sure. Return its id, or no id.";
const NO_TURN: &str = "(no earlier turn)";
/// `SYSTEM_FILE` of ticket 05's prototype (spec 4.1, rule 7): the system prompt of a request with named text.
const SYSTEM_FILE: &str = "You pick memories for a coding assistant (Claude Code) that is about to act on the user's \
    prompt. You get the list of memories (id, name and description), the text of the files the prompt names, the \
    session so far, newest turn first, and the prompt. Pick at most one memory, and only one that states a fact, \
    decision, pointer or gotcha that the assistant needs to act on this prompt and that neither the prompt, the named \
    files nor the session already contains. A memory about the same project but another task, or one that only repeats \
    what the prompt, the named files or the session says, is a wrong pick. Most prompts need no memory: pick none \
    unless you are sure. Return its id, or no id.";
/// The named text's cap in a request, after the secret scan (spec 4.1, rule 5).
const NAMED_CHARS: usize = 8000;
const MAX_DOC_BYTES: u64 = 262_144;
const FILE_LED_WORDS: usize = 10;
/// Twice the `claude -p` deadline: a `.running` this old belongs to a job that was killed.
const STALE: Duration = Duration::from_secs(2 * extract::DEADLINE.as_secs());

/// The prompt hook starts the job for a prompt that passed every skip rule or failed only the short rule, when picks
/// are on, the prompt has a plain `prompt_id` and the session has calls left (spec 3.2). The hook never waits for the job.
/// A short prompt gets a pick because the job reads the session: `yes` or `merge it` often starts the work.
pub fn start(input: &Value, s: &Value, toml: &str) -> crate::Result<()> {
    let on = Settings::parse(toml).ok().filter(|t| t.pick);
    let Some((id, settings)) = prompt_id(input).zip(on) else {
        return Ok(());
    };
    if s["picks"].as_u64().unwrap_or(0) >= settings.pick_cap {
        crate::log(json!({"event": "pick", "session": crate::session_id(input)?, "prompt_id": id, "memory": null,
                          "skip": "cap"}));
        return Ok(());
    }
    crate::detach(&["pick", "--job"], Stdio::piped())?
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(input.to_string().as_bytes())?;
    Ok(())
}

/// `monot pick --job`: at most one job at a time for one prompt (issue #56). `.running` marks the job until its result
/// or its end, and a second job that finds it logs the skip `running`.
pub fn job(started: u128) -> crate::Result<()> {
    let input = crate::read_input()?;
    let sid = crate::session_id(&input)?;
    let id = prompt_id(&input).ok_or("no usable prompt_id")?;
    let dir = dir(&sid);
    crate::create_private_dir(&dir)?;
    let running = dir.join(format!("{id}.running"));
    if !claim(&running, &sid)? {
        crate::log(json!({"event": "pick", "session": sid, "prompt_id": id, "memory": null, "skip": "running",
                          "ms": crate::now_ms() - started}));
        return Ok(());
    }
    let mut line = json!({"event": "pick", "session": sid, "prompt_id": id, "tokens_in": 0, "tokens_out": 0,
                          "cost": 0.0, "memory": null, "skip": null, "named_docs": 0, "named_chars": 0,
                          "named_sent": 0, "short": index::query_of(input["prompt"].as_str().unwrap_or("")) == Err("short")});
    let result = pick(&input, &sid, &mut line).unwrap_or_else(|e| {
        line["skip"] = json!("error");
        line["error"] = json!(e.to_string());
        None
    });
    if let Some(result) = result
        && let Err(e) = publish(&running, &result)
    {
        line["skip"] = json!("unpublished");
        line["error"] = json!(e.to_string());
    }
    let _ = fs::remove_file(&running);
    line["ms"] = json!(crate::now_ms() - started);
    crate::log(line);
    Ok(())
}

/// The result file's JSON, or None; `line` gets the usage, the picked memory and why it was skipped or dropped.
fn pick(input: &Value, sid: &str, line: &mut Value) -> crate::Result<Option<Value>> {
    let home = crate::home();
    if crate::codex()
        && let Some(why) = extract::kept_back(
            Path::new(input["transcript_path"].as_str().unwrap_or("")),
            &codex::home(&crate::user_home()),
        )
    {
        line["skip"] = json!(why);
        return Ok(None);
    }
    let settings = Settings::load(&home)?;
    let prompt = input["prompt"].as_str().unwrap_or("");
    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let (ix, scopes) = index::open_for(&home, &crate::user_home(), repo.as_ref())?;
    let turns = turns(input, prompt);
    let scanner = scan::Scanner::new();
    let folder = repo.as_ref().map_or_else(
        || PathBuf::from(input["cwd"].as_str().unwrap_or("")),
        |r| r.folder.clone(),
    );
    let named = named_text(prompt, &folder, &scanner, line);
    let s = crate::load_session(sid)?.1;
    let now = crate::now_ms() as i64;
    let unseen = |c: &index::Candidate| !crate::seen(&s, &c.address) && index::flag_note(c, now).is_none();
    let memories = ix.all(&scopes)?;
    line["memories"] = json!(memories.len());
    let memories: Vec<_> = memories.into_iter().filter(unseen).collect();
    let branch = repo.as_ref().and_then(git::Repo::branch);
    let memories = if memories.len() <= MAX_LISTED {
        memories
    } else {
        let task = branch.as_deref().filter(|b| git::is_task(b));
        // A turn count would lag a branch switch until the next Stop, and Codex counts a wake-up it could not parse.
        let fresh = s["picks"].as_u64().unwrap_or(0) == 0 || s["branch"].as_str() != task;
        let held = s["ledger"].as_array().map_or(0, Vec::len);
        let terms = search_terms(prompt, &turns, task.filter(|_| fresh));
        let mut best: Vec<_> = ix
            .search(&terms, &scopes, MAX_LISTED + held)?
            .into_iter()
            .filter(unseen)
            .take(MAX_LISTED)
            .collect();
        best.sort_by(|a, b| a.address.cmp(&b.address));
        best
    };
    line["listed"] = json!(memories.len());
    let Some((user, sent)) = message(&memories, &turns, prompt, &named, branch.as_deref(), &scanner) else {
        line["skip"] = json!("too_big");
        return Ok(None);
    };
    line["named_sent"] = json!(sent);
    {
        let (_lock, mut s) = crate::load_session(sid)?;
        let picks = s["picks"].as_u64().unwrap_or(0);
        if picks >= settings.pick_cap {
            line["skip"] = json!("cap");
            return Ok(None);
        }
        s["picks"] = json!(picks + 1);
        crate::save_session(sid, &s)?;
    }
    let body = json!({
        "model": settings.model,
        "messages": [{"role": "system", "content": extract::system(if sent > 0 { SYSTEM_FILE } else { SYSTEM })},
                     {"role": "user", "content": user}],
        "response_format": {"type": "json_schema", "json_schema": {"name": "pick", "strict": true, "schema":
            {"type": "object", "properties": {"ids": {"type": "array", "items": {"type": "string"}}},
             "required": ["ids"], "additionalProperties": false}}},
    });
    let mut usage = extract::Usage::default();
    let content = extract::post(&settings, &body, &mut usage);
    line["tokens_in"] = json!(usage.tokens_in);
    line["tokens_out"] = json!(usage.tokens_out);
    line["cost"] = json!(usage.cost);
    let content = content.map_err(|(Fail::Strike(e) | Fail::Stop(e))| e)?;
    let reply: Value = serde_json::from_str(&content).map_err(|_| "invalid json")?;
    let ids = reply["ids"].as_array().ok_or("invalid json")?;
    let Some((c, _)) = ids.first().and_then(Value::as_str).and_then(|id| {
        memories
            .iter()
            .zip(1..)
            .find(|(_, n)| format!("m{n}") == id)
    }) else {
        return Ok(None);
    };
    line["memory"] = json!(c.address);
    let drop = crate::drop_reason(c, sid, repo.as_ref())
        .or_else(|| index::echo(c, prompt).then_some("echo"));
    if let Some(reason) = drop {
        line["skip"] = json!(reason);
        return Ok(None);
    }
    line["identifiers"] = json!(index::identifiers(c, &recall_line(c)));
    Ok(Some(json!({"address": c.address, "file": [c.mtime, c.text_hash], "cwd": input["cwd"]})))
}

fn recall_line(c: &index::Candidate) -> String {
    index::line(c, index::MAX_CHARS - index::FRAME.chars().count() - 1)
}

/// The session's turns, task notifications aside, oldest first, without the transcript's copy of the prompt.
fn turns(input: &Value, prompt: &str) -> Vec<turn::Turn> {
    let path = Path::new(input["transcript_path"].as_str().unwrap_or(""));
    // ken: parses the whole transcript (p90 5 MB); read it from the end if pick ms grows with transcript size.
    if crate::codex() {
        let data = codex::read(path).map(|j| j.data).unwrap_or_default();
        return earlier(codex::turns(&data), &codex::marked(prompt));
    }
    earlier(turn::turns(&fs::read(path).unwrap_or_default()), prompt)
}

/// The turns before the prompt: the transcript may already hold the prompt as its last turn's ask.
fn earlier(turns: Vec<(turn::Turn, usize)>, ask: &str) -> Vec<turn::Turn> {
    let mut turns: Vec<turn::Turn> = turns
        .into_iter()
        .map(|(t, _)| t)
        .filter(|t| !turn::is_notification(&t.ask))
        .collect();
    if turns.last().is_some_and(|t| t.ask == ask) {
        turns.pop();
    }
    turns
}

/// The text of the documents that a file-led prompt names (spec 4.1): each regular file of 256 KB or less, secrets
/// redacted on the whole file, as `=== {path}` blocks in prompt order. `line` gets its documents and characters.
fn named_text(prompt: &str, folder: &Path, scanner: &scan::Scanner, line: &mut Value) -> String {
    let query = index::query_of(prompt).unwrap_or(prompt);
    let found = turn::named_paths(query);
    let words = found
        .iter()
        .fold(query.to_string(), |q, p| q.replace(p, " "));
    if words.split_whitespace().count() > FILE_LED_WORDS {
        return String::new();
    }
    let mut docs = turn::named_docs(prompt, folder, &crate::user_home());
    let mut seen = HashSet::new();
    docs.retain(|(_, path)| seen.insert(path.clone()));
    let blocks: Vec<String> = docs
        .iter()
        .filter_map(|(typed, path)| {
            fs::metadata(path)
                .ok()
                .filter(|m| m.is_file() && m.len() <= MAX_DOC_BYTES)?;
            let text = fs::read_to_string(path).ok()?;
            Some(format!("=== {typed}\n{}", scanner.redact(&text).0))
        })
        .collect();
    let text = blocks.join("\n\n");
    line["named_docs"] = json!(blocks.len());
    line["named_chars"] = json!(text.chars().count());
    text
}

/// The shortlist's search terms: the prompt's, then the newest turn's, or the branch's when the session has no pick on
/// it yet. Codex in legacy mode gives no turns, so `branch` is None later in a session, and a wake-up turn with no
/// answer holds no words of the task. Each part keeps its own cap: a long prompt never hides the branch, nor a branch ticket
/// a word of the prompt.
fn search_terms(prompt: &str, turns: &[turn::Turn], branch: Option<&str>) -> Vec<String> {
    let newest = match turns.iter().rev().find(|t| t.real || !t.events.is_empty()) {
        Some(t) => extract::short_form(t),
        None => branch.map(branch_words).unwrap_or_default(),
    };
    let mut terms = index::terms(prompt);
    for t in index::terms(&newest) {
        if !terms.iter().any(|o| o.eq_ignore_ascii_case(&t)) {
            terms.push(t);
        }
    }
    terms
}

/// A branch name's last part as search words. It stays whole too, for a ticket such as `ABC-12`, and so does an
/// identifier in it, such as `lamp_id`.
fn branch_words(branch: &str) -> String {
    let name = branch.rsplit('/').next().unwrap_or("");
    let words = name.replace(['-', '.'], " ");
    // A lowercase ticket such as `abc-12` is found by the ticket rule only in upper case.
    let tickets = turn::tickets(&name.to_ascii_uppercase()).join(" ");
    format!("{name} {tickets} {words} {}", words.replace('_', " "))
}

/// The memory list, the named text, the checked-out branch, the session's turns newest first while they fit, and the
/// prompt (notes call 6), with the characters of named text sent. None when the list, the system prompt, the branch and
/// the prompt alone pass `MAX_INPUT` characters. The named text takes at most `NAMED_CHARS` of the room they leave, and never the room of `NO_TURN`.
fn message(
    memories: &[index::Candidate],
    turns: &[turn::Turn],
    prompt: &str,
    named: &str,
    branch: Option<&str>,
    scanner: &scan::Scanner,
) -> Option<(String, usize)> {
    let list: Vec<String> = memories
        .iter()
        .zip(1..)
        .map(|(c, n)| format!("- m{n}: {}: {}", c.name, c.description))
        .collect();
    let list = list.join("\n");
    let asked = scanner.redact(prompt).0;
    let branch = branch.map_or(String::new(), |b| format!("## Git branch\n{}\n\n", scanner.redact(b).0));
    let frame = |files: &str, turns: &str| {
        let files = if files.is_empty() { String::new() } else { format!("## Named files\n{files}\n\n") };
        format!(
            "## Memories\n{list}\n\n{files}{branch}## Session so far, newest turn first\n{turns}\n\n## Prompt\n{asked}"
        )
    };
    let room_with = |system: &str, files: &str| {
        MAX_INPUT
            .checked_sub(extract::system(system).chars().count() + frame(files, "").chars().count())
            .and_then(|r| r.checked_sub(NO_TURN.chars().count()))
    };
    let mut room = room_with(SYSTEM, "")?;
    let cap = room_with(SYSTEM_FILE, " ").map_or(0, |r| (r + 1).min(NAMED_CHARS));
    let files: String = if named.is_empty() { String::new() } else { named.chars().take(cap).collect() };
    let sent = files.chars().count();
    if sent > 0 {
        room = room_with(SYSTEM_FILE, &files)?;
    }
    room += NO_TURN.chars().count();
    let mut kept: Vec<String> = vec![];
    for t in turns.iter().rev() {
        let text = scanner.redact(&extract::short_form(t)).0;
        let need = text.chars().count() + if kept.is_empty() { 0 } else { 2 };
        if need > room {
            if kept.is_empty() {
                kept.push(text.chars().take(room).collect());
            }
            break;
        }
        room -= need;
        kept.push(text);
    }
    let turns = if kept.is_empty() { NO_TURN.into() } else { kept.join("\n\n") };
    Some((frame(&files, &turns), sent))
}

/// `monot deliver`, the tool hook: the rules that the call brings, the turn's pick and the memories for a grep of past
/// transcripts, in one answer. A pick waits for a call that succeeds.
pub fn deliver(started: u128) -> crate::Result<()> {
    let input = crate::read_input()?;
    let sid = crate::session_id(&input)?;
    let event = input["hook_event_name"].as_str().unwrap_or("PostToolUse");
    // The search comes first: a hook that runs out of time in it has not yet used up the rule or the pick.
    let grep = crate::grep::due(&input, &sid, started);
    let rules = crate::rules::due(&input, &sid);
    let pick = if event == "PostToolUseFailure" { Ok(None) } else { take_pick(&input, &sid) };
    let given = [rules.as_ref(), pick.as_ref().ok().and_then(Option::as_ref), grep.as_ref().ok().and_then(Option::as_ref)];
    let texts: Vec<&str> = given.iter().flatten().map(|(text, _)| text.as_str()).collect();
    if !texts.is_empty() {
        println!("{}", json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": texts.join("\n")}}));
    }
    for (_, line) in given.into_iter().flatten() {
        let mut line = line.clone();
        line["ms"] = json!(crate::now_ms() - started);
        crate::log(line);
    }
    pick.and(grep).map(drop)
}

/// The rename to `.taken` lets one of parallel tool calls take the pick (spec 3.7).
fn take_pick(input: &Value, sid: &str) -> crate::Result<Option<(String, Value)>> {
    let Some(id) = prompt_id(input) else {
        return Ok(None);
    };
    if !input["agent_id"].is_null() || !extract::picks_on(&crate::home()) {
        return Ok(None);
    }
    let dir = dir(sid);
    let taken = dir.join(format!("{id}.taken"));
    if fs::rename(dir.join(format!("{id}.json")), &taken).is_err() {
        return Ok(None);
    }
    let pick = take(&taken, sid, id);
    let _ = fs::remove_file(&taken);
    pick
}

/// The taken pick goes to the session as its memory reads now, unless the session ledger already holds the memory, or
/// the memory was flagged, changed or deleted after the model saw it.
fn take(taken: &Path, sid: &str, id: &str) -> crate::Result<Option<(String, Value)>> {
    let result: Value = serde_json::from_str(&fs::read_to_string(taken)?)?;
    let address = result["address"].as_str().ok_or("no address in the pick")?;
    // The lock comes first: a flag that lands while the hook waits for it still counts.
    let (_lock, mut s) = crate::load_session(sid)?;
    // The repo of the prompt: the tool call can run in another one.
    let repo = git::Repo::find(result["cwd"].as_str().unwrap_or(""));
    let (ix, scopes) = index::open_for(&crate::home(), &crate::user_home(), repo.as_ref())?;
    let memory = ix.all(&scopes)?.into_iter().find(|c| c.address == address);
    let dropped = |reason: &str| {
        crate::log(json!({"event": "pick_drop", "session": sid, "prompt_id": id, "memory": address, "reason": reason}));
        Ok(None)
    };
    let c = match memory {
        _ if crate::seen(&s, address) => return dropped("ledger"),
        None => return dropped("deleted"),
        Some(c) if result["file"] != json!([c.mtime, c.text_hash]) => return dropped("changed"),
        Some(c) if index::flag_note(&c, crate::now_ms() as i64).is_some() => return dropped("flagged"),
        Some(c) => c,
    };
    crate::see(&mut s, address);
    crate::save_session(sid, &s)?;
    let text = format!("{}\n{}", crate::said(index::FRAME), recall_line(&c));
    let line = json!({"event": "deliver", "session": sid, "prompt_id": id, "memory": address, "chars": text.chars().count()});
    Ok(Some((text, line)))
}

/// The Stop hook drops what the turn left (spec 3.8). `.running` goes first: a job that publishes meanwhile leaves a
/// `.json` for the second pass, and a job that publishes later finds no `.running` and logs the skip `unpublished`.
pub fn end_turn(sid: &str) {
    let dir = dir(sid);
    let files = |ext: &str| -> Vec<(String, PathBuf)> {
        fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == ext))
            .map(|p| (p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), p))
            .collect()
    };
    for (id, path) in files("running") {
        if fs::remove_file(&path).is_ok() {
            crate::log(json!({"event": "pick_drop", "session": sid, "prompt_id": id, "memory": null, "reason": "late"}));
        }
    }
    for (id, path) in files("json") {
        let result: Value = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        if fs::remove_file(&path).is_ok() {
            crate::log(json!({"event": "pick_drop", "session": sid, "prompt_id": id, "memory": result["address"],
                              "reason": "no_tool_call"}));
        }
    }
}

/// The SessionEnd hook deletes the session's picks (spec 3.8).
pub fn end_session(sid: &str) {
    let _ = fs::remove_dir_all(dir(sid));
}

/// A session's pick results: `<prompt_id>.running` while the job works, then `.json`, then `.taken` in the tool hook.
fn dir(sid: &str) -> PathBuf {
    crate::home().join("picks").join(sid)
}

/// Creates the job's `.running`, or false while another job holds one that is not `STALE`. The session lock keeps a
/// second job from removing the marker that the first one created in place of a stale one.
fn claim(running: &Path, sid: &str) -> crate::Result<bool> {
    match fs::File::create_new(running) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        created => return Ok(created.map(|_| true)?),
    }
    let _lock = crate::load_session(sid)?;
    let age = fs::metadata(running).and_then(|m| m.modified()).map(|t| t.elapsed().unwrap_or_default());
    if !age.is_ok_and(|a| a > STALE) {
        return Ok(false);
    }
    let _ = fs::remove_file(running);
    Ok(fs::File::create_new(running).is_ok())
}

/// Codex hook input has no `prompt_id`; its `turn_id` names the prompt's turn.
pub(crate) fn prompt_id(input: &Value) -> Option<&str> {
    let key = if crate::codex() {
        "turn_id"
    } else {
        "prompt_id"
    };
    input[key].as_str().filter(|id| crate::plain(id))
}

/// The result goes into `.running`, opened without create, which then becomes `.json`: a `.running` that the Stop or
/// SessionEnd hook removed makes the open or the rename fail, so a late job writes nothing (notes call 7).
fn publish(running: &Path, result: &Value) -> std::io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .open(running)?
        .write_all(result.to_string().as_bytes())?;
    fs::rename(running, running.with_extension("json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shortlist_searches_the_branch_until_a_turn_with_words() {
        let real = |ask: &str| turn::Turn { ask: ask.into(), real: true, answered: true, ..Default::default() };
        let wake = turn::Turn { ask: "wake".into(), ..Default::default() };
        let has = |t: &[String], w: &str| t.iter().any(|x| x.eq_ignore_ascii_case(w));
        let b = Some("someone/fix-zebra-lamps");
        assert!(has(&search_terms("add the retry", &[], b), "zebra"));
        assert!(has(&search_terms("add the retry", &[wake], b), "zebra"), "a wake-up turn holds no task words");
        let checked = turn::Turn { events: vec![turn::Event::Text("TID-142 still fails".into())], ..Default::default() };
        let t = search_terms("what now", &[checked], b);
        assert!(has(&t, "TID-142") && !has(&t, "zebra"), "a wake-up turn's answer is the newest turn: {t:?}");
        let later = search_terms("add the retry", &[real("move the export")], b);
        assert!(has(&later, "export") && !has(&later, "zebra"));
        assert!(!has(&search_terms("add the retry", &[], None), "zebra"), "later in a session with no turns");
        let long: String = (0..45).map(|i| format!("word{i} ")).collect();
        let t = search_terms(&long, &[], b);
        assert!(has(&t, "zebra") && has(&t, "word39"), "neither part crowds out the other");
        let t = search_terms("x", &[], Some("abc-12-empty-rows"));
        assert!(has(&t, "ABC-12"), "a lowercase ticket is searched as a ticket: {t:?}");
    }

    #[test]
    fn a_request_names_the_branch_only_when_there_is_one() {
        let scanner = scan::Scanner::new();
        let ask = |branch| message(&[], &[], "add the retry", "", branch, &scanner).unwrap().0;
        assert!(ask(Some("tid-142-retry-jitter")).contains("## Git branch\ntid-142-retry-jitter\n\n## Session so far"));
        assert!(!ask(None).contains("## Git branch"), "a detached HEAD sends no branch");
    }

    #[test]
    fn a_codex_prompt_that_the_transcript_holds_marked_is_not_an_earlier_turn() {
        let prompt = "# Context from my IDE setup:\n\n## My request for Codex:\nadd the CSV header";
        let line = |id: &str, item: Value| {
            json!({"timestamp": "2026-01-05T10:00:01.000Z", "type": "event_msg",
                   "payload": {"type": "item_completed", "turn_id": id, "item": item}})
            .to_string()
        };
        let data = [
            json!({"type": "session_meta", "payload": {"history_mode": "paginated"}}).to_string(),
            line("t1", json!({"type": "UserMessage", "content": [{"type": "text", "text": "make the export retry"}]})),
            line("t2", json!({"type": "UserMessage", "content": [{"type": "text", "text": prompt}]})),
        ]
        .join("\n")
            + "\n";
        let asks = |ask: &str| -> Vec<String> {
            earlier(codex::turns(data.as_bytes()), ask)
                .into_iter()
                .map(|t| t.ask)
                .collect()
        };
        assert_eq!(asks(&codex::marked(prompt)), ["make the export retry"]);
        assert_eq!(
            asks(prompt).len(),
            2,
            "the hook's prompt alone does not match the marked ask"
        );
    }
}

use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

/// One turn of a transcript: the prompt that opened it and what the assistant did after it.
#[derive(Default)]
pub struct Turn {
    /// The prompt as the UserPromptSubmit hook sees it; a slash command is its name plus arguments.
    pub ask: String,
    /// False for a task notification, which is not a prompt.
    pub real: bool,
    /// The prompt is not the person's own words: its line's `origin` is not the person, or Orca typed it.
    pub relayed: bool,
    pub events: Vec<Event>,
    /// The `timestamp` of the prompt line in ms since 1970, 0 when it has none.
    pub at: i64,
    /// The `gitBranch` as the turn's last user or assistant line left it.
    pub branch: String,
    pub prompt_id: String,
    /// An assistant line follows the prompt; a built-in command such as `/model` gets none.
    pub answered: bool,
    /// The `message.model` of the first assistant message that names a model, `<synthetic>` aside.
    pub model: String,
    /// The `usage` of each assistant message, counted once per message: cache reads, and all input tokens.
    pub cache_read: u64,
    pub input_tokens: u64,
}

pub enum Event {
    Text(String),
    Tool(String, Value),
    /// A Bash command and the first 4000 characters of its stdout.
    Output(String, String),
}

/// Identifiers found in a turn, each list newest first.
#[derive(Default)]
pub struct Found {
    pub aliases: Vec<String>,
    pub tickets: Vec<String>,
    pub prs: Vec<String>,
    pub commits: Vec<String>,
    pub paths: Vec<String>,
    pub commands: Vec<String>,
}

const NOT_A_PROMPT: [&str; 5] = [
    "<local-command-stdout>",
    "<local-command-caveat>",
    "<system-reminder>",
    "<bash-input>",
    "This session is being continued from a previous conversation",
];
const CMD_VERBS: [&str; 25] = [
    "git", "gh", "pnpm", "npm", "yarn", "bun", "cargo", "make", "pytest", "python", "python3",
    "uv", "go", "docker", "kubectl", "helm", "orca", "ruff", "mypy", "tsc", "node", "deno", "just",
    "railway", "linear",
];

pub(crate) static TICKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[A-Z]{2,5}-\d{2,5}\b").unwrap());
pub(crate) static LOWER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[a-z]{2,5}-\d{2,5}\b").unwrap());
static PR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\bPR\s*#?|pull/|#)(\d{2,6})\b").unwrap());
static GH_PR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bgh pr \w+ (\d{2,6})\b").unwrap());
static PULL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"pull/(\d+)").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\w-]+").unwrap());
static PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:~/|/)?(?:[\w.@-]+/)+[\w.@-]*[A-Za-z][\w.@-]*\.[A-Za-z]\w{0,7}(?::\d+(?:-\d+)?)?",
    )
    .unwrap()
});
pub(crate) static LINE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":\d+(?:-\d+)?$").unwrap());
static AT_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@[\w.-]*[A-Za-z][\w.-]*\.[A-Za-z]\w{0,7}(?::\d+(?:-\d+)?)?$").unwrap());

pub fn is_notification(prompt: &str) -> bool {
    prompt.contains("<task-notification>")
}

/// The first words of the prompts that Orca types into a session: a coordinator's brief and a hand-over.
const RELAYED: [&str; 2] = ["Please carry out this task from my Orca coordinator", "Continue work from the prior Orca session"];

fn relayed(prompt: &Value, ask: &str) -> bool {
    let first = ask.trim_start().lines().next().unwrap_or("");
    prompt["origin"]["kind"].as_str().is_some_and(|k| k != "human")
        || RELAYED.iter().any(|p| first.starts_with(p))
        || first.starts_with("You have ") && first.contains(" orchestration message")
}

/// A prompt as its parts in order, each with whether it was pasted: Claude Code wraps pasted text in
/// `<pasted_content id="…">` and `</pasted_content id="…">`. A block with no end runs to the end of the prompt.
pub fn pasted(ask: &str) -> Vec<(bool, &str)> {
    let mut out = vec![];
    let mut rest = ask;
    while let Some(start) = rest.find("<pasted_content")
        && let Some(open) = rest[start..].find('>')
    {
        out.push((false, &rest[..start]));
        let body = &rest[start + open + 1..];
        let Some(close) = body.find("</pasted_content") else {
            out.push((true, body));
            return out;
        };
        out.push((true, &body[..close]));
        rest = body[close..].find('>').map_or("", |i| &body[close + i + 1..]);
    }
    out.push((false, rest));
    out
}

pub fn tickets(text: &str) -> Vec<String> {
    TICKET
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

/// The tickets a prompt names (issue 14): its upper-case tickets, then each lower-case form, such as `abc-12` in
/// `handoff-abc-12.md`, whose upper-case form is in `known`. `known` runs only when the prompt holds such a form.
pub fn named_tickets(prompt: &str, known: impl FnOnce() -> HashSet<String>) -> Vec<String> {
    let mut out = tickets(prompt);
    if !LOWER.is_match(prompt) {
        return out;
    }
    let known = known();
    for t in LOWER.find_iter(prompt).map(|m| m.as_str().to_uppercase()) {
        if known.contains(&t) && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// The prompt a transcript line carries, or None when it is not a prompt line.
fn prompt_of(line: &Value) -> Option<String> {
    if line["type"] != "user" || line["isMeta"] == true {
        return None;
    }
    let text = match &line["message"]["content"] {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            if blocks.iter().any(|b| b["type"] == "tool_result") {
                return None;
            }
            let texts: Vec<&str> = blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect();
            texts.join("\n")
        }
        _ => return None,
    };
    if text.trim().is_empty() {
        return None;
    }
    if text.contains("<command-name>") {
        let name = between(&text, "<command-name>", "</command-name>").unwrap_or("/?");
        let args = between(&text, "<command-args>", "</command-args>").unwrap_or("");
        return Some(
            format!("{} {}", name.trim(), args.trim())
                .trim()
                .to_string(),
        );
    }
    if !is_notification(&text)
        && NOT_A_PROMPT
            .iter()
            .any(|p| text.trim_start().starts_with(p))
    {
        return None;
    }
    Some(text)
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    Some(&text[start..start + text[start..].find(close)?])
}

/// The last turn in a transcript's bytes. `last_message` is the Stop hook's `last_assistant_message`,
/// which the transcript may not hold yet because Claude Code writes it asynchronously.
pub fn last_turn(transcript: &[u8], last_message: &str) -> Option<Turn> {
    let mut tail = vec![];
    for raw in transcript.split(|&b| b == b'\n').rev() {
        let Ok(line) = serde_json::from_slice::<Value>(raw) else {
            continue;
        };
        if line["isSidechain"] == true {
            continue;
        }
        let Some(ask) = prompt_of(&line) else {
            tail.push(line);
            continue;
        };
        tail.reverse();
        let mut turn = Turn::new(&line, ask, &tail);
        let last = last_message.trim();
        if !last.is_empty()
            && !turn
                .events
                .iter()
                .any(|e| matches!(e, Event::Text(t) if t.trim() == last))
        {
            turn.events.push(Event::Text(last.to_string()));
        }
        return Some(turn);
    }
    None
}

/// Every turn of a transcript, oldest first, each with the byte offset just past its last line (ticket 17's cursor).
pub fn turns(transcript: &[u8]) -> Vec<(Turn, usize)> {
    let mut out: Vec<(Turn, usize)> = vec![];
    let mut open: Option<(Value, String, usize)> = None;
    let mut lines = vec![];
    let mut at = 0;
    for raw in transcript.split_inclusive(|&b| b == b'\n') {
        at += raw.len();
        let Ok(line) = serde_json::from_slice::<Value>(raw) else {
            continue;
        };
        if line["isSidechain"] == true {
            continue;
        }
        match prompt_of(&line) {
            Some(ask) => {
                if let Some((prompt, ask, end)) = open.replace((line, ask, at)) {
                    out.push((Turn::new(&prompt, ask, &lines), end));
                }
                lines.clear();
            }
            None => {
                if let Some((_, _, end)) = open.as_mut() {
                    *end = at;
                    lines.push(line);
                }
            }
        }
    }
    if let Some((prompt, ask, end)) = open {
        out.push((Turn::new(&prompt, ask, &lines), end));
    }
    out
}

/// Each prompt queued while a turn ran, as its enqueue line's time in ms and the hash of its text, as the harness's
/// `scan` keeps them.
pub fn queued(transcript: &[u8]) -> Vec<(i64, String)> {
    transcript
        .split(|&b| b == b'\n')
        .filter_map(|raw| serde_json::from_slice::<Value>(raw).ok())
        .filter(|line| line["type"] == "queue-operation" && line["operation"] == "enqueue")
        .filter_map(|line| {
            let at = line["timestamp"].as_str().and_then(ms_of)?;
            Some((at, crate::fnv(line["content"].as_str().unwrap_or(""))))
        })
        .collect()
}

/// An ISO 8601 UTC time such as `2026-01-10T08:00:01.250Z` in ms since 1970.
pub(crate) fn ms_of(time: &str) -> Option<i64> {
    let secs = crate::record::parse_iso(time)? as i64;
    let frac = time.get(19..).and_then(|f| f.strip_prefix('.')).unwrap_or("");
    let digits: String = frac.chars().take_while(char::is_ascii_digit).chain("000".chars()).take(3).collect();
    Some(secs * 1000 + digits.parse::<i64>().ok()?)
}

/// When a transcript's last turn ended: the `timestamp` of its last user or assistant line that has one, in ms since
/// 1970. A cut first or last line does not parse and is passed over.
pub fn last_time(transcript: &[u8]) -> Option<i64> {
    transcript
        .split(|&b| b == b'\n')
        .rev()
        .filter_map(|raw| serde_json::from_slice::<Value>(raw).ok())
        .filter(|line| line["type"] == "user" || line["type"] == "assistant")
        .find_map(|line| line["timestamp"].as_str().and_then(ms_of))
}

impl Turn {
    /// A turn from its prompt line, the prompt it carries and the transcript lines after it, in order.
    fn new(prompt: &Value, ask: String, lines: &[Value]) -> Turn {
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let mut turn = Turn {
            real: !is_notification(&ask),
            relayed: relayed(prompt, &ask),
            ask,
            events: vec![],
            at: prompt["timestamp"].as_str().and_then(ms_of).unwrap_or(0),
            branch: text(&prompt["gitBranch"]),
            prompt_id: text(&prompt["promptId"]),
            answered: false,
            ..Default::default()
        };
        let mut tools: HashMap<String, (String, Value)> = HashMap::new();
        let mut messages = HashSet::new();
        for line in lines {
            let spoken = (line["type"] == "user" || line["type"] == "assistant") && line["isApiErrorMessage"] != true;
            if spoken && let Some(b) = line["gitBranch"].as_str().filter(|b| !b.is_empty()) {
                turn.branch = b.to_string();
            }
            turn.answered |= spoken && line["type"] == "assistant";
            if spoken && line["type"] == "assistant" {
                turn.count_message(line, &mut messages);
            }
            let Some(blocks) = line["message"]["content"].as_array() else {
                continue;
            };
            if line["type"] == "assistant" && line["isApiErrorMessage"] != true {
                for b in blocks {
                    if b["type"] == "text" && b["text"].as_str().is_some_and(|t| !t.is_empty()) {
                        turn.events
                            .push(Event::Text(b["text"].as_str().unwrap().to_string()));
                    } else if b["type"] == "tool_use" {
                        let (name, input) = (
                            b["name"].as_str().unwrap_or("").to_string(),
                            b["input"].clone(),
                        );
                        tools.insert(
                            b["id"].as_str().unwrap_or("").to_string(),
                            (name.clone(), input.clone()),
                        );
                        turn.events.push(Event::Tool(name, input));
                    }
                }
            } else if line["type"] == "user" {
                for b in blocks.iter().filter(|b| b["type"] == "tool_result") {
                    let Some((name, input)) =
                        b["tool_use_id"].as_str().and_then(|id| tools.get(id))
                    else {
                        continue;
                    };
                    let result = &line["toolUseResult"];
                    let out = result["stdout"].as_str().or(result.as_str()).unwrap_or("");
                    if name == "Bash" && !out.is_empty() {
                        let cmd = input["command"].as_str().unwrap_or("").to_string();
                        turn.events
                            .push(Event::Output(cmd, out.chars().take(4000).collect()));
                    }
                }
            }
        }
        turn
    }

    /// Claude Code writes one line per content block, each repeating its message's `usage`, so a message counts once,
    /// by its first line.
    fn count_message(&mut self, line: &Value, messages: &mut HashSet<String>) {
        let message = &line["message"];
        let id = [&message["id"], &line["requestId"], &line["uuid"]].into_iter().find_map(Value::as_str).unwrap_or("");
        if !messages.insert(id.to_string()) {
            return;
        }
        if let Some(model) = message["model"].as_str().filter(|m| !m.is_empty() && *m != "<synthetic>")
            && self.model.is_empty()
        {
            self.model = model.to_string();
        }
        let usage = |k: &str| message["usage"][k].as_u64().unwrap_or(0);
        let read = usage("cache_read_input_tokens");
        self.cache_read += read;
        self.input_tokens += usage("input_tokens") + usage("cache_creation_input_tokens") + read;
    }

    /// The last text block, or the last two when the last is too short to carry the state.
    pub fn answer(&self) -> String {
        let texts: Vec<&str> = self
            .events
            .iter()
            .filter_map(|e| {
                if let Event::Text(t) = e {
                    Some(t.as_str())
                } else {
                    None
                }
            })
            .collect();
        match texts.as_slice() {
            [] => String::new(),
            [.., last] if last.chars().count() > 40 => last.to_string(),
            [.., before, last] => format!("{before}\n{last}"),
            [only] => only.to_string(),
        }
    }

    pub fn mine(&self, folder: &str, home: &str) -> Found {
        let mut f = Found::default();
        if self.real {
            f.aliases = tickets(&self.ask);
        }
        let path = |p: &str| norm_path(p, folder, home);
        for e in &self.events {
            match e {
                Event::Tool(name, input) => {
                    f.paths.extend(
                        ["file_path", "notebook_path"]
                            .iter()
                            .filter_map(|k| input[*k].as_str())
                            .filter_map(path),
                    );
                    if name != "Bash" {
                        continue;
                    }
                    let cmd = input["command"].as_str().unwrap_or("");
                    f.paths.extend(paths_in(cmd).into_iter().filter_map(path));
                    f.prs.extend(
                        GH_PR
                            .captures_iter(cmd)
                            .chain(PULL.captures_iter(cmd))
                            .map(|c| c[1].to_string()),
                    );
                    f.commits.extend(commits_in(cmd).map(str::to_string));
                    let first = cmd.trim().lines().next().unwrap_or("");
                    let verb = first
                        .split(' ')
                        .next()
                        .unwrap_or("")
                        .rsplit('/')
                        .next()
                        .unwrap_or("");
                    if CMD_VERBS.contains(&verb) {
                        f.commands.push(first.to_string());
                    }
                }
                Event::Output(cmd, out) => {
                    if cmd.contains("gh pr") || cmd.contains("git push") {
                        f.prs
                            .extend(PULL.captures_iter(out).map(|c| c[1].to_string()));
                    }
                    if cmd.starts_with("git commit")
                        || cmd.contains("git rev-parse")
                        || cmd.starts_with("git log")
                    {
                        f.commits
                            .extend(commits_in(out).take(3).map(str::to_string));
                    }
                }
                Event::Text(text) => {
                    f.tickets.extend(tickets(text));
                    f.prs.extend(prs_in(text).into_iter().map(|(_, p)| p));
                    f.commits.extend(commits_in(text).map(str::to_string));
                    f.paths.extend(paths_in(text).into_iter().filter_map(path));
                }
            }
        }
        for list in [
            &mut f.aliases,
            &mut f.tickets,
            &mut f.prs,
            &mut f.commits,
            &mut f.paths,
            &mut f.commands,
        ] {
            newest_first(list);
        }
        f
    }
}

/// Reverses a list in the order found and keeps each item's latest occurrence.
fn newest_first(list: &mut Vec<String>) {
    list.reverse();
    let mut seen = std::collections::HashSet::new();
    list.retain(|x| seen.insert(x.clone()));
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub(crate) fn prs_in(text: &str) -> Vec<(usize, String)> {
    let mut out = vec![];
    for c in PR.captures_iter(text).chain(GH_PR.captures_iter(text)) {
        let whole = c.get(0).unwrap();
        let bare_hash = c.get(2).is_some() && &c[1] == "#";
        if bare_hash
            && text[..whole.start()]
                .chars()
                .next_back()
                .is_some_and(|b| is_word(b) || b == '/')
        {
            continue;
        }
        out.push((whole.start(), c[c.len() - 1].to_string()));
    }
    out
}

/// Tokens of 7 to 40 hex characters with at least one letter and one digit, not part of a longer word.
pub(crate) fn commits_in(text: &str) -> impl Iterator<Item = &str> {
    WORD.find_iter(text).map(|m| m.as_str()).filter(|t| {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        (7..=40).contains(&t.len())
            && t.bytes().all(hex)
            && t.bytes().any(|b| b.is_ascii_digit())
            && t.bytes().any(|b| b.is_ascii_alphabetic())
    })
}

/// Path-like tokens that are not the tail of a longer token (a URL, a glob, an expansion such as `"$d"/x.py`): not after
/// a word character, one of `/:@$.-})]` or a closing quote, an absolute one not after `*`; not before a word character or `/`.
/// A Claude Code `@` mention such as `@docs/plan.md` comes back without its `@`.
pub(crate) fn paths_in(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut at = 0;
    while let Some(m) = PATH.find_at(text, at) {
        let next = |s: &str| text[m.start() + s.len()..].chars().next();
        let free_after = |s: &str| next(s).is_none_or(|c| !is_word(c) && c != '/');
        let mut s = m.as_str();
        if !free_after(s) && LINE_SUFFIX.is_match(s) {
            s = &s[..LINE_SUFFIX.find(s).unwrap().start()];
        }
        let joins = |c: char| is_word(c) || "})".contains(c);
        let mut before = text[..m.start()].chars().rev();
        let free_before = match (before.next(), before.next()) {
            (None, _) => true,
            (Some('"' | '\''), Some(c)) => !joins(c),
            (Some('*'), _) => !s.starts_with('/'),
            (Some(c), _) => !joins(c) && !"/:@$.-]".contains(c),
        };
        if free_before && free_after(s) {
            out.push(s.strip_prefix('@').unwrap_or(s));
            at = m.start() + s.len();
        } else {
            at = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

/// A path relative to the worktree root, `~/`-relative under home, or None for noise.
pub(crate) fn norm_path(raw: &str, folder: &str, home: &str) -> Option<String> {
    let p = raw.trim().trim_matches(|c| "`'\"(),;:".contains(c));
    let p = LINE_SUFFIX.replace(p, "");
    let noise = [
        "://",
        "node_modules",
        "/tmp/",
        "/.claude/",
        "scratchpad",
        "..",
    ];
    if noise.iter().any(|x| p.contains(x)) || p.starts_with("origin/") {
        return None;
    }
    let mut p = match p.strip_prefix("~/") {
        Some(rest) => format!("{home}/{rest}"),
        None => p.to_string(),
    };
    if let Some(rest) = p
        .strip_prefix(folder)
        .and_then(|r| r.strip_prefix('/'))
        .filter(|_| !folder.is_empty())
    {
        p = rest.to_string();
    } else if let Some(rest) = p
        .strip_prefix(home)
        .and_then(|r| r.strip_prefix('/'))
        .filter(|_| !home.is_empty())
    {
        p = format!("~/{rest}");
    }
    let p = p.strip_prefix("./").unwrap_or(&p);
    (!p.is_empty()).then(|| p.to_string())
}

/// A file whose name ends in `.md`, `.txt`, `.rst`, `.org` or `.adoc`, in any letter case.
pub(crate) fn is_doc(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["md", "txt", "rst", "org", "adoc"].iter().any(|d| e.eq_ignore_ascii_case(d)))
}

/// The paths a prompt names, in prompt order: those of `paths_in`, and the `@` mentions of a file with no folder, such
/// as `@notes.md`, which `paths_in` leaves out.
pub(crate) fn named_paths(text: &str) -> Vec<&str> {
    let mut out = paths_in(text);
    out.extend(
        text.split_whitespace()
            .map(|t| {
                t.trim_start_matches(|c| "`'\"()[]<>,;:!?*".contains(c))
                    .trim_end_matches(|c| "`'\"()[]<>,;:!?*.".contains(c))
            })
            .filter(|t| AT_FILE.is_match(t)),
    );
    out.sort_by_key(|p| p.as_ptr() as usize);
    out
}

/// The documents a prompt names by an absolute, `~/`, relative or `@` path: each as typed without its `@` and line
/// number, and resolved against `folder`.
pub(crate) fn named_docs(prompt: &str, folder: &Path, home: &Path) -> Vec<(String, PathBuf)> {
    named_paths(prompt)
        .into_iter()
        .map(|p| LINE_SUFFIX.replace(p.strip_prefix('@').unwrap_or(p), "").into_owned())
        .filter(|p| is_doc(p))
        .map(|p| {
            let full = resolve(&p, folder, home);
            (p, full)
        })
        .collect()
}

/// One spelling per file: `~/` is the home, a relative path sits in `folder`, `.` and `..` are gone, and macOS
/// `/private/tmp` and `/private/var` are `/tmp` and `/var`.
pub(crate) fn resolve(path: &str, folder: &Path, home: &Path) -> PathBuf {
    let joined = match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => folder.join(path),
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    for alias in ["/private/tmp", "/private/var"] {
        if let Ok(rest) = out.strip_prefix(alias) {
            return Path::new(&alias["/private".len()..]).join(rest);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(v: &[Value]) -> Vec<u8> {
        v.iter()
            .map(|l| l.to_string() + "\n")
            .collect::<String>()
            .into_bytes()
    }

    #[test]
    fn pasted_blocks_and_relayed_prompts() {
        let ask = "Read this:\n<pasted_content id=\"a1b2\">\nline one\n</pasted_content id=\"a1b2\">\nthen <pasted_content>two</pasted_content> end";
        assert_eq!(pasted(ask), [(false, "Read this:\n"), (true, "\nline one\n"), (false, "\nthen "), (true, "two"), (false, " end")]);
        assert_eq!(pasted("a <pasted_content id=\"x\">cut"), [(false, "a "), (true, "cut")]);
        assert_eq!(pasted("plain"), [(false, "plain")]);
        let origin = |kind: &str| json!({"type": "user", "origin": {"kind": kind}});
        assert!(!relayed(&origin("human"), "Give times in IST"));
        assert!(!relayed(&json!({"type": "user"}), "You have two options"));
        assert!(relayed(&origin("peer"), "Give times in IST"));
        assert!(relayed(&json!({}), "You have 1 orchestration message. Run `orca orchestration check`."));
        assert!(relayed(&json!({}), "Please carry out this task from my Orca coordinator by following the brief I pasted below."));
        assert!(relayed(&json!({}), "Continue work from the prior Orca session using the context below."));
    }

    #[test]
    fn named_docs_resolve_to_one_spelling() {
        let (folder, home) = (Path::new("/w/app"), Path::new("/h"));
        let docs = named_docs(
            "read /private/tmp/a.md, ~/n/b.TXT:3 and @docs/../c.org then src/x.rs, d.md, (@f.rst) and ./e.adoc",
            folder,
            home,
        );
        let got: Vec<(&str, &Path)> = docs.iter().map(|(t, p)| (t.as_str(), p.as_path())).collect();
        assert_eq!(
            got,
            [
                ("/private/tmp/a.md", Path::new("/tmp/a.md")),
                ("~/n/b.TXT", Path::new("/h/n/b.TXT")),
                ("docs/../c.org", Path::new("/w/app/c.org")),
                ("f.rst", Path::new("/w/app/f.rst")),
                ("./e.adoc", Path::new("/w/app/e.adoc")),
            ]
        );
    }

    #[test]
    fn miners() {
        let text = "PR #345 at abc1234 in /w/app/src/export.py:12, see $HOME/x/y.py and a#99 or deadbeefcafe0000000000000000000000000000000";
        assert_eq!(prs_in(text), [(0, "345".to_string())]);
        assert_eq!(commits_in(text).collect::<Vec<_>>(), ["abc1234"]);
        assert_eq!(paths_in(text), ["/w/app/src/export.py:12"]);
        assert_eq!(
            norm_path("/w/app/src/export.py:12", "/w/app", "/h").as_deref(),
            Some("src/export.py")
        );
        assert_eq!(
            norm_path("~/notes/a.md", "/w/app", "/h").as_deref(),
            Some("~/notes/a.md")
        );
        assert_eq!(norm_path("../up/a.py", "/w/app", "/h"), None);
        assert_eq!(
            paths_in("see a/b.c:12x and `docs/x.md`."),
            ["a/b.c", "docs/x.md"]
        );
        assert_eq!(
            paths_in("update @docs/plan.md and node_modules/@types/a.ts"),
            ["docs/plan.md", "node_modules/@types/a.ts"]
        );
        assert_eq!(tickets("ABC-12 and abc-12 and ABCDEF-1"), ["ABC-12"]);
    }

    #[test]
    fn a_lower_case_ticket_counts_only_when_a_record_has_it() {
        let known = || HashSet::from(["ABC-12".to_string(), "QRS-56".to_string()]);
        assert_eq!(
            named_tickets("read docs/handoff-abc-12.md for DEF-34, then qrs-56", known),
            ["DEF-34", "ABC-12", "QRS-56"]
        );
        let none = named_tickets("see standup-oct-05.md, utf-16, sha-256, xyz-99, Abc-12", known);
        assert!(
            none.is_empty(),
            "a false shape, an unknown form and a mixed-case form are no tickets"
        );
        assert_eq!(
            named_tickets("ABC-12 only", || panic!("read without a lower-case form")),
            ["ABC-12"]
        );
    }

    #[test]
    fn the_tail_of_a_longer_token_is_not_a_path() {
        for text in [
            r#"cat "$d"/.cache/log/app.jsonl"#,
            "cat ${d}/.cache/log/app.jsonl $(pwd)/src/a.py $d/.cache/log/app.jsonl",
            "open(f'{root}/src/a.py')",
            "ls src/app/[id]/team/route.ts src/app/(group)/team/page.tsx ~/x/*/hooks/hooks.json",
            "curl https://example.com/owner/repo.git s3://my-bucket/dir/a.html",
            "git show origin/main:.github/workflows/ci.yml origin/main:api-docs/search/a.mdx",
        ] {
            assert!(paths_in(text).is_empty(), "{text}: {:?}", paths_in(text));
        }
        assert_eq!(
            paths_in(r#"cat "/w/app/a.py" 'src/b.py' ("src/c.py") **src/d.py** x="src/e.py" ./f/g.py"#),
            ["/w/app/a.py", "src/b.py", "src/c.py", "src/d.py", "src/e.py", "./f/g.py"]
        );
        let bash = json!({"type": "tool_use", "id": "t1", "name": "Bash", "input":
            {"command": r#"for d in /w/h*; do tail -1 "$d"/.cache/log/app.jsonl; done"#}});
        let data = lines(&[
            json!({"type": "user", "message": {"content": "check the logs"}}),
            json!({"type": "assistant", "message": {"content": [bash]}}),
        ]);
        let found = last_turn(&data, "").unwrap().mine("/w/app", "/h");
        assert!(found.paths.is_empty(), "{:?}", found.paths);
    }

    #[test]
    fn last_turn_and_mining() {
        let data = lines(&[
            json!({"type": "user", "message": {"content": "Build ABC-12 so exports stop failing on empty rows"}}),
            json!({"type": "assistant", "message": {"id": "m1", "content": [{"type": "text", "text": "old turn"}]}}),
            json!({"type": "user", "message": {"content": "<command-name>/implement</command-name>\n<command-args>ABC-12 next step</command-args>"}}),
            json!({"type": "assistant", "message": {"id": "m2", "content": [
                {"type": "text", "text": "Opening PR #345; see src/export.py."},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "gh pr create --fill\nmore"}}]}}),
            json!({"type": "user", "toolUseResult": {"stdout": "https://github.com/o/r/pull/346"},
                   "message": {"content": [{"type": "tool_result", "tool_use_id": "t1"}]}}),
            json!({"type": "assistant", "message": {"id": "m3", "content": [
                {"type": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "/w/app/src/b.py"}}]}}),
            json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "src/side.py"}]}}),
        ]);
        let turn = last_turn(&data, "Done: commit abc1234def pushed. Next: review.").unwrap();
        assert_eq!(turn.ask, "/implement ABC-12 next step");
        assert!(turn.real);
        assert_eq!(
            turn.answer(),
            "Done: commit abc1234def pushed. Next: review."
        );
        let f = turn.mine("/w/app", "/h");
        assert_eq!(f.aliases, ["ABC-12"]);
        assert_eq!(f.prs, ["346", "345"]);
        assert_eq!(f.commits, ["abc1234def"]);
        assert_eq!(f.paths, ["src/b.py", "src/export.py"]);
        assert_eq!(f.commands, ["gh pr create --fill"]);

        let note = lines(&[
            json!({"type": "user", "message": {"content": "<task-notification><task-id>t</task-id></task-notification>"}}),
        ]);
        let turn = last_turn(&note, "").unwrap();
        assert!(!turn.real && turn.mine("/w", "/h").aliases.is_empty());

        let all = turns(&data);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0.ask, "Build ABC-12 so exports stop failing on empty rows");
        let first_turn_end = data.split_inclusive(|&b| b == b'\n').take(2).map(<[u8]>::len).sum::<usize>();
        assert_eq!(all[0].1, first_turn_end);
        assert_eq!(all[1].1, data.len() - lines(&[data_last_sidechain()]).len(), "a sidechain line ends no turn");
        assert_eq!(all[1].0.events.len(), 4);
    }

    #[test]
    fn a_turn_keeps_its_time_last_branch_and_prompt_id() {
        let data = lines(&[
            json!({"type": "user", "timestamp": "2026-01-10T08:00:01.250Z", "gitBranch": "main", "promptId": "p1",
                   "message": {"content": "start ABC-12"}}),
            json!({"type": "assistant", "gitBranch": "feat/abc-12", "message": {"content": [{"type": "text", "text": "ok"}]}}),
            json!({"type": "assistant", "gitBranch": "", "message": {"content": [{"type": "text", "text": "still"}]}}),
            json!({"type": "assistant", "isApiErrorMessage": true, "gitBranch": "other", "message": {"content": []}}),
            json!({"type": "user", "timestamp": "2026-01-10T08:05:00Z", "promptId": "p2", "message": {"content": "/model"}}),
        ]);
        let all = turns(&data);
        let t = &all[0].0;
        assert_eq!((t.at, t.branch.as_str(), t.prompt_id.as_str(), t.answered), (1_768_032_001_250, "feat/abc-12", "p1", true));
        let t = &all[1].0;
        assert_eq!((t.at, t.branch.as_str(), t.prompt_id.as_str(), t.answered), (1_768_032_300_000, "", "p2", false));
    }

    #[test]
    fn the_last_time_is_the_last_user_or_assistant_line_with_a_timestamp() {
        let mut data = lines(&[
            json!({"type": "user", "timestamp": "2026-01-10T08:00:01.250Z", "message": {"content": "start"}}),
            json!({"type": "assistant", "timestamp": "2026-01-10T08:00:09Z", "message": {"content": []}}),
            json!({"type": "assistant", "message": {"content": []}}),
            json!({"type": "system", "timestamp": "2026-01-10T09:00:00Z"}),
        ]);
        data.extend_from_slice(b"{\"type\": \"user\", \"timestamp\": \"2026-01-10T10:00:00Z\", \"mess");
        assert_eq!(last_time(&data), Some(1_768_032_009_000));
        assert_eq!(last_time(&data[30..]), Some(1_768_032_009_000), "a tail that starts inside a line");
        assert_eq!(last_time(&lines(&[json!({"type": "user", "message": {"content": "x"}})])), None);
    }

    fn data_last_sidechain() -> Value {
        json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "src/side.py"}]}})
    }
}

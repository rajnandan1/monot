//! The GitHub check: a background job asks GitHub, through the user's own `gh`, for the status of the issues and pull
//! requests that memories name. A recall line shows the stored status, and the memory stays as it is.
//!
//! The same job reads the merged pull requests of the session's repo from local Git, for every repo, so a recall line
//! can say that one was merged after the memory's own time.

use crate::update::{self, RunError};
use crate::{extract, git, index, record};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

/// A status expires after this long: the job looks it up again, and until then a line calls it the last known status.
const FRESH_MS: u64 = 60 * 60 * 1000;
/// After a failure that is not about one reference, the job leaves the repo alone for this long.
const WAIT_MS: u64 = 15 * 60 * 1000;
const DEADLINE: Duration = Duration::from_secs(10);
/// The calls of one job. The references that wait longest go first, so the next job takes the rest.
const MAX_CALLS: usize = 20;
/// A stored status that no job has looked up for this long is dropped.
const KEEP_MS: u64 = 30 * 86_400_000;
/// The most characters of a recall line's 200 that its status takes.
pub const STATUS_CHARS: usize = 120;

static REPO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]*(\.[a-z0-9-]+)+/[a-z0-9_][a-z0-9_-]*/[a-z0-9_.-]+$").unwrap());
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://([a-z0-9.-]+/[a-z0-9_.-]+/[a-z0-9_.-]+)/(?:issues|pull)/([1-9][0-9]{0,8})\b").unwrap()
});
static CROSS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([\w.-]+/[\w.-]+)#([1-9][0-9]{0,8})\b").unwrap());
static BARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\b(?:PRs?|[Pp]ull [Rr]equests?)\s*#?|\b[Ii]ssues?\s+#|#)([1-9][0-9]{0,8})\b").unwrap()
});
/// The word before a number, also with a colon between them, as in `color: #333`.
static WORD_BEFORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\S*[^\s.,;:)])(?:[:=]\s*|\s+)$").unwrap());
/// A text with a slash: a link, the name of a repo or a path.
static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(https?://)?([\w.-]+(?::\d+)?(?:/[\w.-]+)+)").unwrap());
/// The end of a sentence. A small letter goes on with it, as in `i.e. acme/web`, and so does a new line.
static SENTENCE_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.!?]\s+[^a-z\s]").unwrap());
/// A text that calls a number a pull request, so a squash title with that number counts.
static CALLED_PULL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:PRs?|[Pp]ull [Rr]equests?)\s*#?[0-9]+(?:\s*(?:,\s*and|,|and|&)\s*#[0-9]+)*").unwrap()
});
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
/// Words that make the number after them something other than an issue or pull request of the repo.
const OTHER_THINGS: [&str; 34] = [
    "attempt", "background", "border", "build", "case", "chapter", "color", "colour", "comment", "discussion", "figure",
    "fill", "gitlab", "item", "jira", "job", "line", "linear", "milestone", "mr", "option", "page", "phase", "point", "round", "row", "rule", "run", "section",
    "solid", "step", "task", "test", "ticket",
];

/// The repos of the `github` line in `extract.toml`, a comma between two. An entry that is not `<host>/<owner>/<repo>` counts
/// as left out, so nothing else can reach the arguments of `gh`.
fn enabled(toml: &str) -> Vec<String> {
    let line = extract::setting(toml, "github").unwrap_or_default();
    line.split(',').map(|r| git::normalize(r.trim())).filter(|r| can_check(r)).collect()
}

fn can_check(identity: &str) -> bool {
    REPO.is_match(identity) && !identity.ends_with("/.") && !identity.ends_with("/..")
}

/// One issue or pull request, stored under `<repo identity>#<number>`.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Check {
    /// "issue" or "pull".
    kind: String,
    /// "open", "closed" or "merged".
    state: String,
    /// When the lookup that gave the state started, in milliseconds; 0 before the first one.
    at: i64,
    /// The last lookup of any outcome.
    tried: i64,
    /// GitHub's last answer gave no status for this reference, so it waits as long as a status does.
    refused: bool,
}

/// What `monot doctor` says about a repo, and whether the job leaves it alone for a while.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Attempts {
    ok_at: i64,
    failed_at: i64,
    why: String,
    /// The last failure was not about one reference.
    stopped: bool,
}

/// `github/state.json` in the home.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    checks: BTreeMap<String, Check>,
    repos: BTreeMap<String, Attempts>,
}

fn dir(home: &Path) -> PathBuf {
    home.join("github")
}

fn load(home: &Path) -> State {
    fs::read_to_string(dir(home).join("state.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// `github/merged.json` in the home: the merged pull requests of each repo identity, as its local trunk names them.
fn load_merges(home: &Path) -> BTreeMap<String, git::Merges> {
    fs::read_to_string(dir(home).join("merged.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Brings the stored merges of a repo up to its trunk. A fork gets none and loses those it has: its trunk also holds
/// the numbers of the repo it was forked from. The caller holds `github/lock`.
fn store_merges(home: &Path, repo: &git::Repo) -> crate::Result<()> {
    let mut all = load_merges(home);
    let changed = if repo.may_be_fork() || repo.has_other_repo() {
        all.remove(&repo.identity).is_some()
    } else {
        repo.read_merges(all.entry(repo.identity.clone()).or_default())
    };
    if changed {
        crate::write_atomic(&dir(home).join("merged.json"), &serde_json::to_string(&all)?)?;
    }
    Ok(())
}

/// The stored statuses and merges as one session may show them. Empty when no repo is on and the session's repo has no
/// stored merge.
#[derive(Default)]
pub struct Checks {
    enabled: Vec<String>,
    /// The session's repo, when a bare number in its memories can only mean that repo.
    own: Option<String>,
    /// The merged pull requests of `own`.
    merges: git::Merges,
    /// The folder of the session's repo, which tells a path of it from the name of another repo.
    folder: PathBuf,
    state: State,
    now: i64,
}

impl Checks {
    pub fn open(home: &Path, repo: Option<&git::Repo>) -> Checks {
        let enabled = enabled(&extract::settings_text(home));
        let own = repo.filter(|r| !r.may_be_fork()).map(|r| r.identity.clone());
        let merges = own.as_ref().and_then(|own| load_merges(home).remove(own)).unwrap_or_default();
        if enabled.is_empty() && merges.is_empty() {
            return Checks::default();
        }
        Checks {
            own,
            merges,
            folder: repo.map(|r| r.folder.clone()).unwrap_or_default(),
            state: if enabled.is_empty() { State::default() } else { load(home) },
            now: crate::now_ms() as i64,
            enabled,
        }
    }

    fn on(&self, repo: &str) -> bool {
        self.enabled.iter().any(|r| r == repo)
    }

    /// The issues and pull requests that a memory names without doubt, in the order of its text: the full URL of the
    /// session's repo or of a repo that is on, and in a memory of the session's own repo also `#165`, `PR 165`,
    /// `pull request 165` and `issue #165`.
    ///
    /// Left out as ambiguous: a bare number in a global or built-in memory, in another repo's memory, or in a repo that may
    /// be a fork; `owner/repo#12`; a number in a sentence that names another repo (`names_other_repo`), everywhere in the
    /// memory; `#5`, `#123456` and `"#333"` alone (a rank, a colour); `issue 165` without a `#`; a number inside a longer
    /// token; and a number after a word such as "step" or "run". A handoff record has none, since it is rewritten after each turn.
    fn references(&self, address: &str, text: &str) -> Vec<String> {
        if address.contains("/handoffs/") {
            return vec![];
        }
        let mut found: Vec<(usize, String)> = vec![];
        let mut elsewhere = BTreeSet::new();
        for c in URL.captures_iter(text) {
            let repo = c[1].to_lowercase();
            if self.own.as_ref() != Some(&repo) {
                elsewhere.insert(c[2].to_string());
            }
            if self.on(&repo) || self.own.as_ref() == Some(&repo) {
                found.push((c.get(0).unwrap().start(), format!("{repo}#{}", &c[2])));
            }
        }
        let own = self.own.as_deref().filter(|own| {
            address.strip_prefix(own).and_then(|rest| rest.strip_prefix('/')).is_some_and(|stem| !stem.contains('/'))
        });
        if let Some(own) = own {
            for c in CROSS.captures_iter(text) {
                if !own.ends_with(&format!("/{}", c[1].to_lowercase())) {
                    elsewhere.insert(c[2].to_string());
                }
            }
            for c in BARE.captures_iter(text) {
                if names_other_repo(sentence(text, c.get(0).unwrap()), own, &self.folder, &self.merges.branches) {
                    elsewhere.insert(c[2].to_string());
                }
            }
            for c in BARE.captures_iter(text) {
                let whole = c.get(0).unwrap();
                if !elsewhere.contains(&c[2]) && plain(&text[..whole.start()], &c[1], &c[2], &text[whole.end()..]) {
                    found.push((whole.start(), format!("{own}#{}", &c[2])));
                }
            }
        }
        found.sort();
        let mut out: Vec<String> = vec![];
        for (_, key) in found {
            if !out.contains(&key) {
                out.push(key);
            }
        }
        out
    }

    /// The numbers of the session's repo that the text calls pull requests.
    fn called_pulls(&self, text: &str) -> BTreeSet<u64> {
        let link = self.own.as_ref().map(|own| format!("{own}/pull/"));
        let lower = text.to_lowercase();
        let linked = link.iter().flat_map(|link| lower.split(link.as_str()).skip(1)).filter_map(|rest| NUMBER.find(rest).filter(|n| n.start() == 0));
        let worded = CALLED_PULL.find_iter(text).flat_map(|words| NUMBER.find_iter(words.as_str()));
        worded.chain(linked).filter_map(|n| n.as_str().parse().ok()).collect()
    }

    /// The time in milliseconds at which the local trunk merged the pull request of the session's repo behind `key`. A
    /// squash title counts only when `text` calls the number a pull request.
    fn merged_at(&self, key: &str, text: &str) -> Option<i64> {
        let number = key.strip_prefix(self.own.as_deref()?)?.strip_prefix('#')?.parse().ok()?;
        let squashed = || self.merges.squashed.get(&number).filter(|_| self.called_pulls(text).contains(&number));
        self.merges.merged.get(&number).or_else(squashed).map(|at| at * 1000)
    }

    /// The status text of a memory whose file changed at `changed` (milliseconds), such as
    /// `[GitHub, checked 2026-12-26T08:16Z: #165 closed, #166 open]`, or nothing. A status from before the change stays out,
    /// because the memory can hold a correction. A merge of the local trunk after `own_time`, the memory's own time, shows
    /// too, unless GitHub was asked after it, also when that answer is older than the file and so stays out. In `max` characters: what is no longer open comes first, and the rest is
    /// counted, never cut.
    pub fn status(&self, address: &str, text: &str, changed: i64, own_time: i64, max: usize) -> String {
        if self.enabled.is_empty() && self.merges.is_empty() {
            return String::new();
        }
        let mut known: Vec<(String, Option<&Check>)> = self
            .references(address, text)
            .iter()
            .filter_map(|key| {
                let on = key.rsplit_once('#').is_some_and(|(repo, _)| self.on(repo));
                let stored = self.state.checks.get(key).filter(|c| on && !c.state.is_empty());
                let check = stored.filter(|c| c.at > changed);
                let merged = self.merged_at(key, text).filter(|&at| at > own_time && stored.is_none_or(|c| c.at < at));
                (check.is_some() || merged.is_some())
                    .then(|| (self.shown(address, key), check.filter(|_| merged.is_none())))
            })
            .collect();
        known.sort_by_key(|(_, c)| c.is_some_and(|c| c.state == "open"));
        (1..=known.len())
            .rev()
            .map(|n| self.render(&known[..n], known.len() - n))
            .find(|s| s.chars().count() <= max)
            .unwrap_or_default()
    }

    /// Each group takes the time of its oldest check. A check is old when it expired or when a later lookup failed.
    fn render(&self, known: &[(String, Option<&Check>)], left_out: usize) -> String {
        let asked: Vec<(&String, &Check)> = known.iter().filter_map(|(name, c)| Some((name, (*c)?))).collect();
        let merged: Vec<&str> = known.iter().filter(|(_, c)| c.is_none()).map(|(name, _)| name.as_str()).collect();
        let source = if asked.is_empty() { "" } else { "GitHub, " };
        let (old, fresh): (Vec<_>, Vec<_>) = asked.into_iter().partition(|(_, c)| self.expired(c.at) || c.tried > c.at);
        let mut groups: Vec<String> = [("checked", fresh), ("last known status, checked", old)]
            .into_iter()
            .filter(|(_, group)| !group.is_empty())
            .map(|(words, group)| {
                let at = group.iter().map(|(_, c)| c.at).min().unwrap_or(0);
                let each: Vec<String> = group
                    .iter()
                    .map(|(name, c)| match (c.kind.as_str(), c.state.as_str()) {
                        ("pull", "closed") => format!("{name} closed without a merge"),
                        (_, state) => format!("{name} {state}"),
                    })
                    .collect();
                format!("{words} {}Z: {}", &time(at)[..16], each.join(", "))
            })
            .collect();
        if !merged.is_empty() {
            groups.push(format!("merged in local Git: {}", merged.join(", ")));
        }
        let more = if left_out > 0 { format!(", and {left_out} more") } else { String::new() };
        format!("[{source}{}{more}]", groups.join("; "))
    }

    /// `#165` in a memory of the session's own repo, else `owner/repo#165`, with the host when it is not github.com.
    fn shown(&self, address: &str, key: &str) -> String {
        let (repo, number) = key.rsplit_once('#').unwrap_or((key, ""));
        match address.strip_prefix(repo) {
            Some(rest) if rest.starts_with('/') && self.own.as_deref() == Some(repo) => format!("#{number}"),
            _ => key.strip_prefix("github.com/").unwrap_or(key).to_string(),
        }
    }

    fn expired(&self, at: i64) -> bool {
        self.now.abs_diff(at) >= FRESH_MS
    }

    /// Due: never answered, expired, or older than the last change of the memory. A file time in the future waits, or it
    /// would be due on every turn.
    fn due(&self, key: &str, changed: i64) -> bool {
        self.state.checks.get(key).is_none_or(|c| {
            let answered = if c.refused { c.tried } else { c.at };
            self.expired(answered) || (answered..=self.now).contains(&changed)
        })
    }
}

fn time(ms: i64) -> String {
    record::iso((ms / 1000) as u64)
}

/// The sentence around a number.
fn sentence<'a>(text: &'a str, number: regex::Match) -> &'a str {
    let mut start = 0;
    for end in SENTENCE_END.find_iter(text) {
        if end.start() < number.start() {
            start = end.start();
        } else if end.end() > number.end() {
            return &text[start..end.end()];
        }
    }
    &text[start..]
}

/// Whether a sentence holds a link, `owner/repo`, or a host with an owner and a repo, that is not the session's repo. A
/// file or a folder of that repo, such as `src/main.rs`, is no repo. Nor is a merged branch, such as `feat/export` or
/// `contributor/patch-1`, written as a merge wrote it. A link, a full repo identity and `acme/web#12` stay.
fn names_other_repo(sentence: &str, own: &str, folder: &Path, branches: &BTreeSet<String>) -> bool {
    NAME.captures_iter(sentence).any(|c| {
        let name = c[2].trim_end_matches('.');
        let host = c.get(1).is_some() || name.split('/').next().is_some_and(|first| first.trim_matches('.').contains('.'));
        let lower = name.to_lowercase();
        let numbered = sentence[c.get(0).unwrap().end()..].strip_prefix('#').is_some_and(|n| n.starts_with(|d: char| d.is_ascii_digit()));
        let branch = c.get(1).is_none() && !numbered && name.matches('/').count() == 1 && branches.contains(name);
        !branch
            && (host || name.matches('/').count() == 1)
            && !own.ends_with(&format!("/{lower}"))
            && !format!("{lower}/").starts_with(&format!("{own}/"))
            && !folder.join(name).exists()
    })
}

/// Whether a bare number reads as a GitHub reference where it stands; `references` lists what does not.
fn plain(before: &str, mark: &str, number: &str, after: &str) -> bool {
    // A colour often stands in quotes, as in `fill="#333"`.
    let opens = |c: char| c.is_whitespace() || "([{,;:*|".contains(c) || (mark != "#" && "\"'`".contains(c));
    let mut next = after.chars();
    let joined = match next.next() {
        Some('%') => true,
        Some('.' | '-' | '/') => next.next().is_some_and(char::is_alphanumeric),
        _ => false,
    };
    let other_thing = WORD_BEFORE.captures(before).is_some_and(|c| {
        let word = c[1].to_lowercase();
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        OTHER_THINGS.contains(&word.strip_suffix('s').unwrap_or(word))
    });
    let in_link = before.rsplit(char::is_whitespace).next().is_some_and(|word| word.contains("://"));
    before.chars().next_back().is_none_or(opens)
        && !in_link
        && !joined
        && !other_thing
        && (mark != "#" || (2..=5).contains(&number.len()))
}

/// Starts the job for a session in a Git repo, and gives it the folder only, never the hook's whole input.
pub fn start(input: &Value) -> crate::Result<()> {
    if repo_of(input).is_none() {
        return Ok(());
    }
    crate::detach(&["github", "--job"], Some(&json!({"cwd": input["cwd"], "coding_agent": input["coding_agent"]})))
}

fn repo_of(input: &Value) -> Option<git::Repo> {
    git::Repo::find(input["cwd"].as_str().unwrap_or(""))
}

/// `monot github --job`, one at a time: stores the merges of the session's repo from local Git, and when that repo is on,
/// looks up the references of its memories that are due. It writes only in `github/`, never a memory file.
// ken: reads the first 4,096 bytes of a body, as the index holds them; read the files if a reference past that is missed.
pub fn job() -> crate::Result<()> {
    let Some(repo) = repo_of(&crate::read_input()?) else {
        return Ok(());
    };
    let home = crate::home();
    let on = || enabled(&extract::settings_text(&home)).contains(&repo.identity);
    if !on() && repo.trunk().is_none() {
        return Ok(()); // Nothing to store, so the home gets no `github/`.
    }
    crate::create_private_dir(&dir(&home))?;
    let lock = fs::File::create(dir(&home).join("lock"))?;
    match lock.try_lock() {
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        done => done?,
    }
    store_merges(&home, &repo)?;
    if !on() {
        return Ok(()); // `gh` never runs for a repo that is not on.
    }
    let (ix, scopes) = index::open_for(&home, &crate::user_home(), Some(&repo))?;
    let mut checks = Checks::open(&home, Some(&repo));
    let mut due = BTreeSet::new();
    // A teammate's text starts no lookup.
    for c in ix.all(&scopes)?.into_iter().filter(|c| c.author.is_none()) {
        for key in checks.references(&c.address, &c.text()) {
            if checks.due(&key, c.mtime / 1_000_000) {
                due.insert((checks.state.checks.get(&key).map_or(0, |c| c.tried), key));
            }
        }
    }
    let (now, state) = (checks.now, &mut checks.state);
    state.checks.retain(|_, c| now.abs_diff(c.tried) < KEEP_MS);
    // The failed lookup is no longer due, such as after its memory was deleted.
    if let Some(own) = state.repos.get_mut(&repo.identity).filter(|a| a.stopped)
        && !due.iter().any(|(_, key)| key.starts_with(&format!("{}#", repo.identity)))
    {
        own.stopped = false;
        crate::write_atomic(&dir(&home).join("state.json"), &serde_json::to_string(&*state)?)?;
    }
    let (mut checked, mut failed) = (0, vec![]);
    for (_, key) in due {
        let Some((name, number)) = key.rsplit_once('#').and_then(|(r, n)| Some((r, n.parse().ok()?))) else {
            continue;
        };
        let attempts = state.repos.entry(name.to_string()).or_default();
        if attempts.stopped && now.abs_diff(attempts.failed_at) < WAIT_MS {
            continue;
        }
        if checked + failed.len() >= MAX_CALLS {
            break;
        }
        if !enabled(&extract::settings_text(&home)).iter().any(|r| r == name) {
            continue; // Removed from the line since the job started.
        }
        let at = crate::now_ms() as i64;
        let answer = look_up(&dir(&home), name, number);
        let check = state.checks.entry(key.clone()).or_default();
        check.tried = at;
        check.refused = matches!(answer, Err(Fail::Reference(_)));
        attempts.stopped = matches!(answer, Err(Fail::Repo(_)));
        match answer {
            Ok((kind, state)) => {
                (check.kind, check.state, check.at) = (kind.into(), state.into(), at);
                attempts.ok_at = at;
                checked += 1;
            }
            Err(Fail::Reference(why) | Fail::Repo(why)) => {
                failed.push(json!({"reference": key, "why": why}));
                (attempts.failed_at, attempts.why) = (at, why);
            }
        }
        crate::write_atomic(&dir(&home).join("state.json"), &serde_json::to_string(&*state)?)?;
    }
    if checked + failed.len() > 0 {
        crate::log(json!({"event": "github", "checked": checked, "failed": failed}));
    }
    Ok(())
}

/// Why a lookup gave no status: about this reference only, or about every lookup in the repo.
#[derive(Debug, PartialEq)]
enum Fail {
    Reference(String),
    Repo(String),
}

/// One `gh api` call. Its arguments hold only the host, the owner, the repo and the number, and its input is empty. It
/// runs in Monot's own folder, with the user's environment, because `gh` needs the login, proxy and certificate settings.
fn look_up(dir: &Path, repo: &str, number: u64) -> Result<(&'static str, &'static str), Fail> {
    let (host, name) = repo.split_once('/').unwrap_or_default();
    let mut cmd = Command::new("gh");
    cmd.args(["api", "--hostname", host, &format!("repos/{name}/issues/{number}")]).current_dir(dir);
    for (key, _) in std::env::vars_os() {
        let own = ["CLAUDE", "CODEX", "MONOT"].iter().any(|p| key.to_string_lossy().starts_with(p));
        // These two would put colours into the JSON.
        if own || key == "GH_FORCE_TTY" || key == "CLICOLOR_FORCE" {
            cmd.env_remove(key);
        }
    }
    cmd.envs([("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("GH_TELEMETRY", "false")]);
    match update::run_for(&mut cmd, None, DEADLINE) {
        Ok((status, out)) => read(repo, number, status.code().unwrap_or(-1), &out),
        Err(RunError::Start(_, e)) if e.kind() == std::io::ErrorKind::NotFound => Err(Fail::Repo(
            "gh is not on PATH. Install the GitHub CLI from https://cli.github.com, then run: gh auth login".into(),
        )),
        Err(e) => Err(Fail::Repo(e.into())),
    }
}

/// The kind and the state in one answer. `gh` follows the redirect of a transferred issue or a renamed repo, so the
/// answer must name the repo and the number that Monot asked for. No text of the answer goes into a reason.
fn read(repo: &str, number: u64, code: i32, out: &str) -> Result<(&'static str, &'static str), Fail> {
    let reply: Value = serde_json::from_str(out).unwrap_or_default();
    if code != 0 {
        let host = repo.split('/').next().unwrap_or("");
        // An older GitHub Enterprise Server gives the message without a status.
        let missing = if reply["message"] == "Not Found" { "404" } else { "" };
        return Err(match (code, reply["status"].as_str().unwrap_or(missing)) {
            (4, _) | (_, "401") => Fail::Repo(format!("gh is not logged in to {host}. Run: gh auth login --hostname {host}")),
            (_, "404" | "410") => Fail::Reference(format!("#{number} does not exist, or the login of gh cannot see it")),
            (_, "403" | "429") => Fail::Repo("GitHub refused the call, for its rate limit or a missing permission".into()),
            _ => Fail::Repo(format!("gh ended with exit code {code}")),
        });
    }
    let page = reply["html_url"].as_str().unwrap_or("").to_lowercase();
    let named = [("issue", "issues"), ("pull", "pull")].into_iter().find(|(_, path)| page == format!("https://{repo}/{path}/{number}"));
    let Some((kind, _)) = named.filter(|_| reply["number"] == number) else {
        return Err(Fail::Reference(format!("the answer for #{number} is not about that issue of this repo; it may have moved")));
    };
    let pull = &reply["pull_request"];
    if pull.is_object() != (kind == "pull") {
        return Err(Fail::Reference(format!("the answer for #{number} does not say whether it is an issue or a pull request")));
    }
    // Only an explicit null says that a pull request was closed without a merge.
    let unmerged = kind == "issue" || pull.get("merged_at").is_some_and(Value::is_null);
    match (reply["state"].as_str(), pull["merged_at"].is_string()) {
        (Some("open"), false) => Ok((kind, "open")),
        (Some("closed"), false) if unmerged => Ok((kind, "closed")),
        (Some("closed"), true) => Ok((kind, "merged")),
        _ => Err(Fail::Reference(format!("the answer for #{number} has no status that Monot knows"))),
    }
}

/// The line of `monot doctor` for a repo, and whether every lookup in it fails now.
pub fn report(home: &Path, repo: &git::Repo) -> (bool, String) {
    let id = &repo.identity;
    if !enabled(&extract::settings_text(home)).contains(id) {
        let how = match can_check(id) {
            true => format!("To turn it on, add it to the github line of {}: github = \"{id}\"", home.join("extract.toml").display()),
            false => "It can be on only for a repo with an origin remote such as github.com/acme/exporter".into(),
        };
        return (false, format!("off for {id}. {how}"));
    }
    let state = load(home);
    let none = Attempts::default();
    let a = state.repos.get(id).unwrap_or(&none);
    let mut text = format!("on for {id}");
    if repo.may_be_fork() {
        text += ", for full URLs only, because the repo may be a fork";
    }
    text += &match a.ok_at {
        0 => "; no successful check yet".to_string(),
        at => format!("; last successful check {}", time(at)),
    };
    if a.failed_at > a.ok_at {
        let again = if a.stopped { format!(", so Monot waits {} minutes before the next one", WAIT_MS / 60_000) } else { String::new() };
        text += &format!("; the last attempt, at {}, failed{again}: {}", time(a.failed_at), a.why);
    }
    (a.stopped, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "github.com/acme/exporter";
    const NOW: i64 = 1_800_000_000_000;

    fn checks(states: &[(&str, &str, &str, i64)]) -> Checks {
        let check = |kind: &str, state: &str, at| Check { kind: kind.into(), state: state.into(), at, tried: at, refused: false };
        Checks {
            merges: git::Merges::default(),
            enabled: vec![OWN.into(), "github.com/acme/web".into()],
            own: Some(OWN.into()),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            state: State {
                checks: states.iter().map(|(key, kind, state, at)| (key.to_string(), check(kind, state, *at))).collect(),
                ..State::default()
            },
            now: NOW,
        }
    }

    #[test]
    fn only_a_reference_without_doubt_counts() {
        let found = |address: &str, text: &str| checks(&[]).references(address, text).join(" ");
        let own = |text: &str| found("github.com/acme/exporter/note", text).replace("github.com/acme/exporter#", "").replace("github.com/acme/", "");
        for (text, numbers) in [
            ("Do #165 before #166.", "165 166"),
            ("PR 165, PRs #12 and #13, PR #7, pull request #8 and issue #9", "165 12 13 7 8 9"),
            ("fixes #165: the export (see #166), #165 again", "165 166"),
            ("#165 of the exporter, see: #12", "165 12"),
            ("https://github.com/Acme/Exporter/pull/165#issuecomment-1 and https://github.com/acme/web/issues/3", "165 web#3"),
            // Another repo, by name or by link.
            ("other/repo#12, web#12, acme/web #12, #12 in acme/web, PR 14 of other/repo", ""),
            ("https://github.com/other/repo/issues/12 and http://git.example.com/acme/exporter/issues/13", ""),
            ("https://github.com/acme/web/pull/12, so #12 waits", "web#12"),
            ("other/repo#12 blocks us, and #12 too", ""),
            ("PR #165 in https://github.com/acme/web, #12 in acme/web.api, acme/web: #13, `#14` in `acme/web`", ""),
            ("See #165 in other/repo. #165 blocks the rollout, #166 does not", "166"),
            ("Track issue #643 in the other repository example/web.", ""),
            ("Track issue #643 in the other repository, i.e. example/web. PR #165 is ours", "165"),
            ("In example/web the team tracks issue #643. PR #165 is ours", "165"),
            ("Open in acme/web\n#13 and\n- PR 14", ""),
            ("#12 in vercel/next.js, and see github.com/other/repo.git for PR 14", ""),
            ("Track issue #345 in http://gitlab/acme/web.", ""),
            ("See https://github.com/acme/exporter/issues?q=label:#333 for the rest", ""),
            ("PR #345 changed src/github.rs.", "345"),
            ("PR #345 changed src/api/routes.rs and ./src/api/users.rs.", "345"),
            ("#166 follows https://github.com/acme/exporter/pull/165 of acme/exporter", "166 165"),
            // A rank, a colour, a number that is part of something else.
            ("the #1 reason, #5, #123456, #000165, #165abc, #12.5, #50%, abc#165, &#165;", ""),
            ("issue 165, pull 165, PR one, version 165", ""),
            ("color: #333, background:#999, border: 1px solid #444, step: #12", ""),
            ("fill=\"#333\" stroke='#444' color: \"#555\", color: `#666`", ""),
            ("\"PR #165 first\"", "165"),
            ("step #12, run #165, build #1234, Linear #165, comment #12, **task** #12", ""),
        ] {
            assert_eq!(own(text), numbers, "{text}");
        }
        for address in ["global/note", "builtin/note", "github.com/acme/web/note", "github.com/acme/exporter-two/note"] {
            assert_eq!(found(address, "Do #165 and PR 166."), "", "{address}");
            assert_eq!(found(address, "https://github.com/acme/exporter/issues/165"), "github.com/acme/exporter#165", "{address}");
        }
        assert_eq!(found("github.com/acme/exporter/handoffs/x", "#165 https://github.com/acme/exporter/issues/165"), "", "a handoff record");
        let fork = Checks { own: None, ..checks(&[]) };
        assert!(fork.references("github.com/acme/exporter/note", "Do #165 and PR 166.").is_empty());
    }

    #[test]
    fn a_status_has_its_time_and_an_expired_one_is_the_last_known() {
        let hour = FRESH_MS as i64;
        let c = checks(&[
            ("github.com/acme/exporter#165", "issue", "open", NOW - 60_000),
            ("github.com/acme/exporter#166", "pull", "closed", NOW - 120_000),
            ("github.com/acme/exporter#167", "pull", "merged", NOW - hour),
            ("github.com/acme/web#165", "issue", "closed", NOW),
        ]);
        let status = |text: &str, changed: i64, max: usize| c.status("github.com/acme/exporter/note", text, changed, changed, max);
        assert_eq!(status("#165, #166", 0, 200), "[GitHub, checked 2027-01-15T07:58Z: #166 closed without a merge, #165 open]");
        assert_eq!(
            status("#165, #167", 0, 200),
            "[GitHub, checked 2027-01-15T07:59Z: #165 open; last known status, checked 2027-01-15T07:00Z: #167 merged]"
        );
        assert_eq!(status("#165, #166, #167", 0, 80), "[GitHub, checked 2027-01-15T07:58Z: #166 closed without a merge, and 2 more]");
        assert_eq!(status("#165, #166", 0, 40), "", "a status is never cut");
        assert_eq!(status("#165", NOW - 60_000, 200), "", "the memory changed at or after the check");
        assert_eq!(status("#168", 0, 200), "", "never checked");
        assert_eq!(
            c.status("global/note", "https://github.com/acme/web/issues/165", 0, 0, 200),
            "[GitHub, checked 2027-01-15T08:00Z: acme/web#165 closed]"
        );

        assert!(!c.due("github.com/acme/exporter#165", 0) && c.due("github.com/acme/exporter#165", NOW - 1000));
        assert!(!c.due("github.com/acme/exporter#165", NOW + hour), "a file time in the future");
        assert!(c.due("github.com/acme/exporter#167", 0) && c.due("github.com/acme/exporter#168", 0));
    }

    #[test]
    fn a_merge_after_the_memorys_own_time_shows_unless_github_was_asked_after_it() {
        let note = "github.com/acme/exporter/note";
        let mut c = checks(&[
            ("github.com/acme/exporter#182", "pull", "open", 1_500_000),
            ("github.com/acme/exporter#183", "pull", "closed", NOW),
            ("github.com/acme/exporter#999", "pull", "open", NOW),
        ]);
        c.merges.merged.extend([(170, 500), (182, 2_000), (183, 2_000)]);
        c.merges.squashed.insert(184, 2_000);
        let status = |c: &Checks, text: &str, own_time: i64| c.status(note, text, 0, own_time, 200);
        assert_eq!(status(&c, "PR 182 waits.", 0), "[merged in local Git: #182]");
        assert_eq!(status(&c, "PR 183 waits.", 0), "[GitHub, checked 2027-01-15T08:00Z: #183 closed without a merge]");
        assert_eq!(status(&c, "#999 after #182.", 0), "[GitHub, checked 2027-01-15T08:00Z: #999 open; merged in local Git: #182]");
        assert_eq!(status(&c, "PR 170 waits.", 1_000_000), "", "merged before the memory's own time");
        for text in ["PR 184 waits.", "Pull request 184 waits.", "PRs #999 and #184 wait.", "https://github.com/acme/exporter/pull/184 waits."] {
            assert!(status(&c, text, 0).contains("merged in local Git: #184"), "{text}");
        }
        for text in ["issue #184 waits.", "#184 waits."] {
            assert_eq!(status(&c, text, 0), "", "a squash title, and no word says pull request: {text}");
        }
        assert_eq!(c.status("global/note", "#182 waits.", 0, 0, 200), "", "a bare number in a global memory");
        assert_eq!(c.status(note, "PR 183 waits.", NOW + 1, 0, 200), "", "GitHub answered after the merge, before the file");
        c.merges.branches.extend(["acme/fix-191", "contributor/patch-1", "bob/web", "acme/tools", "github.com/acme/web"].map(String::from));
        for name in ["acme/fix-191", "contributor/patch-1"] {
            assert_eq!(status(&c, &format!("PR 182 (base {name}) waits."), 0), "[merged in local Git: #182]", "{name}");
        }
        // Another owner's branch of that name, a number of that repo, a link and a full identity name another repo.
        for name in ["other/patch-1", "acme/web", "acme/tools#12", "https://acme/fix-191", "github.com/acme/web"] {
            assert_eq!(status(&c, &format!("PR 182 of {name} waits."), 0), "", "{name}");
        }
        // The repo is not on: its stored statuses stay out, and the merge still shows.
        c.enabled = vec![];
        assert_eq!(status(&c, "PR 182 waits, and #999 too.", 0), "[merged in local Git: #182]");
        c.own = None;
        assert_eq!(status(&c, "PR 182 waits.", 0), "", "a fork");
    }

    #[test]
    fn only_a_full_repo_identity_can_be_checked() {
        let on = |line: &str| enabled(&format!("github = \"{line}\"\n"));
        assert_eq!(on("github.com/Acme/Exporter, https://ghe.example.com/acme/web.git"), [OWN, "ghe.example.com/acme/web"]);
        for bad in ["", "acme/exporter", "github.com/acme", "--jq/acme/exporter", "github.com/acme/..", "github.com/a b/c", "local/exporter/x", "github.com/a/b/c"] {
            assert!(on(bad).is_empty(), "{bad}");
        }
        assert!(enabled("").is_empty());
    }
}

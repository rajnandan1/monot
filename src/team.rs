//! Team memory: what one person's assistant learns about a code repo reaches the assistants of the others, through a
//! private Git repo that the team owns, the memory repo. It is off until a person turns it on for a code repo.
//!
//! The memory repo is not trusted. Monot reads it in a bare clone and never checks it out, and only a file that passes
//! every check below reaches the disk, in `team/<code repo>/<folder id>/`.

mod agree;
mod check;
mod removal;
mod send;

use self::check::Check;
use self::removal::REMOVED;
use self::send::{Done, Sender};
use crate::index::Memory;
use crate::scan::Scanner;
use crate::update::{self, RunError};
use crate::{extract, git, index, record};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const HELP: &str = "\
Usage: monot team <memory repo>
       monot team
       monot team off

Run it in your copy of a code repo. The first form turns team memory on for that repo. The
memory repo is a private Git repo that your team owns, such as acme/monot-memory or
git@github.com:acme/monot-memory.git. Each person of the team runs the same command.
The second form shows who is in the team and how many memories each person has there.
The third form turns it off and deletes the team's memories from this machine.
";

/// The highest `format` of `monot.json` that this version reads and writes.
const FORMAT: u64 = 1;
const MAX_BYTES: u64 = 16 * 1024;
/// The files of one folder, newest first.
const MAX_FILES: usize = 1000;
/// The files of one code repo together, by the sizes that the server's tree gives. Equal files cost a server nothing.
const MAX_TOTAL: u64 = 16 * 1024 * 1024;
/// How far the clock of another machine can be ahead, in milliseconds. A later time would hide a memory for ever.
const AHEAD: u64 = 86_400_000;
/// The sent memories that `monot team` lists.
const SHOWN: usize = 10;
/// A send this old is no longer in that list.
const RECENT_MS: u64 = 7 * 86_400_000;
/// The files that one Git call reads into memory.
const BATCH: usize = 500;
const NAME_CHARS: usize = 60;
const NETWORK: Duration = Duration::from_secs(60);
const LOCAL: Duration = Duration::from_secs(20);
const GH: Duration = Duration::from_secs(10);
/// How long a command that a person types, and a job, wait for a running job.
const LOCK_WAIT: Duration = Duration::from_secs(20);
const TRIES: u64 = 20;
/// So many refused pushes on a tip that did not move are no race with another person.
const REFUSALS: u32 = 4;
const MAIN: &str = "refs/heads/main";
/// A job that does not work can be one try without a network, so it is a fault this long after the last one that did.
const GRACE_MS: u64 = 86_400_000;
const NO_ORIGIN: &str = "this repo has no remote named origin, so its name is different on each machine";
const BAD_ORIGIN: &str = "Monot cannot use the address of this repo's origin";
const TURN_ON: &str = "To turn it on, run this command with the name of your team's private memory repo:";

/// Nothing of this machine's settings can start a hook, a signing program or a question.
/// A strange path in the history stops no fetch, because Monot checks each path itself.
const GIT_SETTINGS: [&str; 10] = [
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "credential.interactive=false",
    "push.gpgSign=false",
    "push.recurseSubmodules=no",
    "gc.autoDetach=false",
    "maintenance.autoDetach=false",
    "fetch.fsckObjects=false",
    "transfer.fsckObjects=false",
    "core.quotePath=false",
];
/// The Git variables of a person that a call keeps. The others can point Git at another repo, name or program.
const KEPT: [&str; 9] = [
    "GIT_SSH", "GIT_SSH_COMMAND", "GIT_SSH_VARIANT", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_NOSYSTEM", "GIT_EXEC_PATH",
    "GIT_PROXY_SSL_CAINFO", "GIT_SSL_CAINFO",
];

/// An https address holds no user, because a token can stand there.
static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    let host = "[A-Za-z0-9][A-Za-z0-9.-]*";
    let user = "(?:[A-Za-z0-9_][A-Za-z0-9_.-]*@)?";
    let path = "[A-Za-z0-9_.~%+][A-Za-z0-9_.~%+-]*(?:/[A-Za-z0-9_.~%+-]+)*/?";
    Regex::new(&format!("^(?:https://{host}(?::[0-9]+)?/{path}|ssh://{user}{host}(?::[0-9]+)?/{path}|{user}{host}:/?{path})$")).unwrap()
});
static SHORT: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z0-9_][A-Za-z0-9_.-]*(?:/[A-Za-z0-9_][A-Za-z0-9_.-]*)+$").unwrap());
/// What an origin gives to a short address: all before its path, without the user of an https address.
static ORIGIN: LazyLock<Regex> = LazyLock::new(|| Regex::new("^(?:(https://)(?:[^/]*@)?([^/@]+/)|(ssh://[^/]+/)|([^/:]+:))").unwrap());
static CODE_REPO: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-z0-9][a-z0-9.-]*(?:/[a-z0-9_.~+-]+)+$").unwrap());
static CLONE: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[0-9a-f]{16}\\.git$").unwrap());
static GH_REPO: LazyLock<Regex> = LazyLock::new(|| Regex::new("^([a-z0-9.-]+)/([a-z0-9_.-]+/[a-z0-9_.-]+)$").unwrap());

/// The address of a memory repo. It holds no password, no option of a program, and no path of this machine, so it can
/// stand in `extract.toml`, in a message and in the arguments of Git.
#[derive(Clone, Debug, PartialEq)]
struct Address(String);

impl Address {
    fn parse(text: &str) -> Option<Address> {
        let safe = ADDRESS.is_match(text) && !text.split(['/', ':']).any(|part| part == "." || part == "..");
        safe.then(|| Address(text.to_string()))
    }

    /// What a person types: a full address, or `acme/monot-memory`, which takes the host and the protocol of the origin.
    fn typed(text: &str, origin: &str) -> Option<Address> {
        if !SHORT.is_match(text) {
            return Address::parse(text);
        }
        let c = ORIGIN.captures(origin).filter(|c| c.get(4).is_none() || !origin.contains("://"))?;
        let start: String = c.iter().skip(1).flatten().map(|m| m.as_str()).collect();
        let host = git::normalize(origin).split('/').next().unwrap_or_default().to_string();
        let path = text.strip_prefix(&format!("{host}/")).unwrap_or(text);
        // `gitlab.com/acme/monot-memory` names a host other than the origin's, and no protocol.
        if path.matches('/').count() > 1 && path.split('/').next().is_some_and(|first| first.contains('.')) {
            return None;
        }
        Address::parse(&format!("{start}{}.git", path.trim_end_matches(".git")))
    }

    fn identity(&self) -> String {
        git::normalize(&self.0)
    }

    fn host(&self) -> String {
        self.identity().split('/').next().unwrap_or_default().to_string()
    }

    fn name(&self) -> String {
        short(&self.identity()).to_string()
    }

    fn clone_dir(&self, home: &Path) -> PathBuf {
        dir(home).join("git").join(format!("{}.git", crate::fnv(&self.0)))
    }
}

/// `acme/web` for a repo on github.com, else the whole identity.
fn short(identity: &str) -> &str {
    identity.strip_prefix("github.com/").unwrap_or(identity)
}

/// An identity that can stand in the `team` line and name a folder below `team/`.
fn is_code_repo(identity: &str) -> bool {
    CODE_REPO.is_match(identity) && !identity.split('/').any(|part| part == "." || part == "..")
}

fn dir(home: &Path) -> PathBuf {
    home.join("team")
}

// The `team` line of extract.toml.

/// The code repos of the line, each with its memory repo. An entry that does not fit counts as left out.
fn entries(toml: &str) -> Vec<(String, Address)> {
    let line = extract::setting(toml, "team").unwrap_or_default();
    line.split(',')
        .filter_map(|entry| match entry.split_whitespace().collect::<Vec<_>>()[..] {
            [repo, address] if is_code_repo(repo) => Some((repo.to_string(), Address::parse(address)?)),
            _ => None,
        })
        .collect()
}

fn memory_repo(home: &Path, repo: &str) -> Option<Address> {
    entries(&extract::settings_text(home)).into_iter().find(|(r, _)| r == repo).map(|(_, address)| address)
}

/// Whether team memory is on for a code repo.
pub(crate) fn is_on(home: &Path, repo: &str) -> bool {
    memory_repo(home, repo).is_some()
}

/// Whether team memory is on for some code repo.
pub(crate) fn is_used(home: &Path) -> bool {
    !entries(&extract::settings_text(home)).is_empty()
}

/// Whether an entry of the line is for a code repo, also one that `entries` leaves out.
fn is_entry_of(repo: &str, entry: &str) -> bool {
    entry.split_whitespace().next().is_some_and(|first| first.eq_ignore_ascii_case(repo))
}

/// The value of the line with one entry for a code repo in the place of the first one, or without any. The other entries
/// stay as they are.
fn with_entry(old: &str, repo: &str, address: Option<&Address>) -> String {
    let mut all: Vec<&str> = old.split(',').map(str::trim).filter(|e| !e.is_empty()).collect();
    let at = all.iter().position(|e| is_entry_of(repo, e)).unwrap_or(all.len());
    all.retain(|e| !is_entry_of(repo, e));
    let new = address.map(|a| format!("{repo} {}", a.0));
    all.splice(at..at, new.as_deref());
    all.join(", ")
}

/// The settings with the changed line. Each other line stays as it is. A line with no entry goes, and its comment stays.
fn edited(toml: &str, repo: &str, address: Option<&Address>) -> String {
    let value = with_entry(&extract::setting(toml, "team").unwrap_or_default(), repo, address);
    let mut lines: Vec<String> = toml.split_inclusive('\n').map(String::from).collect();
    match lines.iter().position(|l| l.split_once('=').is_some_and(|(key, _)| key.trim() == "team")) {
        Some(at) if value.is_empty() => lines[at] = Some(comment_of(&lines[at]).trim_start()).filter(|c| !c.is_empty()).map_or(String::new(), |c| format!("{c}\n")),
        Some(at) => lines[at] = format!("team = \"{value}\"{}\n", comment_of(&lines[at])),
        None if value.is_empty() => {}
        None => {
            if lines.last().is_some_and(|l| !l.ends_with('\n')) {
                lines.push("\n".into());
            }
            lines.push(format!("team = \"{value}\"\n"));
        }
    }
    lines.concat()
}

/// The comment after the value of a line, with the space before it.
fn comment_of(line: &str) -> String {
    let value = line.split_once('=').map_or("", |(_, v)| v.trim());
    let after = value.strip_prefix('"').and_then(|v| v.split_once('"')).map_or(value, |(_, rest)| rest);
    after.find('#').map_or(String::new(), |at| format!(" {}", &after[at..]))
}

/// Writes the entry of a code repo into `extract.toml`, through a link when the file is one.
fn set_entry(home: &Path, repo: &str, address: Option<&Address>) -> std::io::Result<()> {
    let _lock = extract::settings_lock(home)?;
    let path = fs::canonicalize(home.join("extract.toml"))?;
    let (old, mode) = (fs::read_to_string(&path)?, fs::metadata(&path)?.permissions());
    let new = edited(&old, repo, address);
    if new != old {
        crate::write_atomic(&path, &new)?;
        fs::set_permissions(&path, mode)?;
    }
    Ok(())
}

// team/state.json and team/lock.

fn load(home: &Path) -> Value {
    let text = fs::read_to_string(dir(home).join("state.json")).unwrap_or_default();
    serde_json::from_str(&text).ok().filter(Value::is_object).unwrap_or_else(|| json!({}))
}

/// Changes the state and keeps each key that Monot does not know. The caller holds the lock.
fn save(home: &Path, change: impl FnOnce(&mut Value)) -> std::io::Result<()> {
    let mut state = load(home);
    change(&mut state);
    crate::write_atomic(&dir(home).join("state.json"), &state.to_string())
}

/// The object below a key, made new when something else stands there.
fn object<'a>(value: &'a mut Value, key: &str) -> &'a mut Value {
    if !value[key].is_object() {
        value[key] = json!({});
    }
    &mut value[key]
}

/// Writes fields of the state of one code repo.
fn note(home: &Path, repo: &str, fields: Value) -> std::io::Result<()> {
    save(home, |state| {
        let own = object(object(state, "repos"), repo);
        for (key, value) in fields.as_object().into_iter().flatten() {
            own[key] = value.clone();
        }
    })
}

fn stored_folder(home: &Path) -> Option<String> {
    load(home)["folder"].as_str().filter(|id| is_name(id)).map(String::from)
}

/// The own folder id, made once and kept: the username or the name, and 6 random hex digits.
fn own_folder(home: &Path, author: &Author) -> std::io::Result<String> {
    if let Some(id) = stored_folder(home) {
        return Ok(id);
    }
    let base = if author.username.is_empty() { &author.name } else { &author.username };
    let id = format!("{}-{:06x}", ascii_name(base), random()? & 0xff_ffff);
    save(home, |state| state["folder"] = json!(id))?;
    Ok(id)
}

/// The start of a folder id. A letter that is not ASCII is left out, and a name of only such letters is `teammate`.
fn ascii_name(name: &str) -> String {
    let base: String = name.chars().map(|c| if c.is_ascii() { c } else { ' ' }).take(57).collect();
    index::name_of(if base.contains(|c: char| c.is_alphanumeric()) { &base } else { "teammate" })
}

fn random() -> std::io::Result<u64> {
    let mut bytes = [0; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(u64::from_ne_bytes(bytes))
}

/// The lock of everything that changes the state or a clone, or None when another process holds it after the wait.
fn lock(home: &Path, wait: Duration) -> std::io::Result<Option<fs::File>> {
    crate::create_private_dir(&dir(home))?;
    let lock = fs::File::create(dir(home).join("lock"))?;
    let started = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(fs::TryLockError::WouldBlock) if started.elapsed() < wait => std::thread::sleep(Duration::from_millis(50)),
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// Deletes each clone that no entry uses, and nothing else of the folder. The caller holds the lock.
fn tidy(home: &Path) {
    let used: Vec<PathBuf> = entries(&extract::settings_text(home)).iter().map(|(_, a)| a.clone_dir(home)).collect();
    let all = dir(home).join("git");
    if linked(home, &all).is_some() {
        return;
    }
    for entry in fs::read_dir(all).into_iter().flatten().flatten() {
        let clone = entry.file_type().is_ok_and(|t| t.is_dir()) && CLONE.is_match(&entry.file_name().to_string_lossy());
        if clone && !used.contains(&entry.path()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The first link on the way from `team/` to a folder below it. What is behind a link is not Monot's.
fn linked<'a>(home: &Path, folder: &'a Path) -> Option<&'a Path> {
    let team = dir(home);
    folder.ancestors().take_while(|p| *p != team).find(|p| p.is_symlink())
}

// The Git and gh calls.

/// Why a Git step did not end well. The text of Git itself goes nowhere, because it can hold an address or a name.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fail {
    Offline,
    Login,
    Missing,
    Refused,
    Busy,
    Newer,
    Format,
    Git,
    Disk,
    Public,
    NoName,
    NoAnswer,
}

impl Fail {
    /// The reason from what Git wrote to stderr in the C locale.
    fn of(stderr: &str) -> Fail {
        let text = stderr.to_lowercase();
        let says = |words: &[&str]| words.iter().any(|w| text.contains(w));
        if says(&["could not resolve", "couldn't resolve", "timed out", "connection refused", "connection reset", "unreachable", "no route to host", "failed to connect", "could not connect", "couldn't connect"]) {
            Fail::Offline
        } else if says(&["error: 403", "denied to", "read only", "read-only", "not allowed to push", "write access"]) {
            Fail::Refused
        } else if says(&["not found", "does not exist", "does not appear to be a git repository", "could not be found"]) {
            Fail::Missing
        } else if says(&["could not read username", "could not read password", "authentication failed", "permission denied", "host key verification failed"]) {
            Fail::Login
        } else {
            Fail::Git
        }
    }

    /// A call that did not end or start. Only a network call can wait for the server.
    fn ended(e: &RunError, limit: Duration) -> Fail {
        if matches!(e, RunError::Late(..)) && limit == NETWORK { Fail::Offline } else { Fail::Git }
    }

    /// One clause that a time can follow, as in "Could not reach github.com 5 minutes ago".
    fn why(self, address: &Address) -> String {
        let (host, name) = (address.host(), address.name());
        match self {
            Fail::Offline => format!("Could not reach {host}"),
            Fail::Login => format!("Git could not log in to {host}"),
            Fail::Missing => format!("{name} did not exist, or you had no access to it"),
            Fail::Refused | Fail::Busy => format!("{name} did not take a push"),
            Fail::Newer => format!("{name} needs a newer Monot"),
            Fail::Format => format!("Monot could not read monot.json of {name}"),
            Fail::Git => format!("Git could not read {name}"),
            Fail::Disk => "Monot could not write to its folder".into(),
            Fail::Public => format!("{name} was public, so Monot sent nothing"),
            Fail::NoName => "Git had no name or email for you".into(),
            Fail::NoAnswer => "The check of your new memories got no answer".into(),
        }
    }

    /// The stop of a turn on: what is wrong, and on the next line what to do.
    fn stop(self, address: &Address) -> String {
        let (host, name, again) = (address.host(), address.name(), "then run this command again.");
        match self {
            Fail::Offline => format!("Monot could not reach {host}.\nCheck your connection, {again}"),
            Fail::Login | Fail::Git | Fail::NoName | Fail::NoAnswer => format!("Git could not read {name} without a question.\nMake sure that this command works and asks nothing, {again}\n  git ls-remote {}", address.0),
            Fail::Missing => format!("{name} does not exist, or you have no access to it.\nCheck the name, or ask its owner for write access, {again}"),
            Fail::Public => format!("{name} is public, so anyone could read your memories.\nMake it private on GitHub, {again}"),
            Fail::Refused => format!("you cannot push to {name}.\nAsk its owner for write access, {again}"),
            Fail::Busy => format!("other people write to {name} at the same time.\nWait a minute, {again}"),
            Fail::Newer => format!("{name} needs a newer Monot.\nUpdate Monot, {again}\n  {}", crate::INSTALL),
            Fail::Format => format!("Monot cannot read monot.json of {name}.\nAsk your team who changed that file, {again}"),
            Fail::Disk => format!("Monot cannot write to its folder.\nCheck the free space and the permissions of the disk, {again}"),
        }
    }
}

impl From<std::io::Error> for Fail {
    fn from(_: std::io::Error) -> Fail {
        Fail::Disk
    }
}

/// A program in a folder that can ask nothing and that takes nothing from the session or the hook around it.
fn quiet(program: &str, folder: &Path) -> Command {
    let mut cmd = Command::new(program);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        let other = ["GIT_", "CLAUDE", "CODEX", "MONOT"].iter().any(|p| name.starts_with(p)) && !KEPT.contains(&&*name);
        if other || ["SSH_ASKPASS", "GH_FORCE_TTY", "CLICOLOR_FORCE", "LANGUAGE"].contains(&&*name) {
            cmd.env_remove(&key);
        }
    }
    cmd.current_dir(folder)
        .envs([("LC_ALL", "C"), ("GIT_TERMINAL_PROMPT", "0"), ("GIT_ASKPASS", ""), ("SSH_ASKPASS_REQUIRE", "never"), ("GCM_INTERACTIVE", "never")])
        .envs([("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1")])
        .env("GIT_ALLOW_PROTOCOL", protocols());
    cmd
}

/// Only a test of a debug build lets Git read a folder of this disk, and only its own environment can say so.
fn protocols() -> &'static str {
    if cfg!(debug_assertions) && std::env::var_os("MONOT_TEAM_FILE").is_some() { "https:ssh:file" } else { "https:ssh" }
}

fn git_command(folder: &Path) -> Command {
    let mut cmd = quiet("git", folder);
    cmd.args(GIT_SETTINGS.iter().flat_map(|s| ["-c", s]));
    cmd
}

/// The ssh command of a Git call: the person's own one, or `ssh`, and ssh itself never asks.
fn ssh_command(own: Option<String>) -> String {
    let own = own.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).unwrap_or_else(|| "ssh".into());
    let program = own.split_whitespace().next().unwrap_or_default();
    if program.rsplit('/').next() == Some("ssh") { format!("{own} -o BatchMode=yes") } else { own }
}

/// What a setting of Git is in a code repo, which can have its own name, email or key.
fn git_setting(folder: &Path, key: &str) -> Option<String> {
    let (status, out) = update::run_for(git_command(folder).args(["config", "--get", key]), None, LOCAL).ok()?;
    status.success().then(|| out.trim().to_string()).filter(|v| !v.is_empty())
}

/// The name and the email that a commit in a code repo gets.
struct Signer {
    name: String,
    email: String,
}

impl Signer {
    fn of(folder: &Path) -> Option<Signer> {
        git_setting(folder, "user.name")?;
        git_setting(folder, "user.email")?;
        let (status, out) = update::run_for(git_command(folder).args(["var", "GIT_AUTHOR_IDENT"]), None, LOCAL).ok()?;
        let (name, rest) = out.split_once(" <").filter(|_| status.success())?;
        Some(Signer { name: name.into(), email: rest.split_once('>')?.0.into() })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Seen {
    Public,
    /// For everybody in the company of its owner.
    Internal,
    Private,
    Unknown,
}

fn seen(reply: &Value) -> Seen {
    match (reply["visibility"].as_str(), reply["private"].as_bool()) {
        (Some("public"), _) | (_, Some(false)) => Seen::Public,
        (Some("internal"), _) => Seen::Internal,
        (_, Some(true)) => Seen::Private,
        _ => Seen::Unknown,
    }
}

/// What the person's own `gh` says about a path of the host of the memory repo. `{repo}` stands for the memory repo.
fn ask_gh(folder: &Path, address: &Address, path: &str) -> Value {
    let identity = address.identity();
    let Some(c) = GH_REPO.captures(&identity) else {
        return Value::Null;
    };
    let run = update::run_for(quiet("gh", folder).args(["api", "--hostname", &c[1], &path.replace("{repo}", &c[2])]), None, GH);
    run.ok().filter(|(status, _)| status.success()).and_then(|(_, out)| serde_json::from_str(&out).ok()).unwrap_or_default()
}

/// Who can see the memory repo.
fn visibility(folder: &Path, address: &Address) -> Seen {
    seen(&ask_gh(folder, address, "repos/{repo}"))
}

/// One file of the memory repo, as `git ls-tree` names it. A path that is not UTF-8 holds a character that no check lets pass.
#[derive(Debug, PartialEq)]
struct Item {
    mode: String,
    oid: String,
    size: Option<u64>,
    path: String,
}

fn items(listing: &[u8]) -> Vec<Item> {
    listing
        .split(|b| *b == 0)
        .filter_map(|line| {
            let line = String::from_utf8_lossy(line).into_owned();
            let (about, path) = line.split_once('\t')?;
            let [mode, _, oid, size] = about.split_whitespace().collect::<Vec<_>>()[..] else {
                return None;
            };
            Some(Item { mode: mode.into(), oid: oid.into(), size: size.parse().ok(), path: path.into() })
        })
        .collect()
}

/// The contents in the answer of `git cat-file --batch`, in the order of the question.
fn contents(mut out: &[u8]) -> Vec<&[u8]> {
    let mut all = vec![];
    while let Some(end) = out.iter().position(|b| *b == b'\n') {
        let size = std::str::from_utf8(&out[..end]).ok().and_then(|head| head.rsplit(' ').next()?.parse::<usize>().ok());
        let Some(text) = size.and_then(|size| out.get(end + 1..end + 1 + size)) else {
            break;
        };
        all.push(text);
        out = out.get(end + 2 + text.len()..).unwrap_or_default();
    }
    all
}

/// What a commit changes in the own folder: the files that it writes, and the names that it takes out.
#[derive(Default)]
struct Change {
    files: BTreeMap<String, String>,
    gone: Vec<String>,
}

impl Change {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.gone.is_empty()
    }
}

/// The bare clone of a memory repo in `team/git/`. The caller holds the lock, so one process works in it.
struct Bare {
    dir: PathBuf,
    address: Address,
    ssh: String,
}

impl Bare {
    fn new(home: &Path, address: &Address, code_repo: &Path) -> Bare {
        let own = std::env::var("GIT_SSH_COMMAND").ok().or_else(|| git_setting(code_repo, "core.sshCommand"));
        Bare { dir: address.clone_dir(home), address: address.clone(), ssh: ssh_command(own) }
    }

    /// A Git call in the clone, with an index of its own.
    fn command(&self, args: &[&str], signer: Option<&Signer>) -> Command {
        let mut cmd = git_command(&self.dir);
        if std::env::var_os("GIT_SSH").is_none() {
            cmd.env("GIT_SSH_COMMAND", &self.ssh);
        }
        if let Some(s) = signer {
            cmd.envs([("GIT_AUTHOR_NAME", &s.name), ("GIT_COMMITTER_NAME", &s.name), ("GIT_AUTHOR_EMAIL", &s.email), ("GIT_COMMITTER_EMAIL", &s.email)]);
        }
        cmd.arg("--git-dir").arg(&self.dir).args(args).env("GIT_INDEX_FILE", self.dir.join("own.index"));
        cmd
    }

    /// Runs Git in the clone, and gives if it worked, stdout and stderr.
    fn run(&self, args: &[&str], stdin: &[u8], signer: Option<&Signer>, limit: Duration) -> Result<(bool, Vec<u8>, String), Fail> {
        // A file and no pipe: an ssh that stays for the next call keeps stderr open.
        let errors = self.dir.join("stderr");
        let mut file = fs::File::options().create(true).truncate(true).read(true).write(true).open(&errors)?;
        fs::remove_file(&errors)?;
        let mut cmd = self.command(args, signer);
        cmd.stderr(Stdio::from(file.try_clone()?));
        let (status, out) = update::run_bytes(&mut cmd, Some(stdin), limit).map_err(|e| Fail::ended(&e, limit))?;
        let mut said = vec![];
        file.rewind()?;
        file.read_to_end(&mut said)?;
        Ok((status.success(), out, String::from_utf8_lossy(&said).into_owned()))
    }

    /// A step on the clone alone that has to work.
    fn step(&self, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>, Fail> {
        self.signed(args, stdin, None)
    }

    fn signed(&self, args: &[&str], stdin: &[u8], signer: Option<&Signer>) -> Result<Vec<u8>, Fail> {
        match self.run(args, stdin, signer, LOCAL)? {
            (true, out, _) => Ok(out),
            _ => Err(Fail::Git),
        }
    }

    fn line(&self, args: &[&str], stdin: &[u8]) -> Result<String, Fail> {
        Ok(String::from_utf8_lossy(&self.step(args, stdin)?).trim().to_string())
    }

    /// The commit of the server's `main`, or None for an empty memory repo. A clone that a killed run broke is made again.
    fn fetch(&self) -> Result<Option<String>, Fail> {
        match self.fetch_once() {
            Err(Fail::Git) => {
                fs::remove_dir_all(&self.dir)?;
                self.fetch_once()
            }
            done => done,
        }
    }

    fn fetch_once(&self) -> Result<Option<String>, Fail> {
        crate::create_private_dir(&self.dir)?;
        self.step(&["init", "-q", "--bare", "--template="], b"")?;
        let main = format!("+{MAIN}:{MAIN}");
        let (done, _, said) = self.run(&["fetch", "-q", "--no-tags", "--no-recurse-submodules", "--", &self.address.0, &main], b"", None, NETWORK)?;
        match done {
            true => self.line(&["rev-parse", "--verify", "-q", &format!("{MAIN}^{{commit}}")], b"").map(Some),
            false if said.to_lowercase().contains("couldn't find remote ref") => Ok(None),
            false => Err(Fail::of(&said)),
        }
    }

    fn list(&self, tip: &str, path: &str) -> Result<Vec<Item>, Fail> {
        Ok(items(&self.step(&["ls-tree", "-r", "-z", "-l", "--full-tree", tip, "--", path], b"")?))
    }

    fn read(&self, items: &[&Item]) -> Result<Vec<Vec<u8>>, Fail> {
        let oids: String = items.iter().map(|i| format!("{}\n", i.oid)).collect();
        let out = self.step(&["cat-file", "--batch"], oids.as_bytes())?;
        let all: Vec<Vec<u8>> = contents(&out).into_iter().map(<[u8]>::to_vec).collect();
        if all.len() == items.len() { Ok(all) } else { Err(Fail::Git) }
    }

    /// Whether the memory repo has its `monot.json`. A format that this version does not know is an error.
    fn has_format(&self, tip: &str) -> Result<bool, Fail> {
        let all = self.list(tip, "monot.json")?;
        let Some(item) = all.first() else {
            return Ok(false);
        };
        if item.path != "monot.json" || !small_file(item) {
            return Err(Fail::Format);
        }
        let bytes = self.read(&[item])?.concat();
        match serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v["format"].as_u64()) {
            Some(1..=FORMAT) => Ok(true),
            Some(newer) if newer > FORMAT => Err(Fail::Newer),
            _ => Err(Fail::Format),
        }
    }

    /// The oldest commit first: who changed each `author.json` last, by folder id.
    fn emails(&self, tip: &str, repo: &str) -> Result<Vec<(String, String)>, Fail> {
        let paths = format!(":(glob){repo}/*/author.json");
        let log = self.step(&["log", "--no-show-signature", "--format=%x00%ae", "--name-only", tip, "--", &paths], b"")?;
        Ok(last_emails(&String::from_utf8_lossy(&log)))
    }

    /// Changes the own folder on the server as `plan` says for the tip, and leaves each other file there as it is, also in
    /// the own folder. A push that another person beat starts again from their commit, with a new plan. `before` gets each
    /// commit before its push. Gives false when the server had it all.
    fn send(&self, mut tip: Option<String>, own: &str, signer: &Signer, plan: &dyn Fn(Option<&str>) -> Result<Change, Fail>, before: &dyn Fn(&str) -> Result<(), Fail>) -> Result<bool, Fail> {
        let mut refused = 0;
        for tried in 1..=TRIES {
            let Some(commit) = self.commit(tip.as_deref(), own, &plan(tip.as_deref())?, signer)? else {
                return Ok(false);
            };
            if before(&commit).and_then(|()| self.push(&commit))? {
                return Ok(true);
            }
            let now = self.fetch_later(tried)?;
            refused = if now == tip { refused + 1 } else { 0 };
            if refused == REFUSALS {
                return Err(Fail::Refused);
            }
            tip = now;
        }
        Err(Fail::Busy)
    }

    /// Waits a random time first, so that machines that push at once do not meet again.
    fn fetch_later(&self, tried: u64) -> Result<Option<String>, Fail> {
        std::thread::sleep(Duration::from_millis(50 + random()? % (100 * tried)));
        self.fetch()
    }

    /// Gives false when the server answered and did not take the commit.
    fn push(&self, commit: &str) -> Result<bool, Fail> {
        let to = format!("{commit}:{MAIN}");
        let (done, out, said) = self.run(&["push", "--porcelain", "--no-verify", "--", &self.address.0, &to], b"", None, NETWORK)?;
        if done || rejected(&out) { Ok(done) } else { Err(Fail::of(&said)) }
    }

    /// Each commit of the history of the tip, on a line of its own. A commit that the clone does not have is no error.
    fn history(&self, tip: &str) -> Result<String, Fail> {
        self.line(&["rev-list", tip], b"")
    }

    /// A commit with the change over the tip, or None when the tip has it.
    fn commit(&self, tip: Option<&str>, own: &str, change: &Change, signer: &Signer) -> Result<Option<String>, Fail> {
        if change.is_empty() {
            return Ok(None);
        }
        let tree = self.tree(tip, own, change)?;
        let mut args = vec!["commit-tree", &tree, "-m", "Update a folder of Monot"];
        if let Some(tip) = tip {
            if self.line(&["rev-parse", &format!("{tip}^{{tree}}")], b"")? == tree {
                return Ok(None);
            }
            args.extend(["-p", tip]);
        }
        let commit = self.signed(&args, b"", Some(signer))?;
        Ok(Some(String::from_utf8_lossy(&commit).trim().to_string()))
    }

    /// The tree of the tip with the change in the own folder, and with `monot.json` when it is missing.
    fn tree(&self, tip: Option<&str>, own: &str, change: &Change) -> Result<String, Fail> {
        for left in ["own.index", "own.index.lock"] {
            let _ = fs::remove_file(self.dir.join(left));
        }
        let mut all: Vec<(String, String)> = change.files.iter().map(|(name, text)| (format!("{own}/{name}"), text.clone())).collect();
        if let Some(tip) = tip {
            self.step(&["read-tree", tip], b"")?;
        }
        if !tip.map_or(Ok(false), |tip| self.has_format(tip))? {
            all.push(("monot.json".into(), format!("{{\"format\": {FORMAT}}}\n")));
        }
        let mut lines: String = change.gone.iter().map(|name| format!("0 {}\t{own}/{name}\0", "0".repeat(40))).collect();
        for (path, text) in all {
            lines += &format!("100644 {} 0\t{path}\0", self.line(&["hash-object", "-w", "--stdin"], text.as_bytes())?);
        }
        self.step(&["update-index", "-z", "--index-info"], lines.as_bytes())?;
        self.line(&["write-tree"], b"")
    }
}

/// Whether the server answered a push and refused the ref. Without an answer the reason is in stderr.
fn rejected(porcelain: &[u8]) -> bool {
    porcelain.split(|b| *b == b'\n').any(|line| line.starts_with(b"!"))
}

/// The folder ids in a log of newest commits first, turned round, each with the email of its newest commit.
fn last_emails(log: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = vec![];
    for commit in log.split('\0') {
        let mut lines = commit.lines();
        let email = lines.next().unwrap_or_default();
        for id in lines.filter_map(|path| path.strip_suffix("/author.json")?.rsplit('/').next()) {
            let last = match all.iter().position(|(known, _)| known == id) {
                Some(at) => all.remove(at).1,
                None => email.to_string(),
            };
            all.push((id.to_string(), last));
        }
    }
    all.reverse();
    all
}

// The checks of a file that another install wrote.

/// Where a path of the memory repo points, for the code repo that it is read for.
#[derive(Debug, PartialEq)]
enum Place<'a> {
    Author(&'a str),
    Memory(&'a str, &'a str),
    Removal(&'a str, &'a str),
}

fn place<'a>(repo: &str, path: &'a str) -> Option<Place<'a>> {
    let (id, file) = path.strip_prefix(repo)?.strip_prefix('/')?.split_once('/')?;
    // In the folder of a code repo below another one, `removed` is the folder of a person's removals.
    if !is_name(id) || index::NO_PERSON.contains(&id) {
        return None;
    }
    let stem = |file: &'a str| file.strip_suffix(".md").filter(|stem| is_name(stem));
    match file.strip_prefix("removed/") {
        Some(file) => stem(file).map(|stem| Place::Removal(id, stem)),
        None if file == "author.json" => Some(Place::Author(id)),
        None => stem(file).map(|stem| Place::Memory(id, stem)),
    }
}

/// A folder id or the stem of a memory: equal to its own `name_of` form, so it holds no dot, slash or control character.
/// Only ASCII, because a disk can take two other names for one.
fn is_name(text: &str) -> bool {
    text.is_ascii() && index::name_of(text) == text
}

fn small_file(item: &Item) -> bool {
    item.mode == "100644" && item.size.is_some_and(|size| size <= MAX_BYTES)
}

/// The time in milliseconds of `team 2026-12-30T09:12:44Z`, also with milliseconds. It is not more than a day after `now`.
fn source_time(source: &str, now: u64) -> Option<u64> {
    let stamp = source.strip_prefix("team ")?;
    let secs = record::parse_iso(stamp)?;
    let ms = match stamp.get(19..)? {
        "Z" => 0,
        rest => rest.strip_prefix('.')?.strip_suffix('Z').filter(|ms| ms.len() == 3)?.parse().ok()?,
    };
    // A day such as 2026-02-31 reads as another one.
    Some(secs * 1000 + ms).filter(|at| record::iso(secs)[..19] == stamp[..19] && *at <= now + AHEAD)
}

/// Whether an address names a memory of a folder of this code repo.
fn is_memory(repo: &str, address: &str) -> bool {
    address.strip_prefix("team/").is_some_and(|path| matches!(place(repo, &format!("{path}.md")), Some(Place::Memory(..))))
}

/// A text without a control character, which a terminal or an assistant reads in its own way. Lines can end as on Windows.
fn is_plain(text: &str) -> bool {
    text.replace("\r\n", "\n").chars().all(|c| !c.is_control() || c == '\n' || c == '\t')
}

/// A memory that may come in: a decision, gotcha or pointer of this code repo. Gives its time and the text for the disk,
/// which holds only the fields that the checks and the assistant read.
fn memory_file(repo: &str, text: &str, now: u64) -> Option<(u64, String)> {
    let m = index::parse(text);
    let sent = index::SENT_KINDS.contains(&m.kind.as_str()) && m.scope == repo;
    let ms = source_time(&m.source, now).filter(|_| sent && (m.replaces.is_empty() || is_memory(repo, &m.replaces)))?;
    // `parse` takes the quotes off both ends of a value, so none can stand there.
    let value = |v: &str| index::squash(v).trim_matches([' ', '"', '\'']).to_string();
    let (name, description) = (value(&m.name), value(&m.description));
    Some((ms, index::render(&Memory { name, description, kind: m.kind, scope: m.scope, source: m.source, replaces: m.replaces, body: m.body, ..Memory::default() })))
}

/// A removal file names a memory of a folder of this code repo, and has no body. Gives its time and the text for the disk.
fn removal_file(repo: &str, text: &str, now: u64) -> Option<(u64, String)> {
    let m = index::parse(text);
    let ms = source_time(&m.source, now).filter(|_| m.body.is_empty() && is_memory(repo, &m.removes))?;
    Some((ms, format!("---\nremoves: {}\nsource: {}\n---\n", m.removes, m.source)))
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Author {
    name: String,
    username: String,
}

impl Author {
    fn parse(text: &str) -> Option<Author> {
        let v: Value = serde_json::from_str(text).ok()?;
        Some(Author { name: clean_name(v["name"].as_str()?), username: clean_username(v["username"].as_str().unwrap_or("")) })
    }

    fn json(&self) -> String {
        format!("{}\n", json!({"name": self.name, "username": self.username}))
    }

    fn shown(&self) -> String {
        if self.username.is_empty() { self.name.clone() } else { format!("{} ({})", self.name, self.username) }
    }
}

/// A name goes into the context of an assistant, so only letters, digits, spaces and `.-'` stay. Four letters of Hangul
/// show as nothing.
fn clean_name(name: &str) -> String {
    let unseen = ['\u{115f}', '\u{1160}', '\u{3164}', '\u{ffa0}'];
    let kept: String = name.chars().filter(|c| c.is_alphanumeric() && !unseen.contains(c) || " .-'".contains(*c)).collect();
    let kept = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    kept.chars().take(NAME_CHARS).collect::<String>().trim_end().to_string()
}

fn clean_username(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(NAME_CHARS).collect()
}

/// The own author: `team_name` of the settings or else the name of Git, which can be an email.
fn own_author(toml: &str, signer: &Signer, username: String) -> Author {
    let set = extract::setting(toml, "team_name").map(|n| clean_name(&n)).filter(|n| !n.is_empty());
    let name = set.unwrap_or_else(|| clean_name(signer.name.split('@').next().unwrap_or_default()));
    let name = if name.is_empty() { if username.is_empty() { "Teammate".into() } else { username.clone() } } else { name };
    Author { name, username }
}

/// What one folder of the memory repo gives to this machine.
#[derive(Default)]
struct Folder {
    author: Option<Author>,
    /// The path in the folder, the time in milliseconds and the text, newest first.
    files: Vec<(String, u64, String)>,
}

impl Folder {
    fn memories(&self) -> usize {
        self.files.iter().filter(|(path, ..)| !path.contains('/')).count()
    }
}

/// The accepted files of a code repo by folder id, without the memories of the own folder.
#[derive(Default)]
struct Received {
    /// The commit of the server that has them.
    tip: Option<String>,
    folders: BTreeMap<String, Folder>,
    /// The memories of the own folder on the server.
    sent: usize,
    left_out: usize,
}

impl Received {
    /// The files to read, by their paths, sizes and modes. Counts the memories of the own folder and what is left out.
    fn sift<'a>(&mut self, repo: &str, own: &str, all: &'a [Item]) -> Vec<&'a Item> {
        let (mut wanted, mut total) = (vec![], 0);
        for item in all {
            let size = item.size.unwrap_or(0);
            match place(repo, &item.path).filter(|_| small_file(item)) {
                Some(Place::Memory(id, _)) if id == own => self.sent += 1,
                Some(_) if total + size <= MAX_TOTAL => {
                    total += size;
                    wanted.push(item);
                }
                _ => self.left_out += 1,
            }
        }
        wanted
    }

    /// Reads and checks files that are small enough, and counts each one that a check refuses.
    fn take_all(&mut self, clone: &Bare, repo: &str, wanted: &[&Item]) -> Result<(), Fail> {
        let (scanner, now) = (Scanner::new(), crate::now_ms() as u64);
        for batch in wanted.chunks(BATCH) {
            for (item, bytes) in batch.iter().zip(clone.read(batch)?) {
                self.left_out += usize::from(self.accept(repo, &item.path, &bytes, &scanner, now).is_none());
            }
            self.trim();
        }
        Ok(())
    }

    fn accept(&mut self, repo: &str, path: &str, bytes: &[u8], scanner: &Scanner, now: u64) -> Option<()> {
        let text = std::str::from_utf8(bytes).ok().filter(|text| is_plain(text) && scanner.redact(text).1.is_empty())?;
        let (id, path, (ms, text)) = match place(repo, path)? {
            Place::Author(id) => {
                let author = Author::parse(text)?;
                self.folders.entry(id.into()).or_default().author = Some(author);
                return Some(());
            }
            Place::Memory(id, stem) => (id, format!("{stem}.md"), memory_file(repo, text, now)?),
            Place::Removal(id, stem) => (id, format!("removed/{stem}.md"), removal_file(repo, text, now)?),
        };
        self.folders.entry(id.into()).or_default().files.push((path, ms, text));
        Some(())
    }

    /// Keeps the newest files of each folder.
    fn trim(&mut self) {
        for folder in self.folders.values_mut() {
            folder.files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            self.left_out += folder.files.len().saturating_sub(MAX_FILES);
            folder.files.truncate(MAX_FILES);
        }
    }

    /// Gives each folder the name to show. `emails` has the folder ids in the order in which people came. Of two people with
    /// one name, no username and different emails, the second one gets a number.
    fn name(&mut self, emails: &[(String, String)]) {
        let email = |id: &str| emails.iter().find(|(known, _)| known == id).map_or("", |(_, email)| email.as_str());
        let mut names: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        let rank = |id: &str| emails.iter().position(|(known, _)| known == id).unwrap_or(emails.len());
        let mut order: Vec<(&String, &mut Folder)> = self.folders.iter_mut().collect();
        order.sort_by_key(|(id, _)| rank(id));
        for (id, folder) in order {
            let mut author = folder.author.take().unwrap_or_default();
            if author.name.is_empty() {
                author.name = if author.username.is_empty() { id.clone() } else { author.username.clone() };
            }
            if author.username.is_empty() {
                author.name += &number(names.entry(author.name.to_lowercase()).or_default(), email(id));
            }
            folder.author = Some(author);
        }
    }

    /// The addresses that a removal takes away, each with the latest time of one in milliseconds.
    fn removals(&self) -> BTreeMap<String, u64> {
        let mut all = BTreeMap::new();
        for (_, at, text) in self.folders.values().flat_map(|folder| &folder.files).filter(|(path, ..)| path.starts_with(REMOVED)) {
            let latest = all.entry(index::parse(text).removes).or_insert(*at);
            *latest = *at.max(latest);
        }
        all
    }

    /// The memories of other folders, and the people who sent one. A person with two machines has two folders and one name.
    fn memories(&self, own: &str) -> (usize, usize) {
        let senders: Vec<&Folder> = self.folders.iter().filter(|(id, f)| *id != own && f.memories() > 0).map(|(_, f)| f).collect();
        let names: BTreeSet<Option<String>> = senders.iter().map(|f| f.author.as_ref().map(Author::shown)).collect();
        (senders.iter().map(|f| f.memories()).sum(), names.len())
    }
}

/// What follows a name: nothing for the first email that has it, ` 2` for the second one.
fn number<'a>(same: &mut Vec<&'a str>, email: &'a str) -> String {
    let at = same.iter().position(|known| *known == email).unwrap_or_else(|| {
        same.push(email);
        same.len() - 1
    });
    if at == 0 { String::new() } else { format!(" {}", at + 1) }
}

/// Reads and checks the files of a code repo at a commit. It writes nothing outside the clone.
// ken: reads and scans every file each time; compare with the files on the disk first when a team has thousands.
fn receive(clone: &Bare, tip: Option<&str>, repo: &str, own: &str) -> Result<Received, Fail> {
    let mut got = Received { tip: tip.map(String::from), ..Received::default() };
    let Some(tip) = tip else {
        return Ok(got);
    };
    clone.has_format(tip)?;
    let all = clone.list(tip, &format!("{repo}/"))?;
    let wanted = got.sift(repo, own, &all);
    got.take_all(clone, repo, &wanted)?;
    got.name(&clone.emails(tip, repo)?);
    Ok(got)
}

fn files_below(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .flat_map(|e| if e.file_type().is_ok_and(|t| t.is_dir()) { files_below(&e.path()) } else { vec![e.path()] })
        .collect()
}

/// Deletes the empty folders of people below the folder of a code repo, and that one when it is empty.
fn prune(base: &Path) {
    for entry in fs::read_dir(base).into_iter().flatten().flatten().filter(|e| is_name(&e.file_name().to_string_lossy())) {
        let _ = fs::remove_dir(entry.path().join("removed"));
        let _ = fs::remove_dir(entry.path());
    }
    let _ = fs::remove_dir(base);
}

/// Whether a path in the folder of a code repo is one that Monot writes, or a temporary file of `write_atomic`.
fn is_written(path: &str) -> bool {
    let fits = |path: &str| place("", &format!("/{path}")).is_some();
    match path.rsplit_once(".tmp") {
        Some((stem, id)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => fits(&format!("{stem}.md")) || fits(&format!("{stem}.json")),
        _ => fits(path),
    }
}

/// The files that `team/<code repo>/` holds after a get, each with its text and its time.
fn wanted(base: &Path, own: &str, got: &Received) -> BTreeMap<PathBuf, (String, Option<SystemTime>)> {
    let mut all = BTreeMap::new();
    for (id, folder) in &got.folders {
        if let Some(author) = folder.author.as_ref().filter(|_| id != own) {
            let text = json!({"name": author.name, "username": author.username}).to_string();
            all.insert(base.join(id).join("author.json"), (text, None));
        }
        for (path, ms, text) in &folder.files {
            // The index reads a file again only when its size or its time changed, so the text sets the part below the millisecond.
            let below = u64::from_str_radix(&crate::fnv(text), 16).unwrap_or(0) % 1_000_000;
            all.insert(base.join(id).join(path), (text.clone(), Some(UNIX_EPOCH + Duration::from_millis(*ms) + Duration::from_nanos(below))));
        }
    }
    all
}

/// Writes a file with its time, or gives false when it has both.
fn write_if_new(path: &Path, text: &str, time: Option<SystemTime>) -> std::io::Result<bool> {
    let timed = || time.is_none() || fs::metadata(path).and_then(|m| m.modified()).ok() == time;
    if fs::read(path).is_ok_and(|old| old == text.as_bytes()) && timed() {
        return Ok(false);
    }
    crate::write_atomic(path, text)?;
    if let Some(time) = time {
        fs::File::options().write(true).open(path)?.set_modified(time)?;
    }
    Ok(true)
}

/// The files that Monot wrote into the folder of a code repo, without the own removals that wait to be sent.
fn written_before(base: &Path, own: &str) -> Vec<PathBuf> {
    let removals = base.join(own).join("removed");
    let written = |p: &Path| p.strip_prefix(base).ok().and_then(Path::to_str).is_some_and(is_written);
    let waits = |p: &Path| p.parent() == Some(&removals) && fs::read_to_string(p).is_ok_and(|text| removal::waits(&text));
    files_below(base).into_iter().filter(|p| written(p) && !waits(p)).collect()
}

/// Makes `team/<code repo>/` hold the received files, deletes what Monot wrote before, and gives how many it wrote and
/// deleted, and how many memories of teammates it did not have before. An own removal that waits to be sent stays, and
/// so does any other file. The caller holds `memory_lock`. A run after a kill ends in the same state.
fn store(home: &Path, repo: &str, own: &str, got: &Received) -> std::io::Result<(usize, usize, usize)> {
    let base = dir(home).join(repo);
    if let Some(link) = linked(home, &base) {
        return Err(std::io::Error::other(format!("{} is a link, and Monot changes nothing through a link", link.display())));
    }
    let (wanted, mut new, mut gone, mut received) = (wanted(&base, own, got), 0, 0, 0);
    for path in written_before(&base, own).iter().filter(|p| !wanted.contains_key(*p)) {
        fs::remove_file(path)?;
        gone += 1;
    }
    for (path, (text, time)) in wanted.iter().filter(|(path, (text, _))| !removal::is_other(path, text)) {
        // A link in the place of a person's folder gives way to the folder.
        if let Some(link) = linked(home, path.parent().unwrap_or(&base)) {
            fs::remove_file(link)?;
        }
        let first = is_first_memory(path, &base);
        new += usize::from(write_if_new(path, text, *time)?);
        received += usize::from(first);
    }
    prune(&base);
    Ok((new, gone, received))
}

/// Whether the file is a memory that this machine does not have yet. A memory lies in the folder of its person: an
/// `author.json` is not one, and a removal lies one folder below.
fn is_first_memory(path: &Path, base: &Path) -> bool {
    !path.exists() && path.extension().is_some_and(|x| x == "md") && path.parent().and_then(Path::parent) == Some(base)
}

// The job.

/// Starts the job for a change that a tool of the MCP server made. It has no session, so it calls no model. In OpenCode,
/// `detach` writes a line to stdout, and here stdout belongs to the protocol, so this starts the process itself.
pub(crate) fn start_from_tool(folder: &Path) -> crate::Result<()> {
    let mut child = Command::new(crate::exe()?)
        .args(["team", "--job"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    child.stdin.take().ok_or("no stdin")?.write_all(json!({"cwd": folder}).to_string().as_bytes())?;
    // The server lives on, so something has to take the exit of the job.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The code repo in the address of a memory in the team memory.
pub(crate) fn repo_of(address: &str) -> Option<&str> {
    address.strip_prefix("team/")?.rsplitn(3, '/').nth(2).filter(|repo| is_memory(repo, address))
}

/// Takes a teammate's memory away for the whole team: the file that says so hides it here at once, and the next job sends
/// it. `at` is the time of the memory in seconds, which can be ahead of this clock. The caller holds `memory_lock`. Gives
/// the name of the memory repo.
pub(crate) fn remove(home: &Path, address: &str, at: u64) -> Result<String, String> {
    let on = repo_of(address).and_then(|repo| Some((repo, memory_repo(home, repo)?)));
    let (repo, memory_repo) = on.ok_or_else(|| format!("no memory at {address}"))?;
    let own = stored_folder(home).ok_or_else(|| format!("not deleted: {}", no_folder(&memory_repo)))?;
    let at = at.max(crate::now_secs());
    removal::add(home, repo, &own, address, at).map_err(|e| format!("not deleted: {e}"))?;
    show_without(home, repo, &BTreeMap::from([(address.to_string(), at * 1000)]));
    Ok(memory_repo.name())
}

/// Shows again what a memory hid on this machine alone that is deleted now, or that one of these removals takes away. The
/// next job does the same, so a file that cannot be deleted is no error here. The caller holds `memory_lock`.
pub(crate) fn show_without(home: &Path, repo: &str, removals: &BTreeMap<String, u64>) {
    let _ = removal::show(home, repo, &stored_folder(home).unwrap_or_default(), removals);
}

/// The address of the memory that hides another one on this machine alone. `address` is the one that a search knows it by.
pub(crate) fn winner_of(home: &Path, repo: &str, address: &str) -> Option<String> {
    let own = address.strip_prefix(repo).and_then(|path| path.strip_prefix('/')).map(|stem| format!("team/{repo}/{}/{}", stored_folder(home).unwrap_or_default(), index::sent_stem(stem)));
    let address = own.unwrap_or_else(|| address.into());
    removal::hidden(home, repo).into_iter().find(|hidden| hidden.address == address).map(|hidden| hidden.winner)
}

/// What the team has to do with an own memory.
pub(crate) struct InTeam {
    /// The name of the memory repo, when this machine sent the memory there.
    pub sent_to: Option<String>,
    /// The addresses of the teammates' memories that are out of sight here because this one says the same.
    pub same: Vec<String>,
}

impl InTeam {
    /// None for a memory of no code repo with team memory.
    pub fn of(home: &Path, address: &str, path: &Path) -> Option<InTeam> {
        let (repo, stem) = address.rsplit_once('/')?;
        let memory_repo = memory_repo(home, repo)?;
        let (state, own) = (load(home), stored_folder(home).unwrap_or_default());
        let record = &send::sent_to(&state["repos"][repo], &memory_repo)["files"][index::sent_stem(stem)];
        let changed = fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map_or(0, |at| at.as_millis() as i64);
        let same = send::same_as(home, repo, &own, stem, &fs::read_to_string(path).unwrap_or_default(), changed);
        let sent = record["oid"].is_string() && record["out"] != true;
        Some(InTeam { sent_to: sent.then(|| memory_repo.name()), same })
    }
}

/// Starts the job for a session when a code repo is on. The job finds out if it is the session's one, because that can need
/// a Git call. It gets the folder, and the transcript, which says what model the session has. It never gets the hook's whole
/// input.
pub fn start(input: &Value) -> crate::Result<()> {
    if !is_used(&crate::home()) {
        return Ok(());
    }
    crate::detach(&["team", "--job"], Some(&json!({"cwd": input["cwd"], "coding_agent": input["coding_agent"], "transcript_path": input["transcript_path"]})))
}

/// `monot team --job`, one at a time: gets the files of the others for the session's code repo, and then sends the own ones
/// that may go.
pub fn job() -> crate::Result<()> {
    let home = crate::home();
    let input = crate::read_input()?;
    let Some(repo) = git::Repo::find(input["cwd"].as_str().unwrap_or("")) else {
        return Ok(());
    };
    // A code repo without team memory gets no folder and no lock.
    if memory_repo(&home, &repo.identity).is_none() {
        return Ok(());
    }
    // A job that runs can have read the files before the change or the session that starts this one.
    let Some(_lock) = lock(&home, LOCK_WAIT)? else {
        return Ok(());
    };
    // Read after the wait, in which the person can turn the code repo off.
    let Some(address) = memory_repo(&home, &repo.identity) else {
        return Ok(());
    };
    tidy(&home);
    // Only numbers: no address, no name and no text of a memory.
    let mut event = json!({"event": "team", "failed": 0});
    let done = exchange(&home, &repo, &address, &input, &mut event);
    if done.is_err() {
        event["failed"] = json!(1);
    }
    note(&home, &repo.identity, outcome(done, &address))?;
    if event["failed"] == 1 || event["people"].is_number() {
        crate::log(event);
    }
    Ok(())
}

/// What the state file keeps of a run that ended.
fn outcome(done: Result<(), Fail>, address: &Address) -> Value {
    let now = crate::now_ms() as u64;
    match done {
        Ok(()) => json!({"ok_at": now}),
        Err(fail) => json!({"error": fail.why(address), "error_at": now, "update": fail == Fail::Newer, "public": fail == Fail::Public}),
    }
}

/// Gets and then sends, and puts the counts into the event of the log. An event without counts is of a code repo that the
/// person turned off since the job started.
fn exchange(home: &Path, repo: &git::Repo, address: &Address, input: &Value, event: &mut Value) -> Result<(), Fail> {
    let own = stored_folder(home).unwrap_or_default();
    let clone = Bare::new(home, address, &repo.folder);
    let tip = clone.fetch()?;
    let Some((got, new, gone, received)) = get(home, repo, address, &clone, tip.as_deref(), &own)? else {
        return Ok(());
    };
    let (memories, people) = got.memories(&own);
    note(home, &repo.identity, json!({"received_at": crate::now_ms() as u64, "sent": got.sent, "error": ""}))?;
    for (key, n) in [("people", people), ("memories", memories), ("new", new), ("received", received), ("gone", gone), ("left_out", got.left_out)] {
        event[key] = json!(n);
    }
    let Some(sender) = Sender::of(home, repo, address, &clone, &own, &got)? else {
        return Ok(());
    };
    let go_on = || sender.goes_on();
    let (mut check, mut done) = (Check::of(home, input, &go_on), Done::default());
    let ended = sender.run(check.as_mut(), &mut done);
    let [pairs, same, outdated] = done.pairs;
    for (key, n) in [("asked", done.asked), ("pairs", pairs), ("same", same), ("outdated", outdated), ("calls", done.calls), ("sent", done.sent), ("withdrawn", done.withdrawn)] {
        event[key] = json!(n);
    }
    (event["tokens_in"], event["tokens_out"]) = (json!(done.tokens.0), json!(done.tokens.1));
    if let Some(check) = check {
        note(home, &repo.identity, json!({"failed_model": check.failed()}))?;
    }
    ended
}

/// Checks and stores what the others sent. None when the person turned the code repo off since the job started.
fn get(home: &Path, repo: &git::Repo, address: &Address, clone: &Bare, tip: Option<&str>, own: &str) -> Result<Option<(Received, usize, usize, usize)>, Fail> {
    let got = receive(clone, tip, &repo.identity, own)?;
    let _lock = extract::memory_lock(home).map_err(|_| Fail::Disk)?;
    if memory_repo(home, &repo.identity).as_ref() != Some(address) {
        return Ok(None);
    }
    let (new, gone, received) = store(home, &repo.identity, own, &got)?;
    // Before the job asks a model, which can take minutes: nobody misses both memories of a pair.
    removal::show(home, &repo.identity, own, &got.removals())?;
    Ok(Some((got, new, gone, received)))
}

// The commands that a person types.

/// The code repo of a folder and the address of its origin, or what to do first.
fn code_repo(cwd: &Path) -> Result<(git::Repo, String), String> {
    let repo = git::Repo::find(&cwd.to_string_lossy())
        .ok_or("this folder is not in a Git repo.\nGo to your copy of the code repo, then run this command again.")?;
    let origin = repo.origin().ok_or_else(|| {
        format!("{NO_ORIGIN}.\nAdd one with this command, then run this command again:\n  git remote add origin <address>")
    })?;
    if !is_code_repo(&repo.identity) {
        return Err(format!("{BAD_ORIGIN}.\nGive origin an https or ssh address, then run this command again."));
    }
    Ok((repo, origin))
}

/// `monot team <memory repo>`. Each stop comes before the first change of the settings.
pub fn turn_on(home: &Path, cwd: &Path, typed: &str) -> Result<String, String> {
    let nothing = |why: String| format!("Not turned on, and nothing was sent: {why}");
    let (repo, origin) = code_repo(cwd).map_err(nothing)?;
    let address = Address::typed(typed, &origin).ok_or_else(|| {
        nothing("Monot cannot use that address.\nGive a short name such as acme/monot-memory, or an https or ssh address without a password, then run this command again.".into())
    })?;
    let identity = repo.identity.clone();
    let stopped = |why: String| match tried(home, &identity).contains(&address.identity()) {
        true => format!("Not turned on: {why}\nYour name can already be in {}. The same command continues from there.", address.name()),
        false => nothing(why),
    };
    let on = prepare(home, repo, address.clone()).map_err(stopped)?;
    on.save(home).map_err(|e| stopped(format!("Monot cannot write extract.toml: {e}.\nMake sure that you can change this file, then run this command again.")))?;
    crate::detach(&["team", "--job"], Some(&json!({"cwd": on.repo.folder}))).map_err(|e| format!("Team memory is on, but its job did not start: {e}"))?;
    Ok(on.screen())
}

/// The memory repos that can hold the own name for a code repo: a push to each was tried, and the server did not clearly
/// say no.
fn tried(home: &Path, repo: &str) -> BTreeSet<String> {
    load(home)["repos"][repo]["tried"].as_array().into_iter().flatten().filter_map(|v| Some(v.as_str()?.to_string())).collect()
}

/// A turn on whose name is on the server.
struct On {
    repo: git::Repo,
    address: Address,
    seen: Seen,
    author: Author,
    /// The memories of the others, and the people who sent them.
    team: (usize, usize),
    /// The own memories that the next session has to check.
    waiting: usize,
}

fn prepare(home: &Path, repo: git::Repo, address: Address) -> Result<On, String> {
    let (here, name) = (short(&repo.identity), address.name());
    if address.identity() == repo.identity {
        return Err(format!("{name} is the code repo itself.\nMake a private repo for the memories of your team, then run this command with its name."));
    }
    let toml = extract::settings_text(home);
    if let Some(other) = memory_repo(home, &repo.identity).filter(|a| a.identity() != address.identity()) {
        return Err(format!("{here} already uses the memory repo {}.\nTo change it, run monot team off, then run this command again.", other.name()));
    }
    let signer = Signer::of(&repo.folder).ok_or(
        "Git has no name or email for you.\nRun these two lines with your own name and email, then run this command again:\n  git config --global user.name 'Your Name'\n  git config --global user.email 'you@example.com'",
    )?;
    let seen = visibility(&repo.folder, &address);
    if seen == Seen::Public {
        return Err(Fail::Public.stop(&address));
    }
    let author = own_author(&toml, &signer, clean_username(ask_gh(&repo.folder, &address, "user")["login"].as_str().unwrap_or("")));
    let before = dir(home).exists();
    let (author, team, waiting) = register(home, &repo, &address, &signer, author).inspect_err(|_| {
        // After a push that can have reached the server, the next run needs the folder id.
        if !before && tried(home, &repo.identity).is_empty() {
            let _ = fs::remove_dir_all(dir(home));
        }
    })?;
    Ok(On { repo, address, seen, author, team, waiting })
}

/// `introduce` under the lock, with what to do next when it fails.
fn register(home: &Path, repo: &git::Repo, address: &Address, signer: &Signer, author: Author) -> Result<(Author, (usize, usize), usize), String> {
    let _lock = lock(home, LOCK_WAIT)
        .map_err(|e| Fail::from(e).stop(address))?
        .ok_or("another job of Monot is running.\nWait a minute, then run this command again.")?;
    introduce(home, repo, address, signer, author).map_err(|fail| {
        tidy(home);
        fail.stop(address)
    })
}

/// The author with the username of an earlier turn on when `gh` gave none, because it can be away or logged out today. The
/// copy in the memory repo is no source, because each member can change it.
fn with_username(home: &Path, repo: &str, mut author: Author) -> Author {
    if author.username.is_empty() {
        author.username = clean_username(load(home)["repos"][repo]["username"].as_str().unwrap_or(""));
    }
    author
}

/// Puts the own name on the server, which is also the test of the write access, and counts what the team has there and what
/// waits for a check here.
fn introduce(home: &Path, repo: &git::Repo, address: &Address, signer: &Signer, author: Author) -> Result<(Author, (usize, usize), usize), Fail> {
    let author = with_username(home, &repo.identity, author);
    let own = own_folder(home, &author)?;
    let clone = Bare::new(home, address, &repo.folder);
    let tip = clone.fetch()?;
    let got = receive(&clone, tip.as_deref(), &repo.identity, &own)?;
    // Written before the push, so that a kill leaves it too. A clear no takes back only what this run wrote.
    let (known, mut with) = (tried(home, &repo.identity), BTreeSet::from([address.identity()]));
    with.extend(known.clone());
    let write = |all: &BTreeSet<String>| note(home, &repo.identity, json!({"tried": all}));
    let files = BTreeMap::from([("author.json".to_string(), author.json())]);
    let sent = clone.send(tip, &format!("{}/{own}", repo.identity), signer, &|_| Ok(Change { files: files.clone(), gone: vec![] }), &|_| Ok(write(&with)?));
    if matches!(sent, Err(Fail::Refused | Fail::Busy)) {
        write(&known)?;
    }
    sent?;
    note(home, &repo.identity, json!({"name": author.name, "username": author.username, "error": "", "ok_at": crate::now_ms() as u64}))?;
    // The count is only for the screen, and the name is on the server already.
    let waiting = Sender::of(home, repo, address, &clone, &own, &got).ok().flatten().and_then(|sender| sender.waiting().ok()).map_or(0, |all| all.len());
    Ok((author, got.memories(&own), waiting))
}

/// `1 memory`, `2 memories`.
fn counted(n: usize, one: &str, more: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { more })
}

impl On {
    /// Writes the line that turns team memory on.
    fn save(&self, home: &Path) -> crate::Result<()> {
        crate::create_private_dir(home)?;
        extract::default_settings(home)?;
        Ok(set_entry(home, &self.repo.identity, Some(&self.address))?)
    }

    fn screen(&self) -> String {
        let (web, name) = (short(&self.repo.identity), self.address.name());
        let (kind, readers) = match self.seen {
            Seen::Private => (" (private)", String::new()),
            Seen::Internal => (" (internal)", format!("\nEveryone in your company can read {name}.\n")),
            _ => ("", format!("\nMonot could not check that {name} is private. Make sure that only your team can read it.\n")),
        };
        let mut text = format!("Team memory is on for {web}.\nMemory repo:  {name}{kind}\nYour name:    {}\n", self.author.shown());
        let (memories, people) = self.team;
        if memories > 0 {
            text += &format!("The team has {} from {}. Your next session can use them.\n", counted(memories, "memory", "memories"), counted(people, "person", "people"));
        }
        text += &readers;
        text += &format!("\n{}\n\nSee what you sent:  monot team\nTurn it off:        monot team off\n", self.goes());
        if memories == 0 {
            text += &format!("Teammates run the same command in their copy of {web}.\n");
        }
        text
    }
}

impl On {
    /// What goes to the team from now on, and the first check of the memories that are there.
    fn goes(&self) -> String {
        if let Some(why) = held_back(&crate::home()) {
            return why;
        }
        let text = "After each session, Monot sends clear decisions, gotchas and pointers about this code.\n\
                    Your habits, rules and global memories stay on this machine, and so does anything Monot is not sure about.";
        let check = format!("At your next session, Monot checks your {} of this repo in the background. This uses the plan of that session's program.", counted(self.waiting, "memory", "memories"));
        if self.waiting == 0 { text.into() } else { format!("{text}\n{check}") }
    }
}

/// Why the settings let nothing go from this machine, or None.
fn held_back(home: &Path) -> Option<String> {
    let why = match extract::Settings::load(home) {
        Ok(settings) if settings.extract => return None,
        Ok(_) => "extract = false is in extract.toml".into(),
        Err(why) => format!("it cannot use your settings: {why}"),
    };
    Some(format!("Monot sends nothing from this machine, because {why}."))
}

/// The own memories of a code repo, each with its stem.
fn own_memories(home: &Path, identity: &str) -> Vec<(String, Memory)> {
    let files = index::files(&home.join("repos").join(identity), false).into_iter();
    files.filter_map(|(path, ..)| Some((path.file_stem()?.to_str()?.to_string(), index::parse(&fs::read_to_string(&path).ok()?)))).collect()
}

/// `5 minutes ago`, from two times in milliseconds.
fn ago(now: u64, at: u64) -> String {
    let minutes = now.saturating_sub(at) / 60_000;
    match (minutes, minutes / 60, minutes / 1440) {
        (0, ..) => "just now".into(),
        (n, 0, _) => format!("{} ago", counted(n as usize, "minute", "minutes")),
        (_, n, 0) => format!("{} ago", counted(n as usize, "hour", "hours")),
        (_, _, 1) => "yesterday".into(),
        (_, _, n) => format!("{n} days ago"),
    }
}

/// `monot team`: what this machine knows, without a network call.
pub fn status(home: &Path, cwd: &Path) -> Result<String, String> {
    let (repo, _) = code_repo(cwd).map_err(|why| format!("no team memory here: {why}"))?;
    let web = short(&repo.identity);
    let Some(address) = memory_repo(home, &repo.identity) else {
        return Ok(format!("Team memory is off for {web}.\n{TURN_ON}\n  monot team acme/monot-memory\n"));
    };
    let state = load(home)["repos"][&repo.identity].clone();
    let (sent, now) = (send::sent_to(&state, &address), crate::now_ms() as u64);
    let mut text = format!("Team memory is on for {web}, through {}.\n{}\n", address.name(), last(&state, sent["sent_at"].as_u64(), now));
    let lost = stored_folder(home).is_none();
    text += &if lost { no_folder(&address) } else { stopped(home, &state) };
    text += &format!("\n{}", table(&people(&dir(home).join(&repo.identity), &state)));
    Ok(if lost { text } else { text + &own_part(&repo.identity, &own_memories(home, &repo.identity), &sent["files"], now) })
}

/// The line of `monot doctor` for a repo, and whether it fails. Like `monot team`, it reads this disk and nothing else.
pub fn report(home: &Path, repo: &git::Repo) -> (bool, String) {
    // The identity of a repo without an origin is its path. `Repo::origin` can start Git, so this does not ask it.
    let local = repo.main_checkout().map(|main| format!("local{}", main.display()));
    if local.as_ref() == Some(&repo.identity) {
        return (false, format!("off: {NO_ORIGIN}."));
    }
    if !is_code_repo(&repo.identity) {
        return (false, format!("off: {BAD_ORIGIN}."));
    }
    let web = short(&repo.identity);
    let Some(address) = memory_repo(home, &repo.identity) else {
        return (false, format!("off for {web}. {TURN_ON} monot team acme/monot-memory"));
    };
    let state = load(home)["repos"][&repo.identity].clone();
    let (sent_at, now) = (send::sent_to(&state, &address)["sent_at"].as_u64(), crate::now_ms() as u64);
    let lost = stored_folder(home).is_none();
    let why = if lost { no_folder(&address) } else { stopped(home, &state) };
    // A person who turned extraction off chose to send nothing. Each other reason to send nothing is a fault.
    let chosen = extract::Settings::load(home).is_ok_and(|s| !s.extract);
    let (error, fix) = fault(&state, &address, now);
    let head = format!("on for {web}, through {}.", address.name());
    let text = one_line(&[head, last(&state, sent_at, now), why.clone(), fix].join("\n"));
    (lost || error || !why.is_empty() && !chosen, text)
}

/// Whether the error of the last job is a fault, and what `monot doctor` adds so that a person can end it.
fn fault(state: &Value, address: &Address, now: u64) -> (bool, String) {
    let error = state["error"].as_str().unwrap_or("");
    if error.is_empty() {
        (false, String::new())
    } else if state["update"] == true {
        // `last` names the update already.
        (true, String::new())
    } else if state["public"] == true {
        (true, format!("Make {} private on GitHub.", address.name()))
    } else if now.saturating_sub(state["ok_at"].as_u64().unwrap_or(0)) <= GRACE_MS {
        (false, String::new())
    } else if error == Fail::NoAnswer.why(address) {
        (true, "Make sure that your coding agent can call its model, which the login line checks.".into())
    } else {
        (true, format!("To see what to change, run: monot team {}", address.0))
    }
}

/// The lines of a text as the one line that `monot doctor` gives each check.
fn one_line(text: &str) -> String {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ")
}

/// What a machine says when the state lost the folder id, and with it what this machine sent.
fn no_folder(address: &Address) -> String {
    format!("This machine lost its folder in {}, so Monot sends nothing from here.\nTo start a new folder, run this command:\n  monot team {}\n", address.name(), address.0)
}

/// Why this machine sends nothing, and what changes that.
fn stopped(home: &Path, state: &Value) -> String {
    let failed = &state["failed_model"];
    if let Some(why) = held_back(home) {
        why + "\n"
    } else if let (Some(model), Some(other)) = (failed["model"].as_str(), failed["other"].as_str()) {
        let way = match failed["setting"].as_str() {
            Some(setting) => format!("To use a tested model, write this line in {}:\n  {setting} = \"{other}\"", home.join("extract.toml").display()),
            None => format!("Monot needs an OpenCode session with a tested model, such as {other}."),
        };
        format!("The model {model} did not pass Monot's test, so Monot sends nothing that it would have to check.\n{way}\n")
    } else {
        String::new()
    }
}

/// What this machine sent in the last days, newest first, and how many memories stay here. `files` is what the state knows
/// of each sent file. A memory whose text is not the sent one shows its name alone.
fn own_part(repo: &str, own: &[(String, Memory)], files: &Value, now: u64) -> String {
    let sent_at = |stem: &str| Some(&files[index::sent_stem(stem)]).filter(|f| f["oid"].is_string() && f["out"] != true).map(|f| f["at"].as_u64().unwrap_or(0));
    let is_sent = |stem: &str, m: &Memory| send::key_of(repo, stem, m).is_some_and(|key| files[index::sent_stem(stem)]["text"] == key);
    let all: Vec<(u64, &str, &str)> = own.iter().filter_map(|(stem, m)| Some((sent_at(stem)?, stem.as_str(), if is_sent(stem, m) { m.description.as_str() } else { "" }))).collect();
    let mut recent: Vec<_> = all.iter().filter(|(at, ..)| at + RECENT_MS > now).collect();
    recent.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    let mut text = String::new();
    if let Some((_, first, _)) = recent.first() {
        let width = recent.iter().take(SHOWN).map(|(_, stem, _)| stem.chars().count()).max().unwrap_or(0);
        text += "\nYou sent in the last 7 days:\n";
        text += &recent.iter().take(SHOWN).map(|(_, stem, description)| format!("  {stem:<width$}   {description}").trim_end().to_string() + "\n").collect::<String>();
        if recent.len() > SHOWN {
            text += &format!("  and {} more\n", recent.len() - SHOWN);
        }
        text += &format!("To take one back, tell your assistant: forget {first}\n");
    }
    match own.len() - all.len() {
        0 => text,
        1 => text + "\n1 of your memories stays only on this machine.\n",
        n => text + &format!("\n{n} of your memories stay only on this machine.\n"),
    }
}

/// The line about the last job, the last send and the last error.
fn last(state: &Value, sent_at: Option<u64>, now: u64) -> String {
    let at = |key: &str| state[key].as_u64().unwrap_or(0);
    let mut line = match at("received_at") {
        0 => "Nothing received yet.".to_string(),
        received => format!("Last received {}.", ago(now, received)),
    };
    if let Some(sent) = sent_at {
        line += &format!(" Last sent {}.", ago(now, sent));
    }
    let error = state["error"].as_str().unwrap_or("");
    if state["update"] == true && !error.is_empty() {
        line += &format!(" {error}. Update Monot:\n  {}", crate::INSTALL);
    } else if !error.is_empty() {
        line += &format!(" {error} {}. Monot tries again at your next session.", ago(now, at("error_at")));
    }
    line
}

/// Each name with its number of memories: the own folder first, then the others by name. A name can be copied, so another
/// folder with the own name has its own row, below the own one.
fn people(base: &Path, state: &Value) -> Vec<(String, usize)> {
    let author = |v: &Value| Author { name: v["name"].as_str().unwrap_or("").into(), username: v["username"].as_str().unwrap_or("").into() };
    let mut others: BTreeMap<(bool, String), usize> = BTreeMap::new();
    let own = author(state);
    for entry in fs::read_dir(base).into_iter().flatten().flatten() {
        let Some(v) = fs::read_to_string(entry.path().join("author.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            continue;
        };
        let who = author(&v);
        *others.entry((who.name != own.name, who.shown())).or_default() += index::files(&entry.path(), false).len();
    }
    let own = if own.name.is_empty() { "You".into() } else { own.shown() + ", you" };
    let first = (own, state["sent"].as_u64().unwrap_or(0) as usize);
    std::iter::once(first).chain(others.into_iter().map(|((_, who), n)| (who, n))).collect()
}

fn table(rows: &[(String, usize)]) -> String {
    let name = rows.iter().map(|(name, _)| name.chars().count()).max().unwrap_or(0);
    let count = rows.iter().map(|(_, n)| n.to_string().len()).max().unwrap_or(0);
    rows.iter().map(|(who, n)| format!("{who:<name$}   {n:>count$} {}\n", if *n == 1 { "memory" } else { "memories" })).collect()
}

/// Takes out the entries and then the files of a code repo. The line goes first, so no job writes the files again, and a
/// second run ends what a kill left. Gives false when a job still uses the clone.
fn forget(home: &Path, identity: &str) -> crate::Result<bool> {
    if home.join("extract.toml").exists() {
        set_entry(home, identity, None)?;
    }
    let (memory, base) = (extract::memory_lock(home)?, dir(home).join(identity));
    let stored = removal::hide(home, identity, &BTreeMap::new()).and_then(|()| store(home, identity, "", &Received::default()));
    // The folders of the host and the owner go too when no other code repo is in them.
    for parent in base.ancestors().skip(1).take_while(|p| *p != dir(home)) {
        let _ = fs::remove_dir(parent);
    }
    drop(memory);
    let lock = lock(home, LOCK_WAIT)?;
    if lock.is_some() {
        tidy(home);
    }
    stored?;
    Ok(lock.is_some())
}

/// What the turn off deleted and what stays, here and with the team.
fn now_off(home: &Path, identity: &str) -> String {
    let kept = match index::files(&home.join("repos").join(identity), false).len() {
        0 => String::new(),
        n => format!(" and kept your own {n}"),
    };
    let stays = if load(home)["repos"][identity]["sent"].as_u64() > Some(0) { "The memories that you sent stay with the team.\n" } else { "" };
    format!("Team memory is off for {}.\nMonot deleted the team's memories from this machine{kept}.\n{stays}", short(identity))
}

/// `monot team off`.
pub fn turn_off(home: &Path, cwd: &Path) -> Result<String, String> {
    let (repo, _) = code_repo(cwd).map_err(|why| format!("no team memory here: {why}"))?;
    let web = short(&repo.identity);
    let line = extract::setting(&extract::settings_text(home), "team").unwrap_or_default();
    let was_on = line.split(',').any(|entry| is_entry_of(&repo.identity, entry)) || dir(home).join(&repo.identity).exists();
    let not_on = format!("Team memory was not on for {web}.\n");
    if !was_on && !dir(home).exists() {
        return Ok(not_on);
    }
    let cleaned = forget(home, &repo.identity).map_err(|e| format!("Monot could not end the turn off for {web}: {e}"))?;
    let text = if was_on { now_off(home, &repo.identity) } else { not_on };
    Ok(text + if cleaned { "" } else { "A job of Monot still uses the copy of the memory repo. To delete the copy, run monot team off again in a minute.\n" })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB: &str = "github.com/acme/web";
    const TIME: &str = "team 2026-12-30T09:12:44Z";
    const NOW: u64 = 1_798_700_000_000;

    fn address(text: &str) -> Address {
        Address::parse(text).unwrap()
    }

    #[test]
    fn a_first_memory_lies_in_the_folder_of_a_person_and_is_not_there_yet() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"));
        let first = |path: &str| is_first_memory(&base.join(path), base);
        assert!(first("asha-rao/new.md"));
        for not in ["asha-rao/author.json", "asha-rao/gone/new.md", "website/DESIGN.md"] {
            assert!(!first(not), "{not}");
        }
    }

    #[test]
    fn an_error_is_no_fault_for_one_day_after_a_success_unless_it_cannot_pass_by_itself() {
        let memory = address("git@github.com:acme/monot-memory.git");
        let found = |state: Value| fault(&state, &memory, NOW);
        assert_eq!(found(json!({})), (false, String::new()));
        assert_eq!(found(json!({"error": "x", "update": true, "ok_at": NOW})), (true, String::new()));
        assert!(found(json!({"error": "x", "public": true, "ok_at": NOW})).0);
        assert!(!found(json!({"error": "x", "ok_at": NOW - GRACE_MS})).0);
        assert!(found(json!({"error": "x", "ok_at": NOW - GRACE_MS - 1})).0);
        let (fails, fix) = found(json!({"error": Fail::NoAnswer.why(&memory)}));
        assert!(fails && fix.contains("call its model"), "{fix}");
    }

    #[test]
    fn a_code_repo_names_a_folder_below_team() {
        for good in [WEB, "gitlab.com/acme/ui/web", "git.example.com/web", "github-work/acme/a_b.c"] {
            assert!(is_code_repo(good), "{good}");
        }
        for bad in ["", "web", "github.com/../web", "github.com/./web", "../a/b", "/a/b", "a//b", "a/b/", "a b/c", "a/b,c", "GitHub.com/a/b", "a/b\n"] {
            assert!(!is_code_repo(bad), "{bad:?}");
        }
    }

    #[test]
    fn an_address_holds_no_secret_no_option_and_no_local_path() {
        for good in ["git@github.com:acme/monot-memory.git", "github.com:acme/memory", "https://github.com/acme/memory", "https://git.example.com:8443/a/b/c.git/", "ssh://git@git.example.com:22/acme/memory", "git@host:/srv/git/memory.git", "https://dev.azure.com/acme/My%20App/_git/memory"] {
            assert_eq!(Address::parse(good).map(|a| a.0).as_deref(), Some(good));
        }
        for bad in ["", "memory", "acme/memory", "https://user:secret@github.com/a/b", "https://token@github.com/a/b", "ssh://git:secret@github.com/a/b", "http://github.com/a/b", "git://github.com/a/b",
            "file:///srv/a", "/srv/a", "./a/b", "../a/b", "~/a/b", "ext::sh -c x", "-oProxyCommand=x:a/b", "--upload-pack=x", "git@-host:a/b", "git@host:-a/b", "git@host:a/../b", "https://github.com/a/b?token=x", "https://github.com/a/b#x",
            "git@host:a b", "git@host:a,b", "git@host:a\"b", "git@host:a/b\n", "https://github.com", "https://github.com//a"] {
            assert_eq!(Address::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_short_address_takes_the_host_and_the_protocol_of_the_origin() {
        for (typed, origin, full) in [
            ("acme/memory", "git@github.com:acme/web.git", "git@github.com:acme/memory.git"),
            ("acme/memory.git", "https://github.com/acme/web", "https://github.com/acme/memory.git"),
            ("acme/memory", "https://asha:secret@github.com/acme/web", "https://github.com/acme/memory.git"),
            ("acme/memory", "https://token@git.example.com:8443/acme/web", "https://git.example.com:8443/acme/memory.git"),
            ("acme/ui/memory", "ssh://git@gitlab.example.com:22/acme/web", "ssh://git@gitlab.example.com:22/acme/ui/memory.git"),
            ("github.com/acme/memory", "git@github.com:acme/web", "git@github.com:acme/memory.git"),
            ("acme.io/memory", "git@github.com:acme/web", "git@github.com:acme.io/memory.git"),
            ("git@gitlab.com:acme/memory", "https://github.com/acme/web", "git@gitlab.com:acme/memory"),
        ] {
            assert_eq!(Address::typed(typed, origin).map(|a| a.0).as_deref(), Some(full), "{typed} {origin}");
        }
        for (typed, origin) in [("acme/memory", "http://github.com/acme/web"), ("acme/memory", "ssh://git:pw@github.com/acme/web"), ("acme/memory", "/srv/web"), ("gitlab.com/acme/memory", "git@github.com:acme/web"), ("memory", "git@github.com:acme/web")] {
            assert_eq!(Address::typed(typed, origin), None, "{typed} {origin}");
        }
        let a = address("git@github.com:Acme/Memory.git");
        assert_eq!((a.identity().as_str(), a.host().as_str(), a.name().as_str()), ("github.com/acme/memory", "github.com", "acme/memory"));
        assert_eq!(address("https://git.example.com/a/b").name(), "git.example.com/a/b");
    }

    #[test]
    fn the_line_gives_the_entries_that_fit() {
        let toml = "pick = true\nteam = \"github.com/acme/web git@github.com:acme/memory.git, github.com/acme/api, one two three, github.com/acme/x https://u:p@h/a, ../up git@h:a/b,github.com/acme/cli https://github.com/acme/memory\" # mine\n";
        let found: Vec<(String, String)> = entries(toml).into_iter().map(|(r, a)| (r, a.0)).collect();
        assert_eq!(found, [(WEB.to_string(), "git@github.com:acme/memory.git".to_string()), ("github.com/acme/cli".into(), "https://github.com/acme/memory".into())]);
        assert!(entries("").is_empty() && entries("# team = \"github.com/acme/web git@h:a/b\"\n").is_empty());
    }

    #[test]
    fn a_change_of_the_line_keeps_everything_else() {
        let a = address("git@h:a/b");
        for (old, on, off) in [
            ("", "team = \"github.com/acme/web git@h:a/b\"\n", ""),
            ("pick = true", "pick = true\nteam = \"github.com/acme/web git@h:a/b\"\n", "pick = true"),
            ("# team = x\n\npick = true # yes\n", "# team = x\n\npick = true # yes\nteam = \"github.com/acme/web git@h:a/b\"\n", "# team = x\n\npick = true # yes\n"),
            ("a = 1\n team = \"x broken, github.com/acme/web git@h:old/b, y z\"   # note\nb = 2\nteam = \"second\"\n", "a = 1\nteam = \"x broken, github.com/acme/web git@h:a/b, y z\" # note\nb = 2\nteam = \"second\"\n", "a = 1\nteam = \"x broken, y z\" # note\nb = 2\nteam = \"second\"\n"),
            ("team = \"github.com/acme/web git@h:a/b\"\nlast = 1\n", "team = \"github.com/acme/web git@h:a/b\"\nlast = 1\n", "last = 1\n"),
            ("a = 1\nteam = \"github.com/acme/web git@h:a/b\" # keep this note\nb = 2\n", "a = 1\nteam = \"github.com/acme/web git@h:a/b\" # keep this note\nb = 2\n", "a = 1\n# keep this note\nb = 2\n"),
            ("team = \"github.com/acme/web missing, x y, GitHub.com/Acme/Web git@h:c/d, github.com/acme/web git@h:a/b\"\n", "team = \"github.com/acme/web git@h:a/b, x y\"\n", "team = \"x y\"\n"),
            ("team = \"\"\n", "team = \"github.com/acme/web git@h:a/b\"\n", ""),
            ("team = github.com/acme/api git@h:a/b # c\n", "team = \"github.com/acme/api git@h:a/b, github.com/acme/web git@h:a/b\" # c\n", "team = \"github.com/acme/api git@h:a/b\" # c\n"),
        ] {
            assert_eq!(edited(old, WEB, Some(&a)), on, "{old}");
            assert_eq!(edited(old, WEB, None), off, "{old}");
        }
    }

    #[test]
    fn a_path_points_to_an_author_a_memory_or_a_removal() {
        let at = |path: &str| format!("{WEB}/{path}");
        assert_eq!(place(WEB, &at("asha-rao-3f9a1c/author.json")), Some(Place::Author("asha-rao-3f9a1c")));
        assert_eq!(place(WEB, &at("asha-rao-3f9a1c/export-two-runs.md")), Some(Place::Memory("asha-rao-3f9a1c", "export-two-runs")));
        assert_eq!(place(WEB, &at("asha-rao-3f9a1c/removed/5c1d9e02.md")), Some(Place::Removal("asha-rao-3f9a1c", "5c1d9e02")));
        for bad in ["a/../b.md", "../a/b.md", "a//b.md", "/a/b.md", "a/.md", "a/b", "a/B.md", "a/b.c.md", "a/b\u{1b}.md", "a/b\n.md", "a/b .md", "A/b.md", "./b.md", "b.md", "a/removed/..md", "a/removed/b/c.md", "a/handoffs/b.md", "A/author.json", "A/removed/b.md", "removed/a/b.md", ""] {
            assert_eq!(place(WEB, &at(bad)), None, "{bad:?}");
        }
        assert_eq!(place(WEB, "github.com/acme/website/b.md"), None);
        assert_eq!(place(WEB, "github.com/acme/api/a/b.md"), None);
        assert!(is_name(&"a".repeat(64)) && !is_name(&"a".repeat(65)) && !is_name("zoë") && !is_name("ſam") && !is_name("한"));
        for (name, id) in [("Asha Rao", "asha-rao"), ("Zoë May", "zo-may"), ("민준", "teammate"), ("", "teammate"), ("-", "teammate")] {
            assert_eq!(ascii_name(name), id);
            assert!(is_name(&format!("{}-77b02e", ascii_name(name))));
        }
        assert!(is_name(&format!("{}-77b02e", ascii_name(&"n".repeat(60)))));
    }

    #[test]
    fn only_a_plain_file_within_the_limit_is_read() {
        let item = |mode: &str, size| Item { mode: mode.into(), oid: String::new(), size, path: String::new() };
        assert!(small_file(&item("100644", Some(0))) && small_file(&item("100644", Some(16_384))));
        for (mode, size) in [("100644", Some(16_385)), ("100644", None), ("100755", Some(1)), ("120000", Some(1)), ("160000", None)] {
            assert!(!small_file(&item(mode, size)), "{mode} {size:?}");
        }
    }

    #[test]
    fn a_source_holds_the_word_team_and_a_real_time() {
        assert_eq!(source_time(TIME, NOW), Some(1_798_621_964_000));
        assert_eq!(source_time("team 2026-12-30T09:12:44.120Z", NOW), Some(1_798_621_964_120));
        assert_eq!((source_time(TIME, 1_798_621_964_000 - AHEAD), source_time(TIME, 1_798_621_963_999 - AHEAD)), (Some(1_798_621_964_000), None), "a day ahead is the most");
        assert_eq!(source_time("team 9999-12-31T23:59:59Z", NOW), None);
        for bad in ["", "team", "team ", "S 2026-12-30T09:12:44Z", "team 2026-12-30", "team 2026-12-30T09:12:44", "team 2026-12-30T09:12:44+01:00", "team 2026-02-31T09:12:44Z", "team 2026-12-30T25:12:44Z", "team 2026-12-30T09:12:44Z x",
            "team 2026-12-30T09:12:44.12Z", "team 2026-12-30T09:12:44.1é", "team 1960-12-30T09:12:44Z", "team 2026-12-30 09:12:44Z"] {
            assert_eq!(source_time(bad, NOW), None, "{bad}");
        }
    }

    #[test]
    fn a_memory_and_a_removal_belong_to_the_code_repo() {
        let memory = |kind: &str, scope: &str| format!("---\nname: a\ndescription: d\nmetadata:\n  type: {kind}\nscope: {scope}\nsource: {TIME}\n---\n\nbody\n");
        for kind in ["decision", "gotcha", "pointer"] {
            assert_eq!(memory_file(WEB, &memory(kind, WEB), NOW), Some((1_798_621_964_000, memory(kind, WEB))), "{kind}");
        }
        for (kind, scope) in [("preference", WEB), ("state", WEB), ("", WEB), ("gotcha", "global"), ("gotcha", "github.com/acme/api"), ("gotcha", "")] {
            assert_eq!(memory_file(WEB, &memory(kind, scope), NOW), None, "{kind} {scope}");
        }
        assert_eq!(memory_file(WEB, "a gotcha without frontmatter", NOW), None);
        let removal = |removes: &str, body: &str| format!("---\nremoves: {removes}\nsource: {TIME}\n---\n{body}");
        let good = removal("team/github.com/acme/web/ben-ito-77b02e/old", "");
        assert_eq!(removal_file(WEB, &good, NOW), Some((1_798_621_964_000, good)));
        for (removes, body) in [("team/github.com/acme/web/ben-ito-77b02e/old", "text"), ("github.com/acme/web/old", ""), ("team/github.com/acme/api/x/old", ""), ("team/github.com/acme/web/x/../y", ""), ("team/github.com/acme/web/x/removed/y", ""), ("", "")] {
            assert_eq!(removal_file(WEB, &removal(removes, body), NOW), None, "{removes} {body}");
        }
    }

    /// The index reads from the disk what the checks read from the memory repo.
    #[test]
    fn the_written_text_reads_as_the_checked_one_and_stays_the_same() {
        let bodies = ["", "b", "---", "---\nb", "b\n---\nname: x\n---\nc", "\n\n  b  \n\n", "a\r\nb", "removes: global/x"];
        let values = ["", "d", "'d'", "\"a\" b \"c\"", "\" 'a\"", "' \" ' d '", "a: b", "---", " a \t b ", "\u{2028}a\u{2003}'"];
        for (body, d) in bodies.iter().flat_map(|b| values.iter().map(move |d| (b, d))) {
            let text = format!("---\nname: {d}\ndescription: {d}\ntype: gotcha\nscope: {WEB}\nsource: {TIME}\n---\n{body}");
            let (_, disk) = memory_file(WEB, &text, NOW).unwrap();
            let (came, read) = (index::parse(&text), index::parse(&disk));
            assert_eq!((&read.kind, &read.scope, &read.source, &read.body), (&came.kind, &came.scope, &came.source, &came.body), "{text}");
            assert_eq!(memory_file(WEB, &disk, NOW).unwrap().1, disk, "{text}");
            assert_eq!((index::squash(&read.description), &read.name), (read.description.clone(), &read.description), "{text}");
        }
        for replaces in ["global/x", "github.com/acme/web/x", "team/github.com/acme/api/a-1/x", "team/github.com/acme/web/a-1/removed/x", "team/github.com/acme/web/x", "none"] {
            assert_eq!(memory_file(WEB, &format!("---\ntype: gotcha\nscope: {WEB}\nsource: {TIME}\nreplaces: {replaces}\n---\n"), NOW), None, "{replaces}");
        }
    }

    #[test]
    fn a_plain_text_has_lines_and_tabs_and_no_other_control_character() {
        assert!(is_plain("a\tb\r\nc\n") && is_plain("Zoë — 한"));
        for bad in ["a\rb", "a\r", "\u{1b}[31m", "a\0", "\u{7f}", "\u{85}", "\u{8}"] {
            assert!(!is_plain(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_files_of_a_code_repo_fit_in_the_total() {
        let item = |id: &str, n: usize, size| Item { mode: "100644".into(), oid: String::new(), size: Some(size), path: format!("{WEB}/{id}/n-{n}.md") };
        let mut all: Vec<Item> = (0..1023).map(|n| item("a-1", n, MAX_BYTES)).collect();
        all.extend([item("ben-2", 1, MAX_BYTES), item("c-3", 1, MAX_BYTES - 1), item("c-3", 2, 2), item("c-3", 3, 1), item("c-3", 4, 1)]);
        let mut got = Received::default();
        let wanted = got.sift(WEB, "ben-2", &all);
        assert_eq!(wanted.iter().map(|i| i.size.unwrap()).sum::<u64>(), MAX_TOTAL, "to the last byte");
        assert_eq!((wanted.len(), got.sent, got.left_out), (1025, 1, 2), "the own memories are not read");
    }

    #[test]
    fn names_keep_letters_digits_and_four_marks() {
        assert_eq!(clean_name("  Zoë  O'Neil-Smith\t Jr. 3 "), "Zoë O'Neil-Smith Jr. 3");
        assert_eq!(clean_name("a\n\"b\" <c@d.e> [x]"), "ab cd.e x");
        assert_eq!(clean_name(&format!("{} b", "a".repeat(59))), "a".repeat(59), "no space at the cut");
        assert_eq!(clean_username("asha-rao_é@ 1"), "asha-rao1");
        let signer = |name: &str| Signer { name: name.into(), email: String::new() };
        let own = |toml: &str, name: &str, username: &str| own_author(toml, &signer(name), username.into()).shown();
        assert_eq!(own("", "Asha Rao", "asha-rao"), "Asha Rao (asha-rao)");
        assert_eq!(own("team_name = \"Asha\"\n", "Asha Rao", ""), "Asha");
        assert_eq!(own("team_name = \"!!\"\n", "asha@example.invalid", ""), "asha");
        assert_eq!((own("", "***", "asha-rao"), own("", "***", "")), ("asha-rao (asha-rao)".into(), "Teammate".into()));
        assert_eq!(Author::parse("{\"name\": \"A_b\", \"username\": 3}"), Some(Author { name: "Ab".into(), username: String::new() }));
        assert_eq!((Author::parse("{\"username\": \"a\"}"), Author::parse("[]")), (None, None));
    }

    #[test]
    fn what_git_says_gives_the_reason() {
        for (said, fail) in [
            ("fatal: unable to access 'x': Could not resolve host: github.com", Fail::Offline),
            ("ssh: connect to host github.com port 22: Operation timed out", Fail::Offline),
            ("remote: Permission to acme/m.git denied to carla.\nfatal: unable to access: The requested URL returned error: 403", Fail::Refused),
            ("ERROR: The key you are authenticating with has been marked as read only.", Fail::Refused),
            ("ERROR: Repository not found.\nfatal: Could not read from remote repository.", Fail::Missing),
            ("fatal: could not read Username for 'https://github.com': terminal prompts disabled", Fail::Login),
            ("git@github.com: Permission denied (publickey).", Fail::Login),
            ("Host key verification failed.", Fail::Login),
            ("error: something else", Fail::Git),
        ] {
            assert_eq!(Fail::of(said), fail, "{said}");
        }
        let a = address("git@github.com:acme/memory.git");
        let late = RunError::Late("git".into(), NETWORK);
        assert_eq!((Fail::ended(&late, NETWORK), Fail::ended(&late, LOCAL)), (Fail::Offline, Fail::Git), "a local call does not wait for the server");
        for fail in [Fail::Offline, Fail::Login, Fail::Missing, Fail::Refused, Fail::Busy, Fail::Newer, Fail::Format, Fail::Git, Fail::Disk] {
            assert!(!fail.why(&a).ends_with('.') && fail.stop(&a).contains("then run this command again"), "{fail:?}");
        }
    }

    #[test]
    fn ssh_never_asks_and_another_program_stays_as_it_is() {
        let cmd = |own: &str| ssh_command(Some(own.into()));
        assert_eq!((ssh_command(None).as_str(), cmd("  ").as_str()), ("ssh -o BatchMode=yes", "ssh -o BatchMode=yes"));
        assert_eq!(cmd("/usr/bin/ssh -i ~/.ssh/work"), "/usr/bin/ssh -i ~/.ssh/work -o BatchMode=yes");
        assert_eq!(cmd("plink -batch"), "plink -batch");
    }

    #[test]
    fn a_reply_of_gh_says_who_can_see_the_repo() {
        for (reply, who) in [
            (json!({"visibility": "public", "private": false}), Seen::Public),
            (json!({"private": false}), Seen::Public),
            (json!({"visibility": "public"}), Seen::Public),
            (json!({"visibility": "private", "private": true}), Seen::Private),
            (json!({"visibility": "internal", "private": true}), Seen::Internal),
            (json!({"visibility": "internal", "private": false}), Seen::Public),
            (json!({"visibility": "private"}), Seen::Unknown),
            (Value::Null, Seen::Unknown),
        ] {
            assert_eq!(seen(&reply), who, "{reply}");
        }
    }

    #[test]
    fn the_answers_of_git_are_read_by_their_sizes() {
        let listing = b"100644 blob aa11      12\tgithub.com/acme/web/a/b c.md\x00160000 commit bb22       -\tsub\x00100644 blob cc33       1\tx\ty\xff\0";
        let all = items(listing);
        assert_eq!(all[0], Item { mode: "100644".into(), oid: "aa11".into(), size: Some(12), path: "github.com/acme/web/a/b c.md".into() });
        assert_eq!((all.len(), all[1].size, all[2].path.as_str()), (3, None, "x\ty\u{fffd}"));
        assert_eq!(contents(b"aa blob 3\na\nb\nbb blob 0\n\ncc blob 2\n\xff\n\n"), [&b"a\nb"[..], b"", b"\xff\n"]);
        assert_eq!((contents(b"").len(), contents(b"aa missing\n").len(), contents(b"aa blob 9\nshort\n").len()), (0, 0, 0));
        assert!(rejected(b"To x\n!\taa:refs/heads/main\t[rejected] (fetch first)\nDone\n") && !rejected(b"To x\n") && !rejected(b""));
    }

    #[test]
    fn the_last_commit_gives_the_email_and_the_first_one_the_order() {
        let log = "\0new@x\n\nr/a-1/author.json\n\0b@x\n\nr/b-2/author.json\nr/b-2/other.md\n\0old@x\n\nr/a-1/author.json\n";
        assert_eq!(last_emails(log), [("a-1".to_string(), "new@x".to_string()), ("b-2".into(), "b@x".into())]);
        assert!(last_emails("").is_empty());
    }

    #[test]
    fn two_people_with_one_name_stay_apart() {
        let folder = |name: &str, username: &str| Folder { author: Some(Author { name: name.into(), username: username.into() }), ..Folder::default() };
        let shown = |folders: Vec<(&str, Folder)>, emails: &[(&str, &str)]| -> Vec<String> {
            let mut got = Received { folders: folders.into_iter().map(|(id, f)| (id.to_string(), f)).collect(), ..Received::default() };
            got.name(&emails.iter().map(|(id, mail)| (id.to_string(), mail.to_string())).collect::<Vec<_>>());
            got.folders.values().map(|f| f.author.as_ref().unwrap().shown()).collect()
        };
        let asha = || folder("Asha Rao", "");
        let emails = [("c", "one"), ("b", "two"), ("a", "one"), ("d", "three")];
        assert_eq!(shown(vec![("a", asha()), ("b", asha()), ("c", asha()), ("d", folder("Ben Ito", ""))], &emails), ["Asha Rao", "Asha Rao 2", "Asha Rao", "Ben Ito"]);
        assert_eq!(shown(vec![("a", asha()), ("b", asha()), ("c", asha())], &[("c", "one"), ("b", "two"), ("a", "three")]), ["Asha Rao 3", "Asha Rao 2", "Asha Rao"], "the first one to come keeps the name");
        assert_eq!(shown(vec![("a", folder("Asha", "asha-rao")), ("b", folder("Asha", "asha-rao")), ("c", folder("Asha", "other")), ("d", folder("Asha", ""))], &emails),
            ["Asha (asha-rao)", "Asha (asha-rao)", "Asha (other)", "Asha"]);
        assert_eq!(shown(vec![("a", asha()), ("b", folder("", "ben-ito")), ("c", Folder::default())], &[]), ["Asha Rao", "ben-ito (ben-ito)", "c"], "an unknown email is nobody's");
    }

    #[test]
    fn a_folder_keeps_its_newest_files() {
        let files = (0..1002).map(|i| (format!("n-{i}.md"), i, String::new())).collect();
        let mut got = Received { folders: BTreeMap::from([("a".into(), Folder { files, ..Folder::default() })]), ..Received::default() };
        got.trim();
        let kept = &got.folders["a"].files;
        assert_eq!((kept.len(), kept[0].1, kept[999].1, got.left_out), (1000, 1001, 2, 2));
        got.folders.get_mut("a").unwrap().files.push(("removed/x.md".into(), 1, String::new()));
        assert_eq!((got.memories("b"), got.memories("a")), ((1000, 1), (0, 0)));
        for (id, name, files) in [("one", "Asha", 1), ("two", "Asha", 1), ("none", "Cy", 0)] {
            let files = vec![("x.md".into(), 1, String::new()); files];
            got.folders.insert(id.into(), Folder { files, author: Some(Author { name: name.into(), username: String::new() }) });
        }
        assert_eq!(got.memories("b"), (1002, 2), "one name counts once, and a folder without a memory is no person who sent one");
    }

    #[test]
    fn the_status_lists_what_went_in_the_last_days_newest_first() {
        let (now, day) = (100 * 86_400_000, 86_400_000);
        let memory = |stem: &str| (stem.to_string(), Memory { kind: "gotcha".into(), description: format!("About {stem}"), ..Memory::default() });
        let own = [memory("old"), memory("a"), memory("longer"), memory("out"), memory("home")];
        let sent = |stem: &str, at: u64| json!({"oid": "o", "at": at, "text": send::key_of("r/web", stem, &memory(stem).1)});
        let files = json!({"old": sent("old", now - 7 * day), "a": sent("a", now - 7 * day + 1), "longer": sent("longer", now), "out": {"oid": "o", "at": now, "out": true}});
        assert_eq!(own_part("r/web", &own, &files, now), "\nYou sent in the last 7 days:\n  longer   About longer\n  a        About a\nTo take one back, tell your assistant: forget longer\n\n2 of your memories stay only on this machine.\n");
        assert_eq!(own_part("r/web", &own[..1], &files, now), "", "sent, but not in the last days");
        assert_eq!(own_part("r/web", &own[4..], &files, now), "\n1 of your memories stays only on this machine.\n");
        let many: Vec<_> = (10..22).map(|n| memory(&format!("m{n}"))).collect();
        let files: Value = many.iter().map(|(stem, _)| (stem.clone(), sent(stem, now))).collect();
        assert!(!own_part("r/web", &many[..10], &files, now).contains("more"), "all are in the list");
        let text = own_part("r/web", &many, &files, now);
        assert!(text.contains("  m10   About m10\n") && text.contains("  m19   About m19\n  and 2 more\n") && !text.contains("m20"), "{text}");
    }

    #[test]
    fn a_time_reads_as_a_person_says_it() {
        let (minute, hour) = (60_000, 3_600_000);
        for (ms, text) in [(0, "just now"), (minute - 1, "just now"), (minute, "1 minute ago"), (59 * minute, "59 minutes ago"), (hour, "1 hour ago"), (23 * hour, "23 hours ago"), (24 * hour, "yesterday"), (48 * hour, "2 days ago")] {
            assert_eq!(ago(100 * hour, 100 * hour - ms), text);
        }
        assert_eq!(ago(0, hour), "just now", "a clock that went back");
    }

    #[test]
    fn the_status_line_shows_the_last_error_only() {
        let now = 7_200_000;
        for (state, text) in [
            (json!({}), "Nothing received yet."),
            (json!({"received_at": 3_600_000, "error": ""}), "Last received 1 hour ago."),
            (json!({"received_at": 3_600_000, "error": "Could not reach github.com", "error_at": 6_900_000, "update": false}), "Last received 1 hour ago. Could not reach github.com 5 minutes ago. Monot tries again at your next session."),
        ] {
            assert_eq!(last(&state, None, now), text);
        }
        let update = last(&json!({"error": "acme/memory needs a newer Monot", "error_at": now, "update": true}), None, now);
        assert!(update.starts_with("Nothing received yet. acme/memory needs a newer Monot. Update Monot:\n  curl "), "{update}");
        assert!(!last(&json!({"error": "", "update": true}), None, now).contains("Update"));
        assert_eq!(table(&[("Asha".into(), 12), ("Zoë B".into(), 1)]), "Asha    12 memories\nZoë B    1 memory\n");
    }
}

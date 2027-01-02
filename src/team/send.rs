//! What goes from this machine to the team. Each memory passes `Gate::verdict`, and there is no other way to the server:
//! `plan` reads the files again for each commit, and only a text that `verdict` gave back goes into it.

use super::agree::{self, Fate, Near, Placed, Relation};
use super::check::{self, Check, Item, Question};
use super::removal::{self, REMOVED};
use super::{Address, Bare, Change, Fail, MAX_BYTES, Place, Received, Seen, Signer, is_memory, is_plain, load, memory_file, memory_repo, note, object, place, removal_file, save, visibility};
use crate::index::{self, Candidate, Memory};
use crate::scan::Scanner;
use crate::{extract, git, mcp, record, update};
use regex::Regex;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

/// The secret scan skips a line with this mark.
const MARK: &str = "gitleaks:allow";

/// What stands for a slash in a path.
static SLASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\\*(?:/|%2f)|\\+").unwrap());

/// The words of a memory, for the word measure of `remember`.
type Words = [BTreeSet<String>; 2];

/// What a memory is compared by, read once from its text.
struct Marks {
    words: Words,
    identifiers: Vec<String>,
}

impl Marks {
    fn of(item: &Item) -> Marks {
        Marks { words: words_of(item), identifiers: index::rule_identifiers(&format!("{} {}", item.description, item.body)) }
    }
}

/// A memory that passed every check but the model's, or an own removal.
#[derive(Clone, Debug, PartialEq)]
struct Outgoing {
    item: Item,
    /// The own time of a memory in seconds.
    at: u64,
    /// The file for the team.
    file: String,
}

/// What may happen to an own memory.
#[derive(Clone, Debug, PartialEq)]
enum Verdict {
    /// Every check passed, the stored answer for exactly this text is "send", and no memory of a teammate holds it back.
    Send(Outgoing),
    /// Only the answer is missing.
    Ask(Outgoing),
    /// It stays at home because of another memory. The team keeps what it has of the same text, which this key names.
    Alike(String),
    /// It stays at home for now, and the team keeps what it has of it.
    Wait,
    /// It stays at home, and what the team has of it goes.
    Home,
}

/// What decides if one memory may go.
struct Gate<'a> {
    repo: &'a str,
    scanner: Scanner,
    /// What names this person or this machine, in lowercase.
    personal: Vec<String>,
    /// The own memories that stay private. One that looks like them stays too.
    private: Vec<Words>,
    /// The memories of the teammates that are in sight.
    team: Vec<&'a (Placed, Marks)>,
    /// The address of each memory of a teammate on this disk.
    on_disk: BTreeSet<&'a str>,
    /// The start of the own addresses in the team memory.
    prefix: String,
    now: u64,
}

/// An own memory or removal: its text, and the row of a memory in the index, which knows its flag and what hides it.
struct Own<'a> {
    text: &'a str,
    row: Option<&'a Candidate>,
}

impl Gate<'_> {
    /// Whether an own file may go to the team, with the memories of teammates that it looks like. `sent` says if the server
    /// has the text that a key names. Each doubt keeps it at home.
    fn verdict(&self, stem: &str, own: &Own, state: &Value, sent: &dyn Fn(&str) -> bool) -> (Verdict, Vec<Near>) {
        let Some(c) = own.row else {
            return (self.removal(stem, own.text), vec![]);
        };
        match self.alone(stem, own.text, c, state) {
            Verdict::Send(out) => {
                let near = self.near(&out, state);
                (agreed(out, &near, sent), near)
            }
            other => (other, vec![]),
        }
    }

    /// A removal holds an address and a time and no other text, so it needs no model.
    fn removal(&self, name: &str, text: &str) -> Verdict {
        match removal_file(self.repo, text, self.now) {
            Some((_, file)) => Verdict::Send(Outgoing { item: Item { name: name.into(), body: file.clone(), ..Item::default() }, at: 0, file }),
            None => Verdict::Wait,
        }
    }

    /// The memories of teammates that look alike or share an identifier, the most alike one first. Two people can use other
    /// words for the same thing, and then only the identifier shows it.
    fn near(&self, out: &Outgoing, state: &Value) -> Vec<Near> {
        let own = Placed { address: format!("{}{}", self.prefix, out.item.name), at: out.at, item: out.item.clone() };
        let marks = Marks::of(&own.item);
        let share = |theirs: &Marks| Some(mcp::overlap(&marks.words, &theirs.words)).filter(|share| *share >= mcp::ALIKE || index::any_shared(&marks.identifiers, &theirs.identifiers));
        let mut all: Vec<(f64, &Placed)> = self.team.iter().filter_map(|(other, theirs)| Some((share(theirs)?, other))).collect();
        all.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.address.cmp(&b.1.address)));
        all.into_iter().filter_map(|(_, other)| Near::of(&own, other, state)).take(mcp::MAX_ALIKE).collect()
    }

    /// The verdict of a memory without a look at those of the teammates.
    fn alone(&self, stem: &str, text: &str, c: &Candidate, state: &Value) -> Verdict {
        let m = index::parse(text);
        if self.stays(stem, &m, c) {
            return Verdict::Home;
        }
        // Another process can have changed the file after the index read it.
        if c.hidden || crate::fnv(text) != c.text_hash {
            return Verdict::Wait;
        }
        let Some(out) = self.outgoing(stem, &m, c.mtime / 1_000_000) else {
            return Verdict::Home;
        };
        let key = out.item.key();
        match check::answer(state, &key) {
            Some(false) => Verdict::Home,
            _ if self.looks_private(&out.item) => Verdict::Alike(key),
            Some(true) => Verdict::Send(out),
            None => Verdict::Ask(out),
        }
    }

    /// The memories that no check has to read: another type, `team: no`, past its end or with an end that is no day, flagged,
    /// or an older copy, whose name holds the time of its replace.
    fn stays(&self, stem: &str, m: &Memory, c: &Candidate) -> bool {
        let expired = !m.expires.is_empty() && (!is_day(&m.expires) || m.expires.as_str() <= &record::iso(self.now / 1000)[..10]);
        !index::SENT_KINDS.contains(&m.kind.as_str()) || !m.team.is_empty() || expired || index::flag_note(c, self.now as i64).is_some() || stem.contains('.') || m.scope != self.repo
    }

    /// The file for the team. None when a check of its text fails.
    fn outgoing(&self, stem: &str, m: &Memory, changed: i64) -> Option<Outgoing> {
        let changed = index::own_time(&m.source, &m.updated, changed).max(0) as u64 / 1000;
        // Any member could make others send a line that points to nothing.
        let replaces = if self.on_disk.contains(m.replaces.as_str()) { &m.replaces } else { "" };
        let (item, file) = team_file(self.repo, stem, m, replaces, changed, self.now)?;
        let clean = is_plain(&file) && file.len() as u64 <= MAX_BYTES && !self.holds_secret(&format!("{stem}\n{file}")) && !self.is_personal(&format!("{stem}\n{file}"), m);
        (clean && item.fits()).then_some(Outgoing { item, at: changed, file })
    }

    /// The secret scan. The mark of a person for a line without a secret says nothing about a team, so the scan reads the
    /// text without it, also where it stands in the middle of a word. Nor may a character that nobody sees split a secret.
    fn holds_secret(&self, text: &str) -> bool {
        let mut forms = BTreeSet::new();
        for text in [text.to_string(), check::seen(text)] {
            forms.insert(text.replace(MARK, " "));
            let mut joined = text;
            while joined.contains(MARK) {
                joined = joined.replace(MARK, "");
            }
            forms.insert(joined);
        }
        forms.iter().any(|text| !self.scanner.redact(text).1.is_empty())
    }

    /// Whether a text names this person, this machine or a session that the memory comes from.
    fn is_personal(&self, text: &str, m: &Memory) -> bool {
        // As in JSON, in a path of Windows and in an address.
        let text = SLASH.replace_all(text, "/").to_lowercase();
        let sessions = [&m.source, &m.turn, &m.updated].into_iter().filter_map(|stamp| stamp.split_whitespace().next()).filter(|id| id.len() >= 8);
        self.personal.iter().any(|own| text.contains(own)) || sessions.into_iter().any(|id| text.contains(&id.to_lowercase()))
    }

    fn looks_private(&self, item: &Item) -> bool {
        let words = words_of(item);
        self.private.iter().any(|other| mcp::overlap(&words, other) >= mcp::ALIKE)
    }
}

/// What the memories of teammates leave of "send".
fn agreed(out: Outgoing, near: &[Near], sent: &dyn Fn(&str) -> bool) -> Verdict {
    let key = out.item.key();
    match agree::fate(near, sent(&key)) {
        (Fate::Out, _) => Verdict::Home,
        (Fate::Stays, _) => Verdict::Alike(key),
        (_, Some(address)) => Verdict::Send(replacing(out, address)),
        _ => Verdict::Send(out),
    }
}

/// The file with the address that it takes the place of. A line from `remember` stays.
fn replacing(mut out: Outgoing, address: &str) -> Outgoing {
    let m = index::parse(&out.file);
    if m.replaces.is_empty() {
        out.file = index::render(&Memory { replaces: address.into(), ..m });
    }
    out
}

/// What the model reads of a memory, and the file for the team in the form that the checks of the others take. `changed` is
/// its time in seconds, and `now` in milliseconds.
fn team_file(repo: &str, stem: &str, m: &Memory, replaces: &str, changed: u64, now: u64) -> Option<(Item, String)> {
    let text = index::render(&Memory {
        name: index::sent_stem(stem),
        description: m.description.clone(),
        kind: m.kind.clone(),
        scope: repo.into(),
        source: format!("team {}", record::iso(changed)),
        replaces: replaces.into(),
        body: m.body.clone(),
        ..Memory::default()
    });
    let (_, file) = memory_file(repo, &text, now)?;
    let sent = index::parse(&file);
    Some((Item { name: sent.name, repo: repo.into(), kind: sent.kind, description: sent.description, body: sent.body }, file))
}

/// The `text` that the record of a sent file has for this text of its memory.
pub(super) fn key_of(repo: &str, stem: &str, m: &Memory) -> Option<String> {
    team_file(repo, stem, m, "", 0, 0).map(|(item, _)| item.key())
}

/// The addresses of the teammates' memories that are out of sight on this machine because the own memory in the file `text`
/// says the same. `changed` is the time of the file in milliseconds.
pub(super) fn same_as(home: &Path, repo: &str, own: &str, stem: &str, text: &str, changed: i64) -> Vec<String> {
    let (m, state) = (index::parse(text), load(home));
    let at = index::own_time(&m.source, &m.updated, changed).max(0) as u64 / 1000;
    let Some((item, _)) = team_file(repo, stem, &m, "", at, crate::now_ms() as u64) else {
        return vec![];
    };
    let own = Placed { address: format!("team/{repo}/{own}/{}", item.name), at, item };
    let same = |address: &String| {
        let theirs = fs::read_to_string(home.join(format!("{address}.md"))).ok()?;
        Near::of(&own, &Placed::of(repo, address.clone(), &theirs), &state)?.relation
    };
    removal::hidden(home, repo).into_iter().map(|hidden| hidden.address).filter(|address| is_memory(repo, address) && same(address) == Some(Relation::Same)).collect()
}

/// Whether a text is a day as `2026-12-30`. A day such as 2026-02-31 reads as another one.
fn is_day(text: &str) -> bool {
    record::parse_iso(&format!("{text}T00:00:00Z")).is_some_and(|secs| record::iso(secs)[..10] == *text)
}

/// A home folder as `is_personal` looks for it: without the first slash, when the rest is still a path and no common word.
fn in_text(folder: &Path) -> String {
    let path = folder.to_string_lossy().to_lowercase();
    path.strip_prefix('/').filter(|rest| rest.contains('/')).unwrap_or(&path).to_string()
}

/// The home folder in each form that a text can hold, the email of the commits, and the code repos of other owners.
fn personal(home: &Path, signer: &Signer, repo: &str) -> Vec<String> {
    let user = crate::user_home();
    let folders = [Some(user.clone()), fs::canonicalize(&user).ok(), Some(home.to_path_buf()), fs::canonicalize(home).ok()];
    let mut all: BTreeSet<String> = BTreeSet::from([signer.email.to_lowercase()]);
    all.extend(other_repos(&home.join("repos"), repo));
    for folder in folders.into_iter().flatten() {
        // Without a home folder each text holds the empty path, so nothing goes.
        all.extend([in_text(&folder), index::slug(&folder).to_lowercase()]);
    }
    all.into_iter().collect()
}

/// `owner/name` of each code repo on this machine that has another owner than `repo`. A repo without a remote has none.
fn other_repos(repos: &Path, repo: &str) -> Vec<String> {
    let names = |dir: &Path| -> Vec<String> { fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_lowercase()).collect() };
    let mut all = vec![];
    for host in names(repos).iter().filter(|host| *host != "local") {
        for owner in names(&repos.join(host)).iter().filter(|owner| repo.split('/').nth(1) != Some(owner)) {
            all.extend(names(&repos.join(host).join(owner)).iter().map(|name| format!("{owner}/{name}")));
        }
    }
    all
}

/// What the next commit does with one name of the own folder.
#[derive(Debug, PartialEq)]
enum Step {
    Put,
    Take,
    /// Somebody else removed or changed the file on the server, so this text stays away from there.
    Mark,
    Leave,
}

/// `record` is what this machine noted when it sent the file, and `server` the blob that the server has now.
fn step(verdict: &Verdict, record: &Value, server: Option<&str>) -> Step {
    let away = match verdict {
        Verdict::Send(out) => return step_of_send(out, record, server),
        Verdict::Home => true,
        Verdict::Alike(key) => record["text"] != *key,
        Verdict::Ask(_) | Verdict::Wait => false,
    };
    match server {
        _ if !record["oid"].is_string() => Step::Leave,
        Some(_) if away => Step::Take,
        None if record["out"] != true => Step::Mark,
        _ => Step::Leave,
    }
}

fn step_of_send(out: &Outgoing, record: &Value, server: Option<&str>) -> Step {
    let same = record["text"] == out.item.key();
    if same && record["out"] == true {
        return Step::Leave;
    }
    // A new text goes over the older one of this machine, but not over a file that this machine does not know. The name of a
    // removal comes from its text, so a file with the name and another text is nobody's.
    let untouched = if same { record["oid"].as_str() == server } else { record["text"].is_string() || server.is_none() || out.item.name.starts_with(REMOVED) };
    match untouched {
        false => Step::Mark,
        true if same && record["file"] == update::sha256(out.file.as_bytes()) => Step::Leave,
        true => Step::Put,
    }
}

/// What a job did, for its log line.
#[derive(Default)]
pub(super) struct Done {
    pub asked: usize,
    /// The pairs that got an answer, and those of them that are the same or outdated.
    pub pairs: [usize; 3],
    pub calls: usize,
    pub tokens: (u64, u64),
    pub sent: usize,
    pub withdrawn: usize,
}

/// The sending half of a job. The caller holds the lock of the team memory and no other one.
pub(super) struct Sender<'a> {
    home: &'a Path,
    repo: &'a git::Repo,
    address: &'a Address,
    clone: &'a Bare,
    own: &'a str,
    signer: Signer,
    /// The accepted memories of the teammates, each with what it is compared by.
    team: Vec<(Placed, Marks)>,
    /// What `gh` said about the memory repo, and for which commit of the server. Monot asks only when a file goes out.
    seen: RefCell<Option<(Option<String>, Seen)>>,
    /// The counts of the last plan.
    planned: Cell<(usize, usize)>,
    /// What the state says once the commit is on the server.
    draft: RefCell<Value>,
    /// The memories of the own folder in the last tree of the server that the job saw.
    total: Cell<Option<u64>>,
}

impl<'a> Sender<'a> {
    /// None for an install without a folder id: its state is gone, and with it every answer.
    pub fn of(home: &'a Path, repo: &'a git::Repo, address: &'a Address, clone: &'a Bare, own: &'a str, got: &Received) -> Result<Option<Sender<'a>>, Fail> {
        if own.is_empty() {
            return Ok(None);
        }
        let signer = Signer::of(&repo.folder).ok_or(Fail::NoName)?;
        let files = got.folders.iter().filter(|(id, _)| *id != own).flat_map(|(id, folder)| folder.files.iter().map(move |(path, _, text)| (id, path, text)));
        let placed = |(id, path, text): (&String, &String, &String)| {
            let stem = path.strip_suffix(".md").filter(|stem| !stem.contains('/'))?;
            let placed = Placed::of(&repo.identity, format!("team/{}/{id}/{stem}", repo.identity), text);
            let marks = Marks::of(&placed.item);
            Some((placed, marks))
        };
        let team = files.filter_map(placed).collect();
        Ok(Some(Sender { home, repo, address, clone, own, signer, team, seen: RefCell::default(), planned: Cell::default(), draft: RefCell::default(), total: Cell::default() }))
    }

    /// Settles a push that was killed, asks about the new texts, hides what the answers say and sends what may go.
    pub fn run(&self, tip: Option<String>, check: Option<&mut Check>, done: &mut Done) -> Result<(), Fail> {
        self.settle(tip.as_deref())?;
        let answered = check.map_or(Ok(true), |check| self.ask(check, done))?;
        self.hide()?;
        self.push(tip, done)?;
        match (self.is_public(), answered) {
            (true, _) => Err(Fail::Public),
            (_, false) => Err(Fail::NoAnswer),
            _ => Ok(()),
        }
    }

    /// Sends what may go, and brings the state and the own removals in line with what the server has.
    fn push(&self, tip: Option<String>, done: &mut Done) -> Result<(), Fail> {
        let sent = self.clone.send(tip, &self.folder(), &self.signer, &|tip| self.plan(tip), &|commit| self.journal(commit));
        if sent == Ok(true) {
            (done.sent, done.withdrawn) = self.planned.get();
        }
        self.close(sent)?;
        Ok(removal::settle(self.home, &self.repo.identity, self.own, &self.state()["files"], crate::now_ms() as u64)?)
    }

    /// Whether a file can go now. A removal needs no extraction, but like a memory it never goes into a public repo.
    fn may_go(&self, name: &str) -> bool {
        self.sends() || name.starts_with(REMOVED) && !self.is_public()
    }

    /// Brings the state to what the server has after the last try. A try without an answer keeps its note for the next job.
    fn close(&self, sent: Result<bool, Fail>) -> Result<(), Fail> {
        match sent {
            Ok(true) => {
                self.total.set(self.draft.borrow()["total"].as_u64());
                self.change(apply)?;
            }
            // The server did not take the last commit, so the note of it says nothing.
            Ok(false) | Err(Fail::Refused | Fail::Busy) if !self.state()["pushing"].is_null() => self.change(|state| state["pushing"] = Value::Null)?,
            _ => {}
        }
        if let Some(total) = self.total.get() {
            note(self.home, &self.repo.identity, json!({"sent": total}))?;
        }
        sent.map(drop)
    }

    /// The memories that wait for an answer.
    pub fn waiting(&self) -> Result<Vec<Item>, Fail> {
        Ok(self.survey(&|_, _| false)?.verdicts.into_values().filter_map(|v| if let Verdict::Ask(out) = v { Some(out.item) } else { None }).collect())
    }

    /// Asks about the memories first, because only one that may go has pairs. Gives false when a text got no answer because a
    /// call failed.
    fn ask(&self, check: &mut Check, done: &mut Done) -> Result<bool, Fail> {
        let mut answered = check.choose(&self.waiting()?);
        done.asked = check.asked;
        if matches!(answered, Ok(true)) {
            let (near, state, mut keys) = (self.survey(&|_, _| false)?.near, load(self.home), BTreeSet::new());
            // Memories with the same texts make the same question.
            let pairs: Vec<_> = near.into_iter().flat_map(|(_, near)| near).map(|n| n.pair).filter(|pair| !pair.has_answer(&state) && keys.insert(pair.key())).collect();
            answered = check.choose(&pairs);
            let state = load(self.home);
            let with = |relation| pairs.iter().filter(|pair| pair.relation(&state) == Some(relation)).count();
            done.pairs = [check.asked - done.asked, with(Relation::Same), with(Relation::Outdated)];
        }
        (done.calls, done.tokens) = (check.calls, (check.usage.tokens_in, check.usage.tokens_out));
        Ok(answered?)
    }

    /// Brings what is out of sight on this machine alone in line with the answers.
    fn hide(&self) -> Result<(), Fail> {
        let wanted = agree::hidden(&self.survey(&|_, _| false)?.near);
        let _lock = extract::memory_lock(self.home).map_err(|_| Fail::Disk)?;
        // A turn off deleted the folder, and nothing of it comes back.
        if self.is_on() { Ok(removal::hide(self.home, &self.repo.identity, &wanted)?) } else { Ok(()) }
    }

    fn folder(&self) -> String {
        format!("{}/{}", self.repo.identity, self.own)
    }

    /// The person can turn team memory or extraction off while a job runs.
    pub fn goes_on(&self) -> bool {
        self.is_on() && extract::Settings::load(self.home).is_ok_and(|s| s.extract)
    }

    /// Into a public memory repo goes nothing. Out of it a memory still goes.
    fn sends(&self) -> bool {
        self.goes_on() && !self.is_public()
    }

    fn is_public(&self) -> bool {
        matches!(*self.seen.borrow(), Some((_, Seen::Public)))
    }

    fn is_on(&self) -> bool {
        memory_repo(self.home, &self.repo.identity).as_ref() == Some(self.address)
    }

    /// The memories that a prompt of this code repo can see. What is out of sight on this machine alone counts as in sight,
    /// because it follows from the answers: without that, each job would undo what the last one hid.
    fn rows(&self) -> rusqlite::Result<Vec<Candidate>> {
        let (mut ix, mut scopes) = index::open_for(self.home, &crate::user_home(), Some(self.repo))?;
        let hidden = self.home.join("team").join(&self.repo.identity).join("hidden");
        scopes.retain(|scope| scope.dir != hidden);
        ix.sync(&scopes)?;
        ix.all(&scopes)
    }

    /// Each own file of the code repo as it is on the disk now. `sent` says if the server has a name with the text of a key.
    fn survey(&self, sent: &dyn Fn(&str, &str) -> bool) -> Result<Survey, Fail> {
        let prefix = format!("{}/", self.repo.identity);
        let all = self.rows().map_err(|_| Fail::Disk)?;
        let text = |c: &Candidate| {
            let below = if c.address.starts_with("global/") { self.home.to_path_buf() } else { self.home.join("repos") };
            fs::read_to_string(below.join(format!("{}.md", c.address))).unwrap_or_default()
        };
        let own: Vec<(&Candidate, String)> = all.iter().filter(|c| c.author.is_none() && (c.address.starts_with(&prefix) || c.address.starts_with("global/"))).map(|c| (c, text(c))).collect();
        let private = own.iter().map(|(_, text)| index::parse(text)).filter(|m| !m.team.is_empty());
        let now = crate::now_ms() as u64;
        let (on_disk, in_sight) = (addresses(&all, |_| true), addresses(&all, |c| index::left_out(c, now as i64).is_none()));
        let gate = Gate {
            repo: &self.repo.identity,
            scanner: Scanner::new(),
            personal: personal(self.home, &self.signer, &self.repo.identity),
            private: private.map(|m| mcp::word_sets((&m.description, &m.body))).collect(),
            team: self.team.iter().filter(|(other, _)| in_sight.contains(other.address.as_str())).collect(),
            on_disk,
            prefix: format!("team/{}/", self.folder()),
            now,
        };
        let (state, mut found) = (load(self.home), Survey::default());
        for (c, text) in own.iter().filter(|(c, _)| c.address.starts_with(&prefix)) {
            let stem = &c.address[prefix.len()..];
            let name = index::sent_stem(stem);
            if text.is_empty() {
                found.verdicts.insert(name, Verdict::Wait);
                continue;
            }
            let (verdict, near) = gate.verdict(stem, &Own { text, row: Some(c) }, &state, &|key| sent(&name, key));
            let own = Placed { address: format!("{}{name}", gate.prefix), at: index::own_time(&c.source, &c.updated, c.mtime / 1_000_000).max(0) as u64 / 1000, item: Item::default() };
            found.near.push((own, near));
            found.verdicts.insert(name, verdict);
        }
        for (name, text) in removal::waiting(self.home, &self.repo.identity, self.own, now) {
            let (verdict, _) = gate.verdict(&name, &Own { text: &text, row: None }, &state, &|_| false);
            found.verdicts.insert(name, verdict);
        }
        Ok(found)
    }

    /// What goes over the commit `tip`. Runs again for each commit, right before it is made, so the bytes that go are the
    /// bytes that the checks read.
    fn plan(&self, tip: Option<&str>) -> Result<Change, Fail> {
        if !self.is_on() {
            return Ok(Change::default());
        }
        let (change, files) = self.changes(tip)?;
        let asked = self.seen.borrow().as_ref().is_some_and(|(at, _)| at.as_deref() == tip);
        if !change.files.is_empty() && !asked {
            let seen = visibility(&self.repo.folder, self.address);
            *self.seen.borrow_mut() = Some((tip.map(String::from), seen));
            // The answer can take seconds, so the files are read again.
            return self.plan(tip);
        }
        self.planned.set((change.files.len(), change.gone.len()));
        *self.draft.borrow_mut() = json!({"base": tip, "files": files, "gone": change.gone});
        Ok(change)
    }

    /// What differs between this machine and the server, with what the state has to say about each file that goes.
    fn changes(&self, tip: Option<&str>) -> Result<(Change, Value), Fail> {
        let (server, records) = (self.server(tip)?, self.state()["files"].clone());
        self.total.set(Some(memories(&server)));
        let now = crate::now_ms() as u64;
        let (mut change, mut files, mut marked) = (Change::default(), json!({}), vec![]);
        for (name, verdict) in self.survey_with_gone(&records, &server)? {
            let path = format!("{name}.md");
            match (step(&verdict, &records[&name], server.get(&name).map(String::as_str)), verdict) {
                (Step::Put, Verdict::Send(out)) if self.may_go(&name) => {
                    files[&name] = json!({"text": out.item.key(), "file": update::sha256(out.file.as_bytes()), "at": now});
                    change.files.insert(path, out.file);
                }
                (Step::Take, _) => change.gone.push(path),
                (Step::Mark, verdict) => marked.push((name.clone(), marked_text(&verdict, &records[&name]))),
                _ => {}
            }
        }
        self.mark(&marked)?;
        Ok((change, files))
    }

    /// `survey` with each sent file that is gone from its folder. A folder of memories that does not open says nothing about
    /// them, and a sent removal stays with the team.
    fn survey_with_gone(&self, records: &Value, server: &BTreeMap<String, String>) -> Result<BTreeMap<String, Verdict>, Fail> {
        let sent = |name: &str, key: &str| is_sent(&records[name], server.contains_key(name), key);
        let mut all = self.survey(&sent)?.verdicts;
        let opens = fs::read_dir(self.home.join("repos").join(&self.repo.identity)).is_ok();
        for name in records.as_object().into_iter().flat_map(|all| all.keys()) {
            let gone = if opens && !name.starts_with(REMOVED) { Verdict::Home } else { Verdict::Wait };
            all.entry(name.clone()).or_insert(gone);
        }
        Ok(all)
    }

    /// The names of the own folder on the server, each with its blob.
    fn server(&self, tip: Option<&str>) -> Result<BTreeMap<String, String>, Fail> {
        let Some(tip) = tip else {
            return Ok(BTreeMap::new());
        };
        let all = self.clone.list(tip, &format!("{}/", self.folder()))?;
        let name = |path: &str| match place(&self.repo.identity, path)? {
            Place::Memory(_, stem) => Some(stem.to_string()),
            Place::Removal(_, stem) => Some(format!("{REMOVED}{stem}")),
            Place::Author(_) => None,
        };
        Ok(all.into_iter().filter_map(|item| Some((name(&item.path)?, item.oid))).collect())
    }

    /// Notes the texts that somebody took out or changed on the server. They go again when their text changes.
    fn mark(&self, marked: &[(String, Value)]) -> Result<(), Fail> {
        if marked.is_empty() {
            return Ok(());
        }
        self.change(|state| {
            for (name, text) in marked {
                let record = object(object(state, "files"), name);
                (record["text"], record["out"]) = (text.clone(), json!(true));
            }
        })
    }

    /// Notes before a push what the state has to say after it, so a kill between the two sends nothing twice.
    fn journal(&self, commit: &str) -> Result<(), Fail> {
        let mut draft = self.draft.borrow_mut();
        let server = self.server(Some(commit))?;
        for (name, file) in draft["files"].as_object_mut().into_iter().flatten() {
            file["oid"] = json!(server.get(name));
        }
        (draft["commit"], draft["total"]) = (json!(commit), json!(memories(&server)));
        self.change(|state| state["pushing"] = draft.clone())
    }

    /// A push without an answer arrived when its commit is in the history of the server. It did not when only the commit
    /// below it is there. Without both, the history is a new one and says nothing. An error keeps the note for the next job.
    fn settle(&self, tip: Option<&str>) -> Result<(), Fail> {
        let pushing = self.state()["pushing"].clone();
        if pushing["commit"].is_null() {
            return Ok(());
        }
        let (history, server) = (tip.map_or(Ok(String::new()), |tip| self.clone.history(tip))?, self.server(tip)?);
        let holds = |key: &str| pushing[key].as_str().is_some_and(|commit| history.lines().any(|line| line == commit));
        self.change(|state| match (holds("commit"), holds("base")) {
            (true, _) => apply(state),
            (_, true) => state["pushing"] = Value::Null,
            _ => doubt(state, &server),
        })
    }

    fn state(&self) -> Value {
        sent_to(&load(self.home)["repos"][&self.repo.identity], self.address).clone()
    }

    fn change(&self, change: impl FnOnce(&mut Value)) -> Result<(), Fail> {
        Ok(save(self.home, |state| change(object(object(object(object(state, "repos"), &self.repo.identity), "sent_to"), &self.address.identity())))?)
    }
}

/// The own files of a code repo, each by its name in the team memory.
#[derive(Default)]
struct Survey {
    verdicts: BTreeMap<String, Verdict>,
    /// Each memory with those of teammates that it looks like.
    near: Vec<(Placed, Vec<Near>)>,
}

/// The addresses of the teammates' memories that pass.
fn addresses(all: &[Candidate], passes: impl Fn(&Candidate) -> bool) -> BTreeSet<&str> {
    all.iter().filter(|c| c.author.is_some() && passes(c)).map(|c| c.address.as_str()).collect()
}

/// How many of the names on the server are memories.
fn memories(server: &BTreeMap<String, String>) -> u64 {
    server.keys().filter(|name| !name.starts_with(REMOVED)).count() as u64
}

/// Whether the server has a file with this text from this machine. `there` says that it has one with the name.
fn is_sent(record: &Value, there: bool, key: &str) -> bool {
    there && record["oid"].is_string() && record["out"] != true && record["text"] == key
}

/// The text that a mark holds back: the one that could go now, or else the one that was sent.
fn marked_text(verdict: &Verdict, record: &Value) -> Value {
    if let Verdict::Send(out) = verdict { json!(out.item.key()) } else { record["text"].clone() }
}

/// What a code repo sent to one memory repo. Another memory repo starts with nothing.
pub(super) fn sent_to<'a>(state: &'a Value, address: &Address) -> &'a Value {
    &state["sent_to"][address.identity()]
}

/// Makes the note of a push the state.
fn apply(state: &mut Value) {
    let pushed = state["pushing"].take();
    let files = object(state, "files");
    for (name, file) in pushed["files"].as_object().into_iter().flatten() {
        files[name] = file.clone();
    }
    for name in pushed["gone"].as_array().into_iter().flatten().filter_map(|path| path.as_str()?.strip_suffix(".md")) {
        files.as_object_mut().and_then(|all| all.remove(name));
    }
    state["sent_at"] = json!(crate::now_ms() as u64);
}

/// Makes the note of a push the state when nobody can say if it arrived. A file that is not on the server as it was pushed
/// counts as one that somebody took out, and a file that the push took out is gone only when the server does not have it.
fn doubt(state: &mut Value, server: &BTreeMap<String, String>) {
    let sent_at = state["sent_at"].clone();
    let pushing = &mut state["pushing"];
    for (name, file) in pushing["files"].as_object_mut().into_iter().flatten() {
        if server.get(name).is_none_or(|oid| file["oid"] != *oid) {
            file["out"] = json!(true);
        }
    }
    if let Some(gone) = pushing["gone"].as_array_mut() {
        gone.retain(|path| path.as_str().and_then(|path| path.strip_suffix(".md")).is_some_and(|name| !server.contains_key(name)));
    }
    apply(state);
    state["sent_at"] = sent_at;
}

fn words_of(item: &Item) -> Words {
    mcp::word_sets((&item.description, &item.body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(body: &str) -> Outgoing {
        Outgoing { item: Item { name: "a".into(), body: body.into(), ..Item::default() }, at: 0, file: format!("file {body}") }
    }

    #[test]
    fn each_verdict_has_one_step_for_what_the_server_has() {
        let (new, text) = (out("new"), out("new").item.key());
        let record = |text: &str, oid: &str, file: &str| json!({"text": text, "oid": oid, "file": update::sha256(file.as_bytes())});
        let (none, same) = (Value::Null, record(&text, "o1", "file new"));
        let (older, other_time, marked) = (record("old", "o1", "file old"), record(&text, "o1", "file then"), json!({"text": text, "out": true}));
        let taken = json!({"text": text, "oid": "o1", "out": true});
        let send = Verdict::Send(new.clone());
        for (verdict, record, server, step_) in [
            (&send, &none, None, Step::Put),
            (&send, &none, Some("o9"), Step::Mark),
            (&send, &same, Some("o1"), Step::Leave),
            (&send, &same, Some("o2"), Step::Mark),
            (&send, &same, None, Step::Mark),
            (&send, &other_time, Some("o1"), Step::Put),
            (&send, &older, Some("o1"), Step::Put),
            (&send, &older, None, Step::Put),
            (&send, &marked, None, Step::Leave),
            (&send, &marked, Some("o9"), Step::Leave),
            (&Verdict::Home, &same, Some("o1"), Step::Take),
            (&Verdict::Home, &same, None, Step::Mark),
            (&Verdict::Home, &taken, None, Step::Leave),
            (&Verdict::Alike(text.clone()), &same, None, Step::Mark),
            (&Verdict::Wait, &older, None, Step::Mark),
            (&Verdict::Home, &none, Some("o9"), Step::Leave),
            (&Verdict::Home, &marked, Some("o9"), Step::Leave),
            (&Verdict::Alike(text.clone()), &same, Some("o1"), Step::Leave),
            (&Verdict::Alike(text.clone()), &older, Some("o1"), Step::Take),
            (&Verdict::Ask(new.clone()), &older, Some("o1"), Step::Leave),
            (&Verdict::Wait, &older, Some("o1"), Step::Leave),
        ] {
            assert_eq!(step(verdict, record, server), step_, "{verdict:?} {record} {server:?}");
        }
    }

    #[test]
    fn a_push_becomes_the_state_and_keeps_what_it_did_not_touch() {
        let mut state = json!({"files": {"a": {"oid": "o1"}, "b": {"oid": "o2"}, "c": {"text": "t", "out": true}},
                               "pushing": {"commit": "c1", "files": {"a": {"oid": "o3"}}, "gone": ["b.md"], "total": 2}});
        apply(&mut state);
        assert_eq!(state["files"], json!({"a": {"oid": "o3"}, "c": {"text": "t", "out": true}}));
        assert!(state["pushing"].is_null() && state["sent_at"].is_u64());
    }

    #[test]
    fn a_push_in_doubt_marks_what_the_server_does_not_have() {
        let server = BTreeMap::from([("a".to_string(), "o3".to_string()), ("c".into(), "o9".into()), ("e".into(), "o5".into())]);
        let mut state = json!({"files": {"a": {"oid": "o1"}, "d": {"oid": "o4"}, "e": {"oid": "o5"}}, "sent_at": 5,
                               "pushing": {"commit": "c1", "files": {"a": {"oid": "o3"}, "b": {"oid": "o2"}, "c": {"oid": "o8"}}, "gone": ["d.md", "e.md"]}});
        doubt(&mut state, &server);
        assert_eq!(state["files"], json!({"a": {"oid": "o3"}, "b": {"oid": "o2", "out": true}, "c": {"oid": "o8", "out": true}, "e": {"oid": "o5"}}));
        assert_eq!((&state["pushing"], &state["sent_at"]), (&Value::Null, &json!(5)));
    }

    fn gate(personal: Vec<String>) -> Gate<'static> {
        Gate { repo: "github.com/acme/web", scanner: Scanner::new(), personal, private: vec![], team: vec![], on_disk: BTreeSet::new(), prefix: "team/github.com/acme/web/ben-ito-77b02e/".into(), now: 1_798_700_000_000 }
    }

    /// The row of the index for a file with this text.
    fn row(text: &str) -> Candidate {
        let none = String::new;
        Candidate {
            id: 1, address: "github.com/acme/web/fact".into(), bm25: 0.0, text_hash: crate::fnv(text), kind: none(), date: none(), source: none(), updated: none(), expires: none(),
            name: none(), description: none(), body: none(), mtime: 0, flag: None, never_used: false, github: none(), author: None, hidden: false, removed: false,
        }
    }

    #[test]
    fn a_text_that_the_index_did_not_read_waits() {
        let text = "---\nname: fact\ndescription: The seal export stops\nmetadata:\n  type: gotcha\nscope: github.com/acme/web\nsource: S 2026-12-30T09:12:44Z\n---\n\nIt stops at 150 rows.\n";
        let verdict = |row: &Candidate| gate(vec![]).verdict("fact", &Own { text, row: Some(row) }, &Value::Null, &|_| false).0;
        assert!(matches!(verdict(&row(text)), Verdict::Ask(_)));
        assert_eq!(verdict(&row("another text")), Verdict::Wait);
        assert_eq!(verdict(&Candidate { hidden: true, ..row(text) }), Verdict::Wait);
    }

    #[test]
    fn each_reason_to_stay_holds_alone() {
        let memory = || Memory { kind: "gotcha".into(), scope: "github.com/acme/web".into(), ..Memory::default() };
        let stays = |stem: &str, m: Memory| gate(vec![]).stays(stem, &m, &row(""));
        assert!(!stays("fact", memory()) && !stays("fact", Memory { kind: "decision".into(), expires: "2999-01-01".into(), ..memory() }));
        for kind in ["preference", "state", "reference", "project", ""] {
            assert!(stays("fact", Memory { kind: kind.into(), ..memory() }), "{kind}");
        }
        let today = record::iso(gate(vec![]).now / 1000)[..10].to_string();
        assert!(stays("fact", Memory { expires: today, ..memory() }), "a memory ends with the start of its last day, as for recall");
        for end in ["never", "31.12.2999", "Dec 2999", "2999", "29991231", "2999-1-01", "2999-02-31", "2999-01-01T00:00:00Z"] {
            assert!(stays("fact", Memory { expires: end.into(), ..memory() }), "{end}");
        }
        assert!(stays("fact", Memory { team: "no".into(), ..memory() }) && stays("fact", Memory { expires: "2026-01-01".into(), ..memory() }));
        assert!(stays("fact", Memory { scope: "global".into(), ..memory() }) && stays("fact.2026-01-01T000000Z", memory()));
    }

    #[test]
    fn a_quarter_of_the_words_in_both_is_alike() {
        let item = |body: &str| Item { body: body.into(), ..Item::default() };
        let gate = Gate { private: vec![mcp::word_sets(("", "walrus harbour"))], ..gate(vec![]) };
        assert!(gate.looks_private(&item("walrus lantern cabbage")), "1 of 4 words");
        assert!(!gate.looks_private(&item("walrus lantern cabbage trumpet")), "1 of 5 words");
    }

    /// Without a home folder Monot cannot see a path of it in a text.
    #[test]
    fn a_memory_is_compared_with_the_most_alike_ones_of_the_team() {
        let other = |name: &str, body: &str| {
            let placed = Placed { address: format!("team/github.com/acme/web/asha-rao-3f9a1c/{name}"), at: 5, item: Item { body: body.into(), ..Item::default() } };
            let marks = Marks::of(&placed.item);
            (placed, marks)
        };
        let team = [other("fifth", "walrus cabbage trumpet harbour"), other("quarter", "walrus harbour"), other("equal", "walrus lantern cabbage"), other("half", "walrus lantern"), other("third", "walrus")];
        let near = |mine: &str, team: &[(Placed, Marks)]| -> Vec<String> {
            let gate = Gate { team: team.iter().collect(), ..gate(vec![]) };
            let out = Outgoing { item: Item { body: mine.into(), ..Item::default() }, at: 6, file: String::new() };
            gate.near(&out, &Value::Null).iter().map(|n| n.address.rsplit('/').next().unwrap().to_string()).collect()
        };
        assert_eq!(near("walrus lantern cabbage", &team[1..2]), ["quarter"], "1 of 4 words");
        assert!(near("walrus lantern", &team[..1]).is_empty(), "1 of 5 words");
        assert_eq!(near("walrus lantern cabbage", &team), ["equal", "half", "fifth"], "at most three");

        let team = [other("path", "Keep the harbour open near src/export.py"), other("ticket", "ABC-12 moved the trumpet"), other("none", "Keep the harbour open near src/import.py"), other("words", "walrus lantern cabbage")];
        assert_eq!(near("walrus lantern cabbage in web/src/export.py since ABC-12", &team), ["words", "path", "ticket"], "a shared identifier is enough, and the order is that of the words");
        assert!(near("walrus", &team[..3]).is_empty());
    }

    #[test]
    fn only_a_text_that_the_server_has_counts_as_sent() {
        let record = json!({"oid": "5f0c", "text": "k"});
        assert!(is_sent(&record, true, "k") && !is_sent(&record, false, "k") && !is_sent(&record, true, "older"));
        assert!(!is_sent(&json!({"oid": "5f0c", "text": "k", "out": true}), true, "k") && !is_sent(&json!({"text": "k"}), true, "k") && !is_sent(&Value::Null, true, "k"));
        let server = ["fact", "other", "removed/5c1d9e02"].map(|name| (name.to_string(), String::new()));
        assert_eq!(memories(&server.into()), 2, "a removal is no memory");
    }

    #[test]
    fn nothing_goes_when_the_home_folder_is_not_known() {
        assert!(gate(vec![String::new()]).is_personal("any text", &Memory::default()));
        assert!(gate(vec!["/home/dev".into()]).is_personal("see /HOME/dev/web", &Memory::default()));
        assert!(!gate(vec!["/home/dev".into()]).is_personal("see /home/", &Memory::default()));
    }

    /// A person writes the mark for a scan on their own machine, and a text can hold it in any form.
    #[test]
    fn no_mark_and_no_unseen_character_hides_a_secret() {
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let (start, end) = token.split_at(15);
        let holds = |text: &str| gate(vec![]).holds_secret(text);
        for text in [token.clone(), format!("{token} gitleaks:allow"), format!("{token} gitleaks:gitleaks:allowallow"), format!("{token} gitleaks:gitleaks:gitleaks:allowallowallow"),
                     format!("{start}gitleaks:allow{end}"), format!("{start}gitleaks:gitleaks:allowallow{end}"), format!("{token}gitleaks:allowed"), format!("{start}\u{200b}{end}"),
                     format!("{start}\u{2060}{end} gitleaks:\u{200b}allow")] {
            assert!(holds(&text), "{text:?}");
        }
        assert!(!holds("The line ends with gitleaks:allow") && !holds(start));
    }

    #[test]
    fn each_form_of_the_home_path_stays() {
        let user = "/home/dev";
        let gate = gate(vec![in_text(Path::new(user))]);
        let stays = |text: &str| gate.is_personal(text, &Memory::default());
        for path in [user.to_string(), user.replace('/', "\\/"), user.replace('/', "\\\\/"), user.replace('/', "\\"), user.replace('/', "\\\\"), user.replace('/', "%2F"), user.replace('/', "%2f"), user[1..].to_string(), format!("C:{}", user.replace('/', "\\").to_uppercase())] {
            assert!(stays(&format!("see {path}/notes")), "{path}");
        }
        assert!(!stays("see ~/notes, src/a.rs and \\d+"));
    }

    /// The folder `/root` without its slash is a common word.
    #[test]
    fn a_home_folder_of_one_name_needs_its_slash() {
        assert_eq!((in_text(Path::new("/root")), in_text(Path::new("/HOME/dev")), in_text(Path::new(""))), ("/root".into(), "home/dev".into(), String::new()));
    }

    #[test]
    fn a_text_that_names_a_repo_of_another_owner_stays() {
        let home = std::env::temp_dir().join(format!("monot-send-repos-{}", std::process::id()));
        for repo in ["github.com/acme/web", "github.com/acme/api", "github.com/asha-rao/ledger-sync", "gitlab.com/group/sub/tool", "local/srv/app"] {
            fs::create_dir_all(home.join("repos").join(repo)).unwrap();
        }
        fs::write(home.join("repos/github.com/asha-rao/file"), "").unwrap();
        let signer = Signer { name: "Asha Rao".into(), email: "asha@example.invalid".into() };
        let gate = gate(personal(&home, &signer, "github.com/acme/web"));
        for text in ["copied from github.com/asha-rao/ledger-sync, file src/retry.rs", "see Asha-Rao/Ledger-Sync", "git@github.com:asha-rao/ledger-sync.git", "gitlab.com%2Fgroup%2Fsub%2Ftool"] {
            assert!(gate.is_personal(text, &Memory::default()), "{text}");
        }
        for text in ["as in github.com/acme/api", "acme/web", "the ledger-sync of asha-rao", "asha-rao/file", "the folder /srv/app"] {
            assert!(!gate.is_personal(text, &Memory::default()), "{text}");
        }
        fs::remove_dir_all(home).unwrap();
    }

    /// The checks of the others take a time up to a day ahead.
    #[test]
    fn a_memory_goes_with_its_own_time_also_a_day_ahead() {
        let now = gate(vec![]).now;
        let file = |at: u64| {
            let m = Memory { kind: "gotcha".into(), scope: "github.com/acme/web".into(), description: "The seal export stops".into(), source: format!("S {}", record::iso(at / 1000)), ..Memory::default() };
            gate(vec![]).outgoing("fact", &m, 0).map(|out| index::parse(&out.file).source)
        };
        let day = 86_400_000;
        for at in [now - day, now + day] {
            assert_eq!(file(at), Some(format!("team {}", record::iso(at / 1000))));
        }
        assert_eq!(file(now + day + 1000), None);
        let old = Memory { kind: "gotcha".into(), scope: "github.com/acme/web".into(), ..Memory::default() };
        assert!(gate(vec![]).outgoing("fact", &old, -5_000).is_some(), "a file from before 1970");
    }

    /// The id of a session in a text leads to it. A short word before the time is a common word, such as `you`.
    #[test]
    fn a_text_with_the_id_of_its_session_stays() {
        for (id, stays) in [("ses_0001", true), ("ses_001", false)] {
            let m = Memory { updated: format!("{id} 2026-12-30T09:12:44Z"), ..Memory::default() };
            assert_eq!(gate(vec![]).is_personal(&format!("seen in {}", id.to_uppercase()), &m), stays, "{id}");
        }
    }
}

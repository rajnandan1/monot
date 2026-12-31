//! The standing habits that SessionStart lists, and how often the runs of a repo needed each one.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::index::{self, Candidate, Memory, Rank};

/// Stays under Claude Code's 10,000-character hook cap.
const MAX_CHARS: usize = 9_900;

/// Ends the line of a repo rule that the person's typed words do not hold.
const PASTED_MARK: &str = " (from pasted text)";

/// Global preferences first, newest change first, then the repo's rules in the order of `index::repo_rules`.
pub struct Habits {
    identity: Option<String>,
    pub global: Vec<Candidate>,
    pub rules: Vec<(Memory, Candidate)>,
}

/// What one session start lists.
pub struct Choice {
    pub text: String,
    pub shown: Vec<bool>,
    /// Shown, or skipped because a shown line or a loaded file states it.
    pub listed: Vec<bool>,
    /// How many did not fit.
    pub left: usize,
    /// For a list that is too long: the lines skipped as copies and as stated, and the runs that the counts rest on.
    pub skipped: Option<(usize, usize, u32)>,
}

impl Habits {
    pub fn load(ix: &index::Index, scopes: &[index::Scope], identity: Option<&str>) -> rusqlite::Result<Habits> {
        let now = crate::now_ms() as i64;
        let (mut global, rest): (Vec<_>, Vec<_>) = ix.all(scopes)?.into_iter().partition(|c| c.address.starts_with("global/"));
        global.retain(|c| c.kind == "preference" && index::flag_note(c, now).is_none());
        global.sort_by_key(|c| (Reverse(index::changed_at(c).to_string()), c.address.clone()));
        let rules = identity.map(|i| index::repo_rules(&crate::home(), rest, &format!("{i}/"), now)).unwrap_or_default();
        Ok(Habits { identity: identity.map(str::to_string), global, rules })
    }

    pub fn all(&self) -> Vec<&Candidate> {
        self.global.iter().chain(self.rules.iter().map(|(_, c)| c)).collect()
    }

    /// Whether the full list passes the cap. Only then does Monot count, check and choose.
    pub fn too_long(&self) -> bool {
        self.text(&vec![true; self.all().len()], 0).chars().count() > MAX_CHARS
    }

    /// The list with the lines of `shown`, and `left` more that did not fit.
    fn text(&self, shown: &[bool], left: usize) -> String {
        let global = self.global.len();
        let first_pasted = global + self.rules.iter().position(|(m, _)| m.by == Rank::Brief).unwrap_or(self.rules.len());
        let (here, order) = self.identity.as_ref().map_or((String::new(), ""), |i| {
            (format!("; {i}/ ones apply in this repo"), " When two lines of this repo disagree, follow the earlier one.")
        });
        let lines: Vec<String> = self
            .all()
            .iter()
            .enumerate()
            .filter(|(i, _)| shown[*i])
            .map(|(i, c)| format!("- {}: {}{}", c.address, c.description, if i < first_pasted { "" } else { PASTED_MARK }))
            .collect();
        let cut = match (&self.identity, self.rules.is_empty()) {
            (None, _) => ", the ones changed longest ago.",
            (_, true) => {
                ". Cut first are the ones that earlier sessions of this repo needed least often; among equals, the ones \
                 changed longest ago."
            }
            _ => {
                ". Cut first are the ones that earlier sessions of this repo needed least often; among equals, this repo's \
                 lines that are not from the user's own words, then ones of unknown origin, then the user's own, then global \
                 ones, oldest change first. Monot shows a left-out rule of this repo that names files or commands when the \
                 work touches them."
            }
        };
        let both = shown[..global].contains(&true) && shown[global..].contains(&true);
        // Else the sentence that puts repo lines first would also put a pasted one over a global line.
        let also = if both { ", also to a global line" } else { "" };
        let pasted = shown[first_pasted..].contains(&true);
        let gives_way = if pasted { format!(" A line marked{PASTED_MARK} gives way to every other line{also}.") } else { String::new() };
        let local = if both { " When a line of this repo and a global line disagree, follow the line of this repo." } else { "" };
        let head = format!(
            "{}\n{}",
            crate::said(&format!(
                "Monot: the user's standing habits. global/ ones apply in every repo{here}. Follow a habit when the task touches it. \
                 For a line that says to read the rule, call mcp__plugin_monot_monot__recall with `query` set to its address first.{order}{local}{gives_way}"
            )),
            lines.join("\n")
        );
        match left {
            0 => head,
            left => format!(
                "{head}\n{}",
                crate::said(&format!(
                    "{left} more habits did not fit{cut} To look for one, call mcp__plugin_monot_monot__recall with words of the task as `query`."
                ))
            ),
        }
    }

    /// All lines when they fit. Else the lines that the repo's work needed most often, without the ones that a loaded
    /// file states and without copies, printed in the list's own order.
    pub fn choose(&self, user_home: &Path, folder: Option<&Path>) -> Choice {
        let all = self.all();
        let n = all.len();
        if !self.too_long() {
            let shown = vec![true; n];
            return Choice { text: self.text(&shown, 0), listed: shown.clone(), shown, left: 0, skipped: None };
        }
        let mut order: Vec<usize> = (0..n).collect();
        let (mut stated, mut copies, mut runs) = (vec![false; n], vec![], 0);
        if let Some(identity) = &self.identity {
            let needs = load(&crate::home());
            let mut scores: Vec<f64> = all.iter().map(|c| score(&needs, identity, &c.address)).collect();
            runs = needs.get(identity).map_or(0, |r| r.runs);
            if let Some(check) = needs.get(identity).and_then(|r| r.checks.get(agent())) {
                let files: HashMap<String, String> = crate::cli::loaded_files(agent(), folder, user_home)
                    .into_iter()
                    .map(|(name, text)| (name, crate::fnv(&text)))
                    .collect();
                let same = |i: usize, address: &str, hash: &str| all[i].address == address && crate::fnv(&all[i].description) == hash;
                for s in check.stated.iter().filter(|s| files.get(&s.file) == Some(&s.text)) {
                    (0..n).filter(|&i| same(i, &s.address, &s.description)).for_each(|i| stated[i] = true);
                }
                let group = |g: &Vec<(String, String)>| (0..n).filter(|&i| g.iter().any(|(a, h)| same(i, a, h))).collect::<Vec<_>>();
                copies = check.copies.iter().map(group).collect();
            }
            // Copies rank together, so that today's order decides which of them is listed.
            for group in &copies {
                let best = group.iter().map(|&i| scores[i]).fold(0.0, f64::max);
                group.iter().for_each(|&i| scores[i] = best);
            }
            order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
        }
        let known = stated.iter().filter(|s| **s).count();
        let walk = |limit: Option<usize>| {
            let (mut shown, mut listed) = (vec![false; n], stated.clone());
            let (mut copied, mut taken, mut full) = (0, 0, false);
            for &i in order.iter().filter(|&&i| !stated[i]) {
                if copies.iter().any(|g: &Vec<usize>| g.contains(&i) && g.iter().any(|&j| shown[j])) {
                    listed[i] = true;
                    copied += 1;
                } else if !full {
                    shown[i] = true;
                    full = limit.is_some_and(|max| self.text(&shown, n - known - copied - taken - 1).chars().count() > max);
                    shown[i] = !full;
                    listed[i] = !full;
                    taken += usize::from(!full);
                }
            }
            (shown, listed, copied, n - known - copied - taken)
        };
        let mut chosen = walk(None);
        if self.text(&chosen.0, 0).chars().count() > MAX_CHARS {
            chosen = walk(Some(MAX_CHARS));
        }
        let (shown, listed, copied, left) = chosen;
        Choice { text: self.text(&shown, left), shown, listed, left, skipped: Some((copied, known, runs)) }
    }
}

/// The habits as the model calls get them, with the ids `h1`, `h2` and so on.
pub fn lines(all: &[&Candidate]) -> String {
    let line = |(i, c): (usize, &&Candidate)| format!("- h{}: {}: {}", i + 1, c.address.rsplit('/').next().unwrap_or_default(), c.description);
    all.iter().enumerate().map(line).collect::<Vec<_>>().join("\n")
}

pub fn agent() -> &'static str {
    match crate::record::coding_agent() {
        "" => "claude-code",
        other => other,
    }
}

#[derive(Serialize, Deserialize, Default, Clone, Copy)]
struct Count {
    seen: u32,
    needed: u32,
}

/// What the last check call of a coding agent found. Every part carries the hash of the text that it was found in.
#[derive(Serialize, Deserialize, Default)]
pub struct Check {
    pub input: String,
    pub stated: Vec<Stated>,
    /// Each group's addresses with the hashes of their descriptions.
    pub copies: Vec<Vec<(String, String)>>,
}

#[derive(Serialize, Deserialize)]
pub struct Stated {
    pub address: String,
    pub description: String,
    /// The file's name as `cli::loaded_files` gives it, and the hash of its text.
    pub file: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Repo {
    runs: u32,
    habits: BTreeMap<String, Count>,
    checks: BTreeMap<String, Check>,
}

/// `needs.json`, by repo identity.
type Needs = BTreeMap<String, Repo>;

fn load(home: &Path) -> Needs {
    let Ok(text) = fs::read_to_string(home.join("needs.json")) else {
        return Needs::new();
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        crate::log(json!({"event": "error", "cmd": "needs", "error": e.to_string()}));
        Needs::new()
    })
}

/// How often the runs of this repo needed a habit. A global habit starts from what the other repos showed, a rule from 1.
fn score(needs: &Needs, identity: &str, address: &str) -> f64 {
    let (mut needed, mut seen) = (1, 1);
    if address.starts_with("global/") {
        for c in needs.iter().filter(|(k, _)| *k != identity).filter_map(|(_, r)| r.habits.get(address)) {
            needed += u64::from(c.needed);
            seen += u64::from(c.seen);
        }
    }
    let own = needs.get(identity).and_then(|r| r.habits.get(address)).copied().unwrap_or_default();
    (u64::from(own.needed) * seen + needed) as f64 / (seen * (u64::from(own.seen) + 1)) as f64
}

/// Changes a repo's entry and drops the habits that no longer exist. Only a holder of `extract/run.lock` writes.
fn change(home: &Path, identity: &str, edit: impl FnOnce(&mut Repo)) -> std::io::Result<()> {
    let mut needs = load(home);
    let repo = needs.entry(identity.to_string()).or_default();
    edit(repo);
    let exists = |address: &str| {
        let dir = if address.starts_with("global/") { home.to_path_buf() } else { home.join("repos") };
        dir.join(format!("{address}.md")).exists()
    };
    repo.habits.retain(|address, _| exists(address));
    for check in repo.checks.values_mut() {
        check.stated.retain(|s| exists(&s.address));
        check.copies.iter_mut().for_each(|group| group.retain(|(address, _)| exists(address)));
    }
    crate::write_atomic(&home.join("needs.json"), &serde_json::to_string(&needs)?)
}

/// One run: each listed habit was seen, and each of `needed` was needed.
pub fn count(home: &Path, identity: &str, listed: &[String], needed: &[String]) -> std::io::Result<()> {
    change(home, identity, |repo| {
        repo.runs = repo.runs.saturating_add(1);
        for address in listed {
            let count = repo.habits.entry(address.clone()).or_default();
            count.seen = count.seen.saturating_add(1);
            count.needed = count.needed.saturating_add(u32::from(needed.contains(address)));
        }
    })
}

/// The input hash of the coding agent's last check of this repo.
pub fn last_input(home: &Path, identity: &str) -> Option<String> {
    Some(load(home).remove(identity)?.checks.remove(agent())?.input)
}

pub fn save_check(home: &Path, identity: &str, check: Check) -> std::io::Result<()> {
    change(home, identity, |repo| {
        repo.checks.insert(agent().to_string(), check);
    })
}

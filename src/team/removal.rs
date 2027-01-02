//! The files that take a memory out of sight: the own removals, which go to the team, and those for this machine alone.

use super::{dir, is_memory, linked, removal_file, write_if_new};
use crate::{extract, index, record};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The line of a removal that waits to be sent. A file of the memory repo cannot bring it, because `removal_file` leaves it out.
const WAITS: &str = "waits: yes";

/// The start of the line with the address of the memory that hides another one on this machine alone.
const WINNER: &str = "winner: ";

/// The start of a removal's name in the own folder, and of its record in the state.
pub(super) const REMOVED: &str = "removed/";

fn text(address: &str, at: u64) -> String {
    format!("---\nremoves: {address}\nsource: team {}\n---\n", record::iso(at))
}

/// The file with one more line.
fn with_line(text: &str, line: &str) -> String {
    text.replacen("\n---", &format!("\n{line}\n---"), 1)
}

pub(super) fn waits(text: &str) -> bool {
    text.lines().any(|line| line == WAITS)
}

/// Whether the file is an own removal that waits and says something else than `text`. Each member can write a file with its name.
pub(super) fn is_other(path: &Path, text: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|old| waits(&old) && old != with_line(text, WAITS))
}

/// Writes an own removal that the next job sends. Its name comes from the address and the time, so a second removal of a
/// memory that changed is a file of its own.
pub(super) fn add(home: &Path, repo: &str, own: &str, address: &str, at: u64) -> io::Result<()> {
    let text = text(address, at);
    let path = dir(home).join(repo).join(own).join(format!("{REMOVED}{}.md", crate::fnv(&text)));
    if let Some(link) = linked(home, path.parent().unwrap_or(&path)) {
        return Err(io::Error::other(format!("{} is a link, and Monot changes nothing through a link", link.display())));
    }
    crate::write_atomic(&path, &with_line(&text, WAITS))
}

/// The own removals that wait, each with its name and its text for the team. One that no check of the others takes is left out.
pub(super) fn waiting(home: &Path, repo: &str, own: &str, now: u64) -> BTreeMap<String, String> {
    let files = index::files(&dir(home).join(repo).join(own).join("removed"), false);
    let text = |path: &Path| fs::read_to_string(path).ok().filter(|text| waits(text)).and_then(|text| removal_file(repo, &text, now));
    files.into_iter().filter_map(|(path, ..)| Some((format!("{REMOVED}{}", path.file_stem()?.to_str()?), text(&path)?.1))).collect()
}

/// Takes the line off each removal that the state has a record of. From then on the next get decides if the file stays.
pub(super) fn settle(home: &Path, repo: &str, own: &str, records: &Value, now: u64) -> io::Result<()> {
    let _lock = extract::memory_lock(home).map_err(io::Error::other)?;
    for (name, text) in waiting(home, repo, own, now).iter().filter(|(name, _)| records[name.as_str()].is_object()) {
        crate::write_atomic(&dir(home).join(repo).join(own).join(format!("{name}.md")), text)?;
    }
    Ok(())
}

fn hidden_dir(home: &Path, repo: &str) -> PathBuf {
    dir(home).join(repo).join("hidden")
}

/// Whether a name in that folder is one that Monot gives, or a temporary file of `write_atomic`.
fn is_own_name(name: &str) -> bool {
    let (stem, end) = name.split_once('.').unwrap_or_default();
    let temporary = end.strip_prefix("tmp").is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
    stem.len() == 16 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && (end == "md" || temporary)
}

/// Makes the folder of what is out of sight here alone hold exactly these addresses, each with the time of its memory, so a
/// later change shows it again, and with the address of the one that hides it. Any other file stays. The caller holds
/// `memory_lock`.
pub(super) fn hide(home: &Path, repo: &str, wanted: &BTreeMap<String, (u64, String)>) -> io::Result<()> {
    let folder = hidden_dir(home, repo);
    if linked(home, &folder).is_some() {
        // What is behind a link is not Monot's, and the index follows none.
        return Ok(());
    }
    let file = |(address, (at, winner)): (&String, &(u64, String))| {
        (folder.join(format!("{}.md", crate::fnv(address))), with_line(&text(address, *at), &format!("{WINNER}{winner}")))
    };
    let files: BTreeMap<PathBuf, String> = wanted.iter().map(file).collect();
    for entry in fs::read_dir(&folder).into_iter().flatten().flatten().filter(|e| is_own_name(&e.file_name().to_string_lossy()) && e.file_type().is_ok_and(|t| t.is_file())) {
        if !files.contains_key(&entry.path()) {
            fs::remove_file(entry.path())?;
        }
    }
    for (path, text) in &files {
        write_if_new(path, text, None)?;
    }
    let _ = fs::remove_dir(folder);
    Ok(())
}

/// A memory that is out of sight on this machine alone.
pub(super) struct Hidden {
    path: PathBuf,
    pub address: String,
    /// The one that hides it.
    pub winner: String,
}

pub(super) fn hidden(home: &Path, repo: &str) -> Vec<Hidden> {
    let files = index::files(&hidden_dir(home, repo), false).into_iter();
    let read = |path: PathBuf| {
        let text = fs::read_to_string(&path).ok()?;
        let winner = text.lines().find_map(|line| line.strip_prefix(WINNER)).unwrap_or_default().to_string();
        Some(Hidden { path, address: index::parse(&text).removes, winner })
    };
    files.filter(|(path, ..)| path.file_name().is_some_and(|name| is_own_name(&name.to_string_lossy()))).filter_map(|(path, ..)| read(path)).collect()
}

/// Shows each memory again whose winner is gone from this disk, or taken away by one of `removals`, which has the latest time
/// in milliseconds for each address. `own` is the own folder. The caller holds `memory_lock`.
pub(super) fn show(home: &Path, repo: &str, own: &str, removals: &BTreeMap<String, u64>) -> io::Result<()> {
    let (folder, all) = (hidden_dir(home, repo), hidden(home, repo));
    if all.is_empty() || linked(home, &folder).is_some() {
        return Ok(());
    }
    let address = |path: &Path| Some(format!("team/{repo}/{own}/{}", index::sent_stem(&path.file_stem()?.to_string_lossy())));
    let mine: BTreeMap<String, (PathBuf, i64)> = index::files(&home.join("repos").join(repo), false).into_iter().filter_map(|(path, changed, _)| Some((address(&path)?, (path, changed / 1_000_000)))).collect();
    for hidden in all {
        let file = mine.get(&hidden.winner).cloned().or_else(|| is_memory(repo, &hidden.winner).then(|| (home.join(format!("{}.md", hidden.winner)), 0)));
        let at = file.and_then(|(path, changed)| time_of(&path, changed));
        if at.is_none_or(|at| removals.get(&hidden.winner).is_some_and(|removed| *removed >= at)) {
            fs::remove_file(hidden.path)?;
        }
    }
    let _ = fs::remove_dir(folder);
    Ok(())
}

/// The own time in milliseconds of the memory in a file, without the part below the second, which a removal does not have.
/// None when the file is gone.
fn time_of(path: &Path, changed: i64) -> Option<u64> {
    let m = index::parse(&fs::read_to_string(path).ok()?);
    Some(index::own_time(&m.source, &m.updated, changed).max(0) as u64 / 1000 * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_names_that_monot_gives_are_its_own() {
        for own in ["af63dc4c8601ec8c.md", "af63dc4c8601ec8c.tmp12"] {
            assert!(is_own_name(own), "{own}");
        }
        for other in ["backup.txt", "note.md", "af63dc4c8601ec8c", "af63dc4c8601ec8c.txt", "af63dc4c8601ec8c.tmp", "af63dc4c8601ec8c.tmpx", "af63dc4c8601ec8c.md.orig", "AF63DC4C8601EC8C.md", "af63dc4c8601ec8.md", ""] {
            assert!(!is_own_name(other), "{other}");
        }
    }
}

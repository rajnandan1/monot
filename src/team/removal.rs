//! The files that take a memory out of sight: the own removals, which go to the team, and those for this machine alone.

use super::{dir, linked, removal_file, write_if_new};
use crate::{extract, index, record};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The line of a removal that waits to be sent. A file of the memory repo cannot bring it, because `removal_file` leaves it out.
const WAITS: &str = "\nwaits: yes";

/// The start of a removal's name in the own folder, and of its record in the state.
pub(super) const REMOVED: &str = "removed/";

fn text(address: &str, at: u64) -> String {
    format!("---\nremoves: {address}\nsource: team {}\n---\n", record::iso(at))
}

pub(super) fn waits(text: &str) -> bool {
    text.contains(WAITS)
}

/// Writes an own removal that the next job sends. Its name comes from the address and the time, so a second removal of a
/// memory that changed is a file of its own, and nobody can take the name before.
pub(super) fn add(home: &Path, repo: &str, own: &str, address: &str, at: u64) -> io::Result<()> {
    let text = text(address, at);
    let path = dir(home).join(repo).join(own).join(format!("{REMOVED}{}.md", crate::fnv(&text)));
    if let Some(link) = linked(home, path.parent().unwrap_or(&path)) {
        return Err(io::Error::other(format!("{} is a link, and Monot changes nothing through a link", link.display())));
    }
    crate::write_atomic(&path, &text.replacen("\n---", &format!("{WAITS}\n---"), 1))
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

/// Makes the folder of what is out of sight here alone hold exactly these addresses, each with the time of its memory, so a
/// later change shows it again. The caller holds `memory_lock`.
pub(super) fn hide(home: &Path, repo: &str, wanted: &BTreeMap<String, u64>) -> io::Result<()> {
    let folder = hidden_dir(home, repo);
    if linked(home, &folder).is_some() {
        // What is behind a link is not Monot's, and the index follows none.
        return Ok(());
    }
    let files: BTreeMap<PathBuf, String> = wanted.iter().map(|(address, at)| (folder.join(format!("{}.md", crate::fnv(address))), text(address, *at))).collect();
    for entry in fs::read_dir(&folder).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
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

/// The addresses that are out of sight on this machine alone.
pub(super) fn hidden(home: &Path, repo: &str) -> Vec<String> {
    let files = index::files(&hidden_dir(home, repo), false).into_iter();
    files.filter_map(|(path, ..)| Some(index::parse(&fs::read_to_string(path).ok()?).removes)).collect()
}

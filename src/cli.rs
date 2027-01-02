use crate::mcp::{Kind, copy_name, file_of, replaced_copies};
use crate::{codex, git, index, opencode};
use std::fs;
use std::path::{Path, PathBuf};

pub const RESTORE_HELP: &str = "\
Usage: monot restore <address>
       monot restore <address> --to <time or number>

The first form lists the replaced copies of a memory, newest first: the old texts that
Monot kept in replaced/ each time extraction or the remember tool rewrote the memory.
The second form puts one copy back, chosen by its number or its time in that list. The
current text first goes to replaced/ too, so a restore can be undone the same way.
<address> is the memory's address, as a recalled line shows it.
";

pub const SUGGESTIONS_HELP: &str = "\
Usage: monot suggestions
       monot suggestions --apply <n>
       monot suggestions --drop <n>

The first form lists, numbered, the lines that an earlier version suggested and that still
wait, then the rules that Monot keeps for the repo in the working directory, in the order a
session gets them.
--apply adds line n to CLAUDE.md at the root of the folder. When the folder has neither
CLAUDE.md nor .claude/CLAUDE.md, the line goes into AGENTS.md, which is created when it is
missing, because Claude Code stops reading AGENTS.md when there is a CLAUDE.md. A waiting
line then leaves the list, and a stored rule stays stored.
--drop removes line n and adds nothing. For a stored rule it deletes the memory, as the
forget tool does.
";

/// The copy's time as its file name keeps it: `2026-12-03T055600Z`, with `-2` when that second was taken.
fn stamp<'a>(copy: &'a Path, stem: &str) -> &'a str {
    copy.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(stem)?.strip_prefix('.')?.strip_suffix(".md"))
        .unwrap_or_default()
}

fn shown(stamp: &str) -> String {
    match (stamp.get(..13), stamp.get(13..15), stamp.get(15..)) {
        (Some(a), Some(b), Some(c)) => format!("{a}:{b}:{c}"),
        _ => stamp.to_string(),
    }
}

fn copies(path: &Path) -> (String, Vec<PathBuf>) {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut copies = replaced_copies(path, &stem);
    copies.sort_by(|a, b| stamp(b, &stem).cmp(stamp(a, &stem)));
    (stem, copies)
}

fn copy_lines(stem: &str, copies: &[PathBuf]) -> String {
    copies
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let description = index::parse(&fs::read_to_string(c).unwrap_or_default()).description;
            format!("{}  {}  {description}\n", i + 1, shown(stamp(c, stem)))
        })
        .collect()
}

fn shell_address(address: &str) -> String {
    if address.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-@:".contains(&b)) {
        return address.to_string();
    }
    format!("'{}'", address.replace('\'', "'\\''"))
}

pub(crate) fn replaced_block(path: &Path, address: &str) -> String {
    let (stem, copies) = copies(path);
    if copies.is_empty() {
        return String::new();
    }
    let shown = copies.len().min(3);
    let lines = copy_lines(&stem, &copies[..shown]);
    let mut block = format!("Replaced copies, newest first. They hold older text that can be wrong now:\n{}", lines.trim_end_matches('\n'));
    let more = copies.len() - shown;
    if more > 0 {
        let noun = if more == 1 { "copy" } else { "copies" };
        block.push_str(&format!("\n{more} more replaced {noun}. Run monot restore {} to list all.", shell_address(address)));
    }
    block
}

/// Lists a fact's replaced copies, or puts the one `to` names back after its current text goes to `replaced/`.
/// The index reindexes the file on its next sync, since the rewrite changes its mtime.
pub fn restore(
    address: &str,
    to: Option<&str>,
    home: &Path,
    user_home: &Path,
    secs: u64,
) -> Result<String, String> {
    let (path, kind) = file_of(address, home, user_home)
        .ok_or_else(|| format!("{address} is not a memory address"))?;
    match kind {
        Kind::Builtin => {
            return Err(format!(
                "{address} is a Claude Code memory file: Monot never rewrites it, so it has no replaced copies"
            ));
        }
        Kind::Handoff => {
            return Err(format!(
                "{address} is a handoff record: it has no replaced copies"
            ));
        }
        Kind::Fact => {}
    }
    // Only a restore writes, and it holds the lock from its read of the copies to its write.
    let _lock = to.map(|_| crate::extract::memory_lock(home)).transpose().map_err(|e| format!("not restored: {e}"))?;
    let (stem, copies) = copies(&path);
    let Some(to) = to else {
        if copies.is_empty() {
            return Ok(format!("{address} has no replaced copies.\n"));
        }
        return Ok(copy_lines(&stem, &copies));
    };
    let chosen = to
        .parse::<usize>()
        .ok()
        .and_then(|n| copies.get(n.checked_sub(1)?))
        .or_else(|| {
            copies
                .iter()
                .find(|c| stamp(c, &stem) == to.replace(':', ""))
        })
        .ok_or_else(|| {
            format!(
                "no replaced copy of {address} is {to}; run monot restore {} to list them", shell_address(address)
            )
        })?;
    let text = fs::read(chosen).map_err(|e| e.to_string())?;
    let mut saved = String::new();
    if path.is_file() {
        let backup = free_copy(&path, &stem, secs);
        crate::write_atomic(&backup, &fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        saved = format!(" Its text before the restore is in {}.", backup.display());
    }
    crate::write_atomic(&path, &text).map_err(|e| e.to_string())?;
    // The text that was just saved is now copy 1, so the numbers from before this restore name other copies.
    let (_, now) = self::copies(&path);
    Ok(format!(
        "Restored {address} from {}.{saved}\nThe copies have new numbers:\n{}",
        chosen.display(),
        copy_lines(&stem, &now)
    ))
}

pub(crate) fn free_copy(path: &Path, stem: &str, secs: u64) -> PathBuf {
    let dir = path.with_file_name("replaced");
    let first = copy_name(stem, secs);
    let base = first.trim_end_matches(".md");
    let mut copy = dir.join(&first);
    let mut n = 1;
    while copy.exists() {
        n += 1;
        copy = dir.join(format!("{base}-{n}.md"));
    }
    copy
}

/// A suggestion line is `- <line> (<session id>, <date>)`; only `<line>` goes into CLAUDE.md or AGENTS.md.
fn line_of(entry: &str) -> &str {
    let line = entry.strip_prefix("- ").unwrap_or(entry);
    line.rsplit_once(" (")
        .filter(|(_, tail)| tail.ends_with(')'))
        .map_or(line, |(l, _)| l)
}

/// `CLAUDE.md` is `agents` under another name: it links to it or imports it.
fn includes(own: &Path, agents: &Path) -> bool {
    let Ok(agents) = fs::canonicalize(agents) else {
        return false;
    };
    let same = |file: &Path| fs::canonicalize(file).is_ok_and(|f| f == agents);
    let dir = own.parent().unwrap_or(own);
    let text = fs::read_to_string(own).unwrap_or_default();
    same(own)
        || text
            .split_whitespace()
            .filter_map(|w| w.strip_prefix('@'))
            .any(|p| same(&dir.join(p)))
}

/// Codex reads `CLAUDE.md` where no `AGENTS.md` is, when its settings name it.
fn codex_reads_claude_md(codex_home: &Path) -> bool {
    fs::read_to_string(codex_home.join("config.toml"))
        .unwrap_or_default()
        .lines()
        .any(|l| {
            l.trim_start().starts_with("project_doc_fallback_filenames")
                && (l.contains("\"CLAUDE.md\"") || l.contains("'CLAUDE.md'"))
        })
}

/// A larger instruction file is left out of the check of the habits.
const LOADED_BYTES: u64 = 64 * 1024;

/// Codex's own default limit: it cuts a longer instruction file of a repo.
const CODEX_DOC_BYTES: u64 = 32 * 1024;

fn codex_doc_bytes(codex_home: &Path) -> u64 {
    let config = fs::read_to_string(codex_home.join("config.toml")).unwrap_or_default();
    let set = config.lines().find_map(|l| l.trim().strip_prefix("project_doc_max_bytes")?.trim().strip_prefix('=')?.split('#').next()?.trim().replace('_', "").parse().ok());
    set.unwrap_or(CODEX_DOC_BYTES)
}

/// The files of the checkout at `folder` that the coding agent reads by itself at the start of a session.
fn repo_files(agent: &str, folder: &Path, user_home: &Path, codex_reads_claude_md: bool) -> Vec<&'static str> {
    let has = |name: &str| folder.join(name).exists();
    match agent {
        "codex" if !has("AGENTS.md") && codex_reads_claude_md => vec!["CLAUDE.md"],
        "codex" => vec!["AGENTS.md"],
        // https://github.com/anomalyco/opencode/blob/v2.7.0/packages/core/src/session/instructions.ts
        "opencode" => vec![if has("AGENTS.md") { "AGENTS.md" } else { "CLAUDE.md" }],
        // https://code.claude.com/docs/en/memory#agents-md
        _ => {
            const OWN: [&str; 3] = ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"];
            let mut files = OWN.to_vec();
            files.retain(|name| has(name));
            let agents = folder.join("AGENTS.md");
            // A Claude file of a folder above also keeps Claude Code from `AGENTS.md`, but the user's own file does not.
            let users = fs::canonicalize(user_home.join(".claude/CLAUDE.md")).ok();
            let above = folder.ancestors().skip(1).any(|dir| {
                OWN.iter().map(|name| dir.join(name)).any(|file| file.is_file() && fs::canonicalize(&file).ok() != users)
            });
            if (files.is_empty() && !above) || files.iter().any(|name| includes(&folder.join(name), &agents)) {
                files.push("AGENTS.md");
            }
            files
        }
    }
}

/// The instruction files that the coding agent reads by itself, as (name, text): those of the user's home, then those of
/// the checkout at `repo`. A name is the same in every checkout of a repo.
pub(crate) fn loaded_files(agent: &str, repo: Option<&Path>, user_home: &Path) -> Vec<(String, String)> {
    let claude = user_home.join(".claude/CLAUDE.md");
    let global = match agent {
        "codex" => Some(codex::home(user_home).join("AGENTS.md")),
        // OpenCode reads the first of the two only.
        "opencode" => [opencode::config_dir(user_home).join("AGENTS.md"), claude].into_iter().find(|f| f.is_file()),
        _ => Some(claude),
    };
    let name = |path: &Path| match path.strip_prefix(user_home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    };
    let fallback = agent == "codex" && codex_reads_claude_md(&codex::home(user_home));
    let repo_limit = if agent == "codex" { codex_doc_bytes(&codex::home(user_home)).min(LOADED_BYTES) } else { LOADED_BYTES };
    let of_repo =
        repo.map(|folder| repo_files(agent, folder, user_home, fallback).into_iter().map(move |f| (f.to_string(), folder.join(f), repo_limit)));
    // https://github.com/anomalyco/opencode/blob/v2.7.0/packages/cli/src/server-process.ts
    let set = |key| std::env::var(key).is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let no_claude = agent == "opencode" && (set("OPENCODE_DISABLE_CLAUDE_CODE") || set("OPENCODE_DISABLE_CLAUDE_CODE_PROMPT"));
    let mut seen = vec![];
    global
        .map(|path| (name(&path), path, LOADED_BYTES))
        .into_iter()
        .chain(of_repo.into_iter().flatten())
        .filter(|(_, path, _)| !(no_claude && path.ends_with("CLAUDE.md")))
        .filter_map(|(name, path, limit)| {
            // A FIFO would block the read.
            fs::metadata(&path).ok().filter(|m| m.is_file() && m.len() <= limit)?;
            let real = fs::canonicalize(&path).ok()?;
            if seen.contains(&real) {
                return None;
            }
            seen.push(real);
            Some((name, fs::read_to_string(&path).ok()?))
        })
        .collect()
}

/// The files that a suggested line goes into: for each coding agent that has Monot, the one it reads in `folder`.
/// `other` is Some when Monot is installed in Codex or OpenCode, and says whether that one reads `CLAUDE.md` where no
/// `AGENTS.md` is.
fn instruction_files(folder: &Path, claude: bool, other: Option<bool>) -> Vec<PathBuf> {
    let agents = folder.join("AGENTS.md");
    let root = folder.join("CLAUDE.md");
    let dot = folder.join(".claude/CLAUDE.md");
    // Any of the three CLAUDE files hides AGENTS.md from Claude Code: https://code.claude.com/docs/en/memory#agents-md
    let hidden = folder.join("CLAUDE.local.md").exists();
    let Some(reads_claude_md) = other else {
        let lone = !hidden && !root.exists() && !dot.exists();
        return vec![if lone { agents } else { root }];
    };
    let own = [&root, &dot].into_iter().find(|f| f.exists());
    if own.is_some_and(|own| includes(own, &agents)) {
        return vec![agents];
    }
    let theirs = if !agents.exists() && root.exists() && reads_claude_md {
        &root
    } else {
        &agents
    };
    let mine = claude.then(|| own.unwrap_or(if hidden { &root } else { &agents }));
    let mut files: Vec<PathBuf> = mine
        .into_iter()
        .chain([theirs])
        .map(|f| fs::canonicalize(f).unwrap_or_else(|_| f.clone()))
        .collect();
    files.dedup();
    files
}

#[cfg(test)]
fn suggestions(cwd: &Path, home: &Path, action: Option<(&str, &str)>) -> Result<String, String> {
    suggestions_in(cwd, home, None, action)
}

/// Lists the waiting suggestion lines and then the rules of the repo around `cwd`, or applies or drops number `n`.
/// `user_home` is where `--apply` looks for the coding agents that have Monot.
pub fn suggestions_in(
    cwd: &Path,
    home: &Path,
    user_home: Option<&Path>,
    action: Option<(&str, &str)>,
) -> Result<String, String> {
    let repo = git::Repo::find(&cwd.to_string_lossy()).ok_or("no git repository here")?;
    let path = home
        .join("repos")
        .join(&repo.identity)
        .join("claude-md-suggestions.md");
    let seen = path.with_extension("listed");
    // Read before the wait for the lock: a list made during the wait gives the numbers other meanings.
    let listed_before = fs::read_to_string(&seen).ok();
    // A drop holds the lock from before its read of the rules, so it cannot delete one that changed after the check.
    let _lock = action
        .filter(|(flag, _)| *flag == "--drop")
        .map(|_| crate::extract::memory_lock(home))
        .transpose()
        .map_err(|e| format!("nothing was dropped: {e}"))?;
    let text = fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let entries: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].starts_with("- "))
        .collect();
    let scopes = index::scopes(home, Path::new(""), Some(&repo.identity), None);
    let mut ix = index::Index::open(home).map_err(|e| e.to_string())?;
    ix.sync(&scopes).map_err(|e| e.to_string())?;
    let memories = ix.all(&scopes).map_err(|e| e.to_string())?;
    let rules = index::repo_rules(home, memories, &format!("{}/", repo.identity), crate::now_ms() as i64);
    let listed: Vec<&str> = entries
        .iter()
        .map(|&i| line_of(lines[i]))
        .chain(rules.iter().map(|(_, c)| c.description.as_str()))
        .collect();
    // What each number stands for, saved with the list: a number must keep meaning the entry that the person saw.
    let keys: Vec<String> = entries
        .iter()
        .map(|&i| lines[i].to_string())
        .chain(rules.iter().map(|(m, c)| format!("{} {}", c.address, index::render(m))))
        .collect();
    let Some((flag, n)) = action else {
        if !keys.is_empty() || seen.exists() {
            crate::write_atomic(&seen, &serde_json::to_string(&keys).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        }
        if listed.is_empty() {
            return Ok(format!("No suggestions for {}.\n", repo.identity));
        }
        return Ok(listed
            .iter()
            .enumerate()
            .map(|(k, line)| format!("{}. {line}\n", k + 1))
            .collect());
    };
    let shown: Vec<String> = listed_before
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or("run monot suggestions first, then use a number from its list")?;
    let entry = n
        .parse::<usize>()
        .ok()
        .and_then(|n| shown.get(n.checked_sub(1)?))
        .ok_or_else(|| {
            format!("{n} is not a suggestion number; run monot suggestions to list them")
        })?;
    let k = keys.iter().position(|key| key == entry).ok_or_else(|| {
        format!("entry {n} is gone or changed since it was listed, so nothing was done; run monot suggestions again")
    })?;
    let line = listed[k];
    let waiting = entries.get(k).copied();
    let out = if flag == "--apply" {
        let claude = user_home.is_some_and(codex::installed_in_claude_code);
        let in_codex = user_home.map(codex::home).filter(|h| codex::installed_in_codex(h));
        let in_codex = in_codex.map(|h| codex_reads_claude_md(&h));
        // OpenCode always reads it, and a new AGENTS.md beside it would hide it from OpenCode.
        let other = user_home.is_some_and(opencode::installed).then_some(true).or(in_codex);
        // Every file is read before the first is written, so a file that cannot be read leaves all of them as they were.
        let docs = instruction_files(&repo.folder, claude, other)
            .into_iter()
            .map(|file| {
                let target = fs::canonicalize(&file).unwrap_or(file);
                let mut doc = match fs::read_to_string(&target) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                    read => read.map_err(|e| format!("cannot read {}: {e}", target.display()))?,
                };
                if !doc.is_empty() && !doc.ends_with('\n') {
                    doc.push('\n');
                }
                doc += &format!("- {line}\n");
                Ok((target, doc))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut added = String::new();
        for (target, doc) in docs {
            crate::write_atomic(&target, &doc).map_err(|e| e.to_string())?;
            added += &format!("Added to {}: {line}\n", target.display());
        }
        if in_codex == Some(false) && !repo.folder.join("AGENTS.md").exists() {
            added += "Codex does not read CLAUDE.md yet. To let it, add this line to its config.toml: project_doc_fallback_filenames = [\"CLAUDE.md\"]\n";
        }
        added
    } else {
        if waiting.is_none() {
            let address = &rules[k - entries.len()].1.address;
            crate::mcp::delete_fact(&home.join("repos").join(format!("{address}.md")))
                .map_err(|e| format!("cannot drop {address}: {e}"))?;
        }
        format!("Dropped: {line}\n")
    };
    let Some(at) = waiting else {
        return Ok(out);
    };
    let rest: String = lines
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != at)
        .map(|(_, l)| format!("{l}\n"))
        .collect();
    crate::write_atomic(&path, &rest).map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_coding_agent_reads_its_own_files_of_a_checkout() {
        let root = std::env::temp_dir().join(format!("monot-repo-files-{}", std::process::id()));
        let case = |name: &str, files: &[(&str, &str)]| {
            let folder = root.join(name);
            std::fs::create_dir_all(folder.join(".claude")).unwrap();
            for (file, text) in files {
                std::fs::write(folder.join(file), text).unwrap();
            }
            folder
        };
        let repo_files = |agent: &str, folder: &std::path::Path, fallback| super::repo_files(agent, folder, &root.join("home"), fallback);
        let claude = |folder: &std::path::Path| repo_files("claude-code", folder, false);
        assert_eq!(claude(&case("lone", &[("AGENTS.md", "")])), ["AGENTS.md"]);
        assert_eq!(claude(&case("both", &[("AGENTS.md", ""), ("CLAUDE.md", "")])), ["CLAUDE.md"]);
        assert_eq!(claude(&case("local", &[("AGENTS.md", ""), ("CLAUDE.local.md", "")])), ["CLAUDE.local.md"]);
        let included = case("included", &[("AGENTS.md", ""), (".claude/CLAUDE.md", "@../AGENTS.md"), ("CLAUDE.local.md", "")]);
        assert_eq!(claude(&included), [".claude/CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"]);
        let only = case("only", &[("CLAUDE.md", "")]);
        assert_eq!(repo_files("codex", &only, false), ["AGENTS.md"]);
        assert_eq!(repo_files("codex", &only, true), ["CLAUDE.md"]);
        assert_eq!(repo_files("codex", &included, true), ["AGENTS.md"]);
        assert_eq!(repo_files("opencode", &only, false), ["CLAUDE.md"]);
        assert_eq!(repo_files("opencode", &included, false), ["AGENTS.md"]);
        // Claude Code reads no AGENTS.md below a folder with a Claude file, but the user's own file does not count.
        case("above", &[("CLAUDE.local.md", "")]);
        assert!(claude(&case("above/child", &[("AGENTS.md", "")])).is_empty());
        case("home", &[(".claude/CLAUDE.md", "")]);
        assert_eq!(claude(&case("home/code", &[("AGENTS.md", "")])), ["AGENTS.md"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_local_claude_file_keeps_claude_from_agents_md() {
        let folder = std::env::temp_dir().join(format!("monot-local-claude-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("CLAUDE.local.md"), "").unwrap();
        let (claude, agents) = (folder.join("CLAUDE.md"), folder.join("AGENTS.md"));
        assert_eq!(super::instruction_files(&folder, true, None), std::slice::from_ref(&claude));
        assert_eq!(super::instruction_files(&folder, true, Some(false)), [claude, agents]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    use super::*;
    use crate::record;

    const ID: &str = "github.com/someone/app";
    const T0: u64 = 1_764_720_000;

    fn world(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("monot-cli-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let folder = tmp.join("app");
        fs::create_dir_all(folder.join(".git")).unwrap();
        fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        (tmp.clone(), tmp.join("home"), folder)
    }

    fn fact(description: &str, body: &str) -> String {
        index::render(&index::Memory {
            name: "deploy".into(),
            description: description.into(),
            kind: "decision".into(),
            scope: ID.into(),
            source: "s1 2026-12-01T00:00:00.000Z".into(),
            body: body.into(),
            ..Default::default()
        })
    }

    fn search(home: &Path, word: &str) -> Vec<String> {
        let scopes = index::scopes(home, Path::new("/nonexistent"), Some(ID), None);
        let mut ix = index::Index::open(home).unwrap();
        ix.sync(&scopes).unwrap();
        ix.search(&index::terms(word), &scopes, 5)
            .unwrap()
            .into_iter()
            .map(|c| c.body)
            .collect()
    }

    #[test]
    fn restore_lists_copies_newest_first_and_puts_one_back() {
        let (tmp, home, _) = world("restore");
        let dir = home.join("repos").join(ID);
        let path = dir.join("deploy.md");
        fs::create_dir_all(dir.join("replaced")).unwrap();
        fs::write(&path, fact("Deploy with gamma", "Use gamma.")).unwrap();
        fs::write(
            dir.join("replaced").join(copy_name("deploy", T0)),
            fact("Deploy with alpha", "Use alpha."),
        )
        .unwrap();
        fs::write(
            dir.join("replaced").join(copy_name("deploy", T0 + 60)),
            fact("Deploy with beta", "Use beta."),
        )
        .unwrap();
        fs::write(
            dir.join("replaced").join(copy_name("deploy-2", T0)),
            "other memory",
        )
        .unwrap();
        let user = tmp.join("user");
        let address = format!("{ID}/deploy");
        let list = restore(&address, None, &home, &user, T0 + 120).unwrap();
        assert_eq!(
            list,
            "1  2025-12-03T00:01:00Z  Deploy with beta\n2  2025-12-03T00:00:00Z  Deploy with alpha\n"
        );
        assert_eq!(search(&home, "gamma").len(), 1);

        let done = restore(&address, Some("2"), &home, &user, T0 + 120).unwrap();
        assert!(
            done.starts_with(&format!("Restored {address} from ")),
            "{done}"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            fact("Deploy with alpha", "Use alpha.")
        );
        let backup = dir.join("replaced").join(copy_name("deploy", T0 + 120));
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            fact("Deploy with gamma", "Use gamma.")
        );
        assert!(search(&home, "gamma").is_empty());
        assert_eq!(search(&home, "alpha"), ["Use alpha."]);

        restore(
            &address,
            Some("2025-12-03T00:02:00Z"),
            &home,
            &user,
            T0 + 120,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            fact("Deploy with gamma", "Use gamma.")
        );
        let second = dir.join("replaced/deploy.2025-12-03T000200Z-2.md");
        assert_eq!(
            fs::read_to_string(&second).unwrap(),
            fact("Deploy with alpha", "Use alpha.")
        );
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            fact("Deploy with gamma", "Use gamma.")
        );
        assert!(
            restore(&address, None, &home, &user, T0)
                .unwrap()
                .starts_with("1  2025-12-03T00:02:00Z-2  Deploy with alpha\n")
        );
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_restore_prints_the_copies_with_their_new_numbers() {
        let (tmp, home, _) = world("renumber");
        let dir = home.join("repos").join(ID);
        fs::create_dir_all(dir.join("replaced")).unwrap();
        fs::write(dir.join("deploy.md"), fact("Deploy with beta", "Use beta.")).unwrap();
        fs::write(dir.join("replaced").join(copy_name("deploy", T0)), fact("Deploy with alpha", "Use alpha.")).unwrap();
        let address = format!("{ID}/deploy");
        let done = restore(&address, Some("1"), &home, &tmp, T0 + 60).unwrap();
        let (first, rest) = done.split_once('\n').unwrap();
        assert!(first.starts_with(&format!("Restored {address} from ")), "{done}");
        assert_eq!(
            rest,
            "The copies have new numbers:\n1  2025-12-03T00:01:00Z  Deploy with beta\n2  2025-12-03T00:00:00Z  Deploy with alpha\n"
        );
        assert!(rest.ends_with(&restore(&address, None, &home, &tmp, T0 + 60).unwrap()), "the numbers that --to takes next");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn restore_of_a_missing_file_writes_no_backup() {
        let (tmp, home, _) = world("missing");
        let dir = home.join("repos").join(ID);
        fs::create_dir_all(dir.join("replaced")).unwrap();
        fs::write(dir.join("replaced").join(copy_name("deploy", T0)), "old").unwrap();
        let done = restore(&format!("{ID}/deploy"), Some("1"), &home, &tmp, T0 + 60).unwrap();
        assert!(!done.contains("before the restore"), "{done}");
        assert_eq!(fs::read_to_string(dir.join("deploy.md")).unwrap(), "old");
        assert_eq!(fs::read_dir(dir.join("replaced")).unwrap().count(), 1);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn restore_refuses_what_has_no_copies() {
        let (tmp, home, _) = world("refuse");
        let user = tmp.join("user");
        let r = |a: &str, to: Option<&str>| restore(a, to, &home, &user, T0);
        assert!(
            r("builtin/-Users-me-app/x", None)
                .unwrap_err()
                .contains("Claude Code memory file")
        );
        assert!(
            r(&format!("{ID}/handoffs/feat--x"), None)
                .unwrap_err()
                .contains("handoff record")
        );
        assert!(
            r("../x", None)
                .unwrap_err()
                .contains("not a memory address")
        );
        assert_eq!(
            r("global/x", None).unwrap(),
            "global/x has no replaced copies.\n"
        );
        for to in ["0", "1", "2025-12-03T00:00:00Z", "x"] {
            assert!(
                r("global/x", Some(to))
                    .unwrap_err()
                    .contains("no replaced copy"),
                "{to}"
            );
        }
        assert!(!home.join("global").exists());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_number_means_the_entry_that_the_list_showed() {
        let (tmp, home, folder) = world("suggest-seen");
        let repo = home.join("repos").join(ID);
        fs::create_dir_all(&repo).unwrap();
        let rule = |stem: &str, text: &str, day: u8| {
            fs::write(repo.join(format!("{stem}.md")), format!("---\nname: {stem}\ndescription: {text}\nmetadata:\n  type: preference\nsource: s1 2026-12-{day:02}T00:00:00.000Z\n---\n\n{text}\n")).unwrap();
        };
        rule("tabs", "Use tabs", 1);
        rule("pnpm", "Use pnpm", 2);
        let s = |action| suggestions(&folder.join("src"), &home, action);
        assert!(s(Some(("--drop", "1"))).unwrap_err().contains("run monot suggestions"), "nothing was listed yet");
        assert_eq!(s(None).unwrap(), "1. Use pnpm\n2. Use tabs\n");

        rule("newer", "Use spaces", 3);
        rule("tabs", "Use tabs in Go", 1);
        for bad in [("--drop", "2"), ("--apply", "2")] {
            assert!(s(Some(bad)).unwrap_err().contains("gone or changed"), "{bad:?}");
        }
        assert!(repo.join("tabs.md").exists() && !folder.join("AGENTS.md").exists());
        assert_eq!(s(Some(("--drop", "1"))).unwrap(), "Dropped: Use pnpm\n");
        assert!(!repo.join("pnpm.md").exists() && repo.join("newer.md").exists());

        assert_eq!(s(None).unwrap(), "1. Use spaces\n2. Use tabs in Go\n");
        let file = repo.join("newer.md");
        fs::write(&file, format!("{}And never tabs.\n", fs::read_to_string(&file).unwrap())).unwrap();
        assert!(s(Some(("--drop", "1"))).unwrap_err().contains("gone or changed"), "only the body changed");
        assert!(file.exists());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn suggestions_list_apply_and_drop() {
        let (tmp, home, folder) = world("suggest");
        let file = home.join("repos").join(ID).join("claude-md-suggestions.md");
        let s = |action| suggestions(&folder.join("src"), &home, action);
        assert_eq!(s(None).unwrap(), format!("No suggestions for {ID}.\n"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "- Run make lint (before a push) (s1, 2026-12-01)\n- Use tabs (s2, 2026-12-02)\n- Keep docs short (s3, 2026-12-02)\n").unwrap();
        assert_eq!(
            s(None).unwrap(),
            "1. Run make lint (before a push)\n2. Use tabs\n3. Keep docs short\n"
        );
        for bad in ["0", "4", "x"] {
            assert!(
                s(Some(("--apply", bad)))
                    .unwrap_err()
                    .contains("not a suggestion number"),
                "{bad}"
            );
        }
        assert!(!folder.join("AGENTS.md").exists() && !folder.join("CLAUDE.md").exists());

        assert!(
            s(Some(("--apply", "1")))
                .unwrap()
                .ends_with(": Run make lint (before a push)\n")
        );
        assert_eq!(
            fs::read_to_string(folder.join("AGENTS.md")).unwrap(),
            "- Run make lint (before a push)\n"
        );
        assert!(!folder.join("CLAUDE.md").exists(), "a repo with no instruction file gets AGENTS.md");
        assert!(s(Some(("--drop", "1"))).unwrap_err().contains("gone or changed"), "the listed entry 1 has left");
        assert_eq!(s(Some(("--drop", "2"))).unwrap(), "Dropped: Use tabs\n");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "- Keep docs short (s3, 2026-12-02)\n"
        );

        fs::write(folder.join("AGENTS.md"), "# Rules").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", folder.join("CLAUDE.md")).unwrap();
        s(Some(("--apply", "3"))).unwrap();
        assert!(
            fs::symlink_metadata(folder.join("CLAUDE.md"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(folder.join("AGENTS.md")).unwrap(),
            "# Rules\n- Keep docs short\n"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "");
        assert!(
            suggestions(&tmp, &home, None)
                .unwrap_err()
                .contains("no git repository")
        );
        fs::remove_dir_all(tmp).unwrap();
    }

    /// Applies the suggestion `Use tabs` in a folder where each of `files` holds `# Rules`.
    fn apply_with(name: &str, files: &[&str]) -> (PathBuf, PathBuf, String) {
        let (tmp, home, folder) = world(name);
        let dir = home.join("repos").join(ID);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("claude-md-suggestions.md"),
            "- Use tabs (s1, 2026-12-01)\n",
        )
        .unwrap();
        fs::create_dir_all(folder.join(".claude")).unwrap();
        for f in files {
            fs::write(folder.join(f), "# Rules").unwrap();
        }
        suggestions(&folder, &home, None).unwrap();
        let out = suggestions(&folder, &home, Some(("--apply", "1"))).unwrap();
        (tmp, folder, out)
    }

    #[test]
    fn a_suggestion_goes_to_agents_md_when_there_is_no_claude_md() {
        let (tmp, folder, out) = apply_with("agents-only", &["AGENTS.md"]);
        assert!(!folder.join("CLAUDE.md").exists(), "{out}");
        assert_eq!(
            fs::read_to_string(folder.join("AGENTS.md")).unwrap(),
            "# Rules\n- Use tabs\n"
        );
        assert!(out.ends_with("/AGENTS.md: Use tabs\n"), "{out}");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_suggestion_goes_to_claude_md_when_agents_md_is_not_read() {
        for (name, other, want) in [
            ("agents-dot-claude", ".claude/CLAUDE.md", "- Use tabs\n"),
            ("agents-and-claude", "CLAUDE.md", "# Rules\n- Use tabs\n"),
        ] {
            let (tmp, folder, out) = apply_with(name, &["AGENTS.md", other]);
            let read = |f| fs::read_to_string(folder.join(f)).unwrap();
            assert_eq!(read("CLAUDE.md"), want, "{name}");
            assert_eq!(read("AGENTS.md"), "# Rules", "{name}");
            assert!(out.ends_with("/CLAUDE.md: Use tabs\n"), "{out}");
            fs::remove_dir_all(tmp).unwrap();
        }
    }

    #[test]
    fn a_suggestion_never_replaces_a_file_that_cannot_be_read() {
        let (tmp, home, folder) = world("agents-not-utf8");
        let agents = folder.join("AGENTS.md");
        let list = home.join("repos").join(ID).join("claude-md-suggestions.md");
        fs::create_dir_all(list.parent().unwrap()).unwrap();
        fs::write(&list, "- Use tabs (s1, 2026-12-01)\n").unwrap();
        fs::write(&agents, b"# Caf\xe9 rules\n").unwrap();
        suggestions(&folder, &home, None).unwrap();
        let out = suggestions(&folder, &home, Some(("--apply", "1")));
        assert_eq!(fs::read(&agents).unwrap(), b"# Caf\xe9 rules\n", "{out:?}");
        let error = out.unwrap_err();
        assert!(
            error.contains("/AGENTS.md: ") && error.contains("UTF-8"),
            "{error}"
        );
        assert!(!folder.join("CLAUDE.md").exists());
        assert_eq!(suggestions(&folder, &home, None).unwrap(), "1. Use tabs\n");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn suggestions_lists_waiting_lines_then_the_repos_rules_and_applies_or_drops_either() {
        let (tmp, home, folder) = world("suggest-rules");
        let repo = home.join("repos").join(ID);
        let rule = |stem: &str, text: &str, day: u8, by: &str| {
            let file = repo.join(format!("{stem}.md"));
            fs::write(
                &file,
                format!("---\nname: {stem}\ndescription: {text}\nmetadata:\n  type: preference\nsource: s1 2026-12-{day:02}T00:00:00.000Z\n{by}---\n\n{text}\n"),
            )
            .unwrap();
            file
        };
        fs::create_dir_all(repo.join("replaced")).unwrap();
        let list = repo.join("claude-md-suggestions.md");
        fs::write(&list, "- Keep docs short (s3, 2026-12-02)\n").unwrap();
        let brief = rule("from-a-brief", "Use spaces", 9, "by: brief\n");
        let typed = rule("typed", "Use pnpm", 1, "by: you\n");
        let old = rule("old", "Never import payments", 5, "");
        let copy = repo.join("replaced/typed.2026-12-01T000000Z.md");
        fs::write(&copy, "older").unwrap();
        let s = |action| suggestions(&folder.join("src"), &home, action);
        assert_eq!(s(None).unwrap(), "1. Keep docs short\n2. Use pnpm\n3. Never import payments\n4. Use spaces\n");

        assert!(s(Some(("--apply", "3"))).unwrap().ends_with("/AGENTS.md: Never import payments\n"));
        assert_eq!(fs::read_to_string(folder.join("AGENTS.md")).unwrap(), "- Never import payments\n");
        assert!(old.exists(), "a stored rule stays stored");

        assert_eq!(s(Some(("--drop", "2"))).unwrap(), "Dropped: Use pnpm\n");
        assert!(!typed.exists() && !copy.exists(), "as forget removes it");
        assert_eq!(s(Some(("--apply", "1"))).unwrap().split(": ").nth(1), Some("Keep docs short\n"));
        assert_eq!(fs::read_to_string(&list).unwrap(), "");
        assert_eq!(s(None).unwrap(), "1. Never import payments\n2. Use spaces\n");
        assert!(brief.exists());
        assert!(s(Some(("--drop", "3"))).unwrap_err().contains("not a suggestion number"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_copy_name_is_the_stem_and_the_utc_second() {
        assert_eq!(copy_name("deploy", T0), "deploy.2025-12-03T000000Z.md");
        assert_eq!(record::iso(T0), "2025-12-03T00:00:00Z");
    }
}

use crate::mcp::{Kind, copy_name, file_of, replaced_copies};
use crate::{git, index};
use std::fs;
use std::path::{Path, PathBuf};

pub const RESTORE_HELP: &str = "\
Usage: monot restore <address>
       monot restore <address> --to <time or number>

The first form lists the replaced copies of a memory, newest first: the old texts that
extraction kept in replaced/ each time it rewrote the memory.
The second form puts one copy back, chosen by its number or its time in that list. The
current text first goes to replaced/ too, so a restore can be undone the same way.
<address> is the memory's address, as a recalled line shows it.
";

pub const SUGGESTIONS_HELP: &str = "\
Usage: monot suggestions
       monot suggestions --apply <n>
       monot suggestions --drop <n>

The first form lists, numbered, the lines that extraction suggests for the CLAUDE.md of
the repo in the working directory.
--apply adds suggestion n to CLAUDE.md at the root of the folder, creates the file when it
is missing, and removes the suggestion. --drop removes suggestion n and adds nothing.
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
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut copies = replaced_copies(&path, &stem);
    copies.sort_by(|a, b| stamp(b, &stem).cmp(stamp(a, &stem)));
    let Some(to) = to else {
        if copies.is_empty() {
            return Ok(format!("{address} has no replaced copies.\n"));
        }
        return Ok(copies
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let description =
                    index::parse(&fs::read_to_string(c).unwrap_or_default()).description;
                format!("{}  {}  {description}\n", i + 1, shown(stamp(c, &stem)))
            })
            .collect());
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
                "no replaced copy of {address} is {to}; run monot restore {address} to list them"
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
    Ok(format!(
        "Restored {address} from {}.{saved}\n",
        chosen.display()
    ))
}

fn free_copy(path: &Path, stem: &str, secs: u64) -> PathBuf {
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

/// A suggestion line is `- <line> (<session id>, <date>)`; only `<line>` goes into CLAUDE.md.
fn line_of(entry: &str) -> &str {
    let line = entry.strip_prefix("- ").unwrap_or(entry);
    line.rsplit_once(" (")
        .filter(|(_, tail)| tail.ends_with(')'))
        .map_or(line, |(l, _)| l)
}

/// Lists the suggestions of the repo around `cwd`, or applies or drops suggestion `n` (`--apply` or `--drop`).
pub fn suggestions(
    cwd: &Path,
    home: &Path,
    action: Option<(&str, &str)>,
) -> Result<String, String> {
    let repo = git::Repo::find(&cwd.to_string_lossy()).ok_or("no git repository here")?;
    let path = home
        .join("repos")
        .join(&repo.identity)
        .join("claude-md-suggestions.md");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let entries: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].starts_with("- "))
        .collect();
    let Some((flag, n)) = action else {
        if entries.is_empty() {
            return Ok(format!("No suggestions for {}.\n", repo.identity));
        }
        return Ok(entries
            .iter()
            .enumerate()
            .map(|(k, &i)| format!("{}. {}\n", k + 1, line_of(lines[i])))
            .collect());
    };
    let at = n
        .parse::<usize>()
        .ok()
        .and_then(|n| entries.get(n.checked_sub(1)?))
        .copied()
        .ok_or_else(|| {
            format!("{n} is not a suggestion number; run monot suggestions to list them")
        })?;
    let line = line_of(lines[at]);
    let out = if flag == "--apply" {
        let claude_md = repo.folder.join("CLAUDE.md");
        let target = fs::canonicalize(&claude_md).unwrap_or(claude_md);
        let mut doc = fs::read_to_string(&target).unwrap_or_default();
        if !doc.is_empty() && !doc.ends_with('\n') {
            doc.push('\n');
        }
        doc += &format!("- {line}\n");
        crate::write_atomic(&target, &doc).map_err(|e| e.to_string())?;
        format!("Added to {}: {line}\n", target.display())
    } else {
        format!("Dropped: {line}\n")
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
        assert!(!folder.join("CLAUDE.md").exists());

        assert!(
            s(Some(("--apply", "1")))
                .unwrap()
                .ends_with(": Run make lint (before a push)\n")
        );
        assert_eq!(
            fs::read_to_string(folder.join("CLAUDE.md")).unwrap(),
            "- Run make lint (before a push)\n"
        );
        assert_eq!(s(Some(("--drop", "1"))).unwrap(), "Dropped: Use tabs\n");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "- Keep docs short (s3, 2026-12-02)\n"
        );

        fs::write(folder.join("AGENTS.md"), "# Rules").unwrap();
        fs::remove_file(folder.join("CLAUDE.md")).unwrap();
        std::os::unix::fs::symlink("AGENTS.md", folder.join("CLAUDE.md")).unwrap();
        s(Some(("--apply", "1"))).unwrap();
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

    #[test]
    fn a_copy_name_is_the_stem_and_the_utc_second() {
        assert_eq!(copy_name("deploy", T0), "deploy.2025-12-03T000000Z.md");
        assert_eq!(record::iso(T0), "2025-12-03T00:00:00Z");
    }
}

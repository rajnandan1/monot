use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

/// The worktree around a hook's `cwd` (ticket 10).
pub struct Repo {
    /// The worktree root: the directory that holds `.git`.
    pub folder: PathBuf,
    common: PathBuf,
    pub identity: String,
}

/// The same rename can appear under several later branch names in this clone.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Rename {
    pub source: String,
    common: PathBuf,
    event: String,
}

pub const TRUNK: [&str; 2] = ["main", "master"];
/// Older versions could store this reftable placeholder as a branch in a session or handoff.
pub const REFTABLE_STUB: &str = ".invalid";

/// The pull requests that the trunk of a repo holds, by number, each with the time of its first such commit in seconds.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Merges {
    /// The trunk commit of the last read.
    trunk: String,
    /// From a subject that starts with `Merge pull request #N from OWNER/`: on a first parent with any owner, inside a
    /// merged branch with the owner of the repo only, because such a branch can hold the merges of another repo.
    pub merged: BTreeMap<u64, i64>,
    /// From a first-parent subject that ends with `(#N)`, a squash merge. People write issue numbers there too.
    pub squashed: BTreeMap<u64, i64>,
    /// `OWNER/BRANCH` and `BRANCH` of the subjects that count for `merged`, so that a memory that names one does not
    /// seem to name another repo.
    pub branches: BTreeSet<String>,
}

impl Merges {
    pub fn is_empty(&self) -> bool {
        self.merged.is_empty() && self.squashed.is_empty()
    }

    /// `owner` is the only owner whose merge counts, or None on a first parent, where all of it counts.
    fn add(&mut self, subject: &str, at: i64, owner: Option<&str>) {
        let number = |text: &str| text.parse::<u64>().ok();
        let merge = subject.strip_prefix("Merge pull request #").and_then(|rest| rest.split_once(" from "));
        let found = match merge.and_then(|(n, from)| Some((number(n)?, from))) {
            Some((n, from)) => {
                let (from_owner, branch) = from.split_once('/').unwrap_or((from, ""));
                let counts = owner.is_none_or(|own| from_owner.eq_ignore_ascii_case(own));
                if counts && !branch.is_empty() {
                    self.branches.extend([from, branch].map(String::from));
                }
                counts.then_some((&mut self.merged, n))
            }
            None => subject
                .strip_suffix(')')
                .filter(|_| owner.is_none())
                .and_then(|rest| rest.rsplit_once("(#"))
                .and_then(|(_, n)| number(n))
                .map(|n| (&mut self.squashed, n)),
        };
        if let Some((list, n)) = found {
            let first = list.entry(n).or_insert(at);
            *first = (*first).min(at);
        }
    }
}

impl Repo {
    pub fn find(cwd: &str) -> Option<Repo> {
        let mut dir = Path::new(cwd);
        loop {
            let dotgit = dir.join(".git");
            if dotgit.is_dir() {
                return Repo::open(dir, dotgit);
            }
            if dotgit.is_file() {
                let text = fs::read_to_string(&dotgit).ok()?;
                let gitdir = dir.join(text.trim().strip_prefix("gitdir:")?.trim());
                let common = match fs::read_to_string(gitdir.join("commondir")) {
                    Ok(rel) => gitdir.join(rel.trim()),
                    Err(_) => gitdir,
                };
                return Repo::open(dir, common);
            }
            dir = dir.parent()?;
        }
    }

    fn open(folder: &Path, common: PathBuf) -> Option<Repo> {
        let common = clean(&common);
        let identity = match origin(&common) {
            Some(url) => normalize(&url),
            None => format!("local{}", common.parent()?.display()),
        };
        let safe = !identity.is_empty()
            && Path::new(&identity)
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
        safe.then(|| Repo {
            folder: folder.to_path_buf(),
            common,
            identity,
        })
    }

    /// Ask Git in this worktree. A reftable HEAD file names a placeholder even when detached.
    pub fn branch(&self) -> crate::Result<Option<String>> {
        let out = self.read_ref(&["symbolic-ref", "-q", "HEAD"])?;
        match out.status.code() {
            Some(0) => {
                // --short can add "heads/" when a tag has the same name.
                let name = std::str::from_utf8(&out.stdout)?
                    .trim_end_matches('\n')
                    .strip_prefix("refs/heads/")
                    .filter(|name| !name.is_empty() && *name != REFTABLE_STUB)
                    .ok_or("HEAD does not name a local branch")?;
                Ok(Some(name.to_string()))
            }
            Some(1) => Ok(None), // Detached HEAD.
            _ => Err("git symbolic-ref failed".into()),
        }
    }

    /// The main checkout, the directory that holds the common `.git`: Claude Code keys its memory on it (ticket 11).
    pub fn main_checkout(&self) -> Option<PathBuf> {
        self.common.parent().map(Path::to_path_buf)
    }

    /// Enumerate the exact name, even on Git without show-ref --exists. Unlike
    /// --verify, for-each-ref accepts dangling refs and warns about broken ones.
    fn has_branch(&self, name: &str) -> crate::Result<bool> {
        let reference = format!("refs/heads/{name}");
        let out = self.read_ref(&["for-each-ref", "--format=%(refname)", &reference])?;
        if !out.status.success() {
            return Err("git for-each-ref failed to read local branches".into());
        }
        if std::str::from_utf8(&out.stdout)?.lines().any(|r| r == reference) {
            return Ok(true);
        }
        // Git skips a broken ref with a warning and exit code zero. Trace output
        // on the same stream is harmless, even when the old name is absent.
        if out.stderr.split(|&b| b == b'\n').any(|line| line.starts_with(b"warning:") || line.starts_with(b"error:")) {
            return Err("git for-each-ref failed to read local branches".into());
        }
        Ok(false)
    }

    fn reflog(&self, reference: &str, filters: &[&str]) -> crate::Result<String> {
        let mut args = vec!["reflog", "show", "--no-show-signature", "--format=%gs", "--basic-regexp"];
        args.extend_from_slice(filters);
        args.push(reference);
        let out = self.read_ref(&args)?;
        if !out.status.success() {
            return Err("git reflog show failed".into());
        }
        Ok(String::from_utf8(out.stdout)?)
    }

    /// The worktree must have left the old name by rename, not checkout. The
    /// destination's own reflog starts over if the branch was deleted and recreated.
    pub fn renamed(&self, old: &str, new: &str) -> crate::Result<Option<Rename>> {
        // A case-insensitive checkout can retain the spelling of a shared prefix
        // in the branch list even though HEAD and both reflogs use the new name.
        if self.has_branch(old)? && (!old.eq_ignore_ascii_case(new) || self.has_branch(new)?) {
            return Ok(None);
        }
        // Git forbids the other basic regexp metacharacters in branch names.
        let name = old.replace('.', r"\.");
        let last = self.reflog("HEAD", &[
            "-1", &format!("--grep-reflog=^Branch: renamed refs/heads/{name} to "),
            &format!("--grep-reflog=^checkout: moving from {name} to "),
        ])?;
        if !last.starts_with("Branch: renamed refs/heads/") {
            return Ok(None);
        }
        Ok(self.renames(new)?.into_iter().find(|r| r.source == old)
            .filter(|r| r.event.split_once("} ").is_some_and(|(_, msg)| msg == last.trim_end())))
    }

    pub fn owns(&self, rename: &Rename) -> bool {
        rename.common == self.common.canonicalize().unwrap_or_else(|_| self.common.clone())
    }

    /// Follow only consecutive renames. The commit and reflog time distinguish
    /// a later task that reuses the same pair of names.
    pub fn renames(&self, new: &str) -> crate::Result<Vec<Rename>> {
        let moves = self.reflog(&format!("refs/heads/{new}"), &[
            "--grep-reflog=^Branch: renamed refs/heads/", "--date=raw", "--format=%H %gD %gs",
        ])?;
        let mut history = vec![];
        let common = self.common.canonicalize().unwrap_or_else(|_| self.common.clone());
        let mut branch = new;
        for line in moves.lines() {
            let Some((commit, rest)) = line.split_once(' ') else { break };
            let Some((_, entry)) = rest.split_once("@{") else { break };
            let Some((_, names)) = entry.split_once("} Branch: renamed refs/heads/") else { break };
            let Some((from, to)) = names.split_once(" to refs/heads/") else { break };
            if to != branch {
                break;
            }
            history.push(Rename {
                source: from.to_string(),
                common: common.clone(),
                event: format!("{commit} {entry}"),
            });
            branch = from;
        }
        Ok(history)
    }

    fn local_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(&self.folder)
            .env("GIT_NO_LAZY_FETCH", "1")
            // Older Git can ignore GIT_NO_LAZY_FETCH. Disallow every transport.
            .env("GIT_ALLOW_PROTOCOL", "");
        cmd
    }

    fn read_ref(&self, args: &[&str]) -> std::io::Result<std::process::Output> {
        self.local_command()
            .env("GIT_DIR", ".git")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("LC_ALL", "C")
            .args(args)
            .output()
    }

    /// The address of the `origin` remote, as the config holds it.
    pub fn origin(&self) -> Option<String> {
        origin(&self.common)
    }

    /// The clone has an `upstream` remote, or its config file does not show every remote.
    pub fn may_be_fork(&self) -> bool {
        let config = fs::read_to_string(self.common.join("config")).unwrap_or_default().to_lowercase();
        let config: String = config.split_whitespace().collect();
        !config.contains("[remote\"origin\"]")
            || ["[remote\"upstream\"]", "[remote.upstream]", "[include"].iter().any(|s| config.contains(s))
    }

    pub fn head(&self, branch: &str) -> Option<String> {
        self.git_local(&["rev-parse", &format!("refs/heads/{branch}")])
    }

    /// The candidates that name a commit of this repo, by one `git cat-file --batch-check` call (issue 10).
    /// Keeps them all when Git fails, as before the check.
    pub fn commits(&self, candidates: Vec<String>) -> Vec<String> {
        use std::io::Write;
        use std::process::Stdio;
        if candidates.is_empty() {
            return candidates;
        }
        let input: String = candidates.iter().map(|c| format!("{c}^{{commit}}\n")).collect();
        let out = self.local_command()
            .args(["cat-file", "--batch-check=%(objecttype)"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .and_then(|mut child| {
                child.stdin.take().unwrap().write_all(input.as_bytes())?;
                child.wait_with_output()
            });
        let Some(text) = out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        else {
            return candidates;
        };
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() != candidates.len() {
            return candidates;
        }
        candidates.into_iter().zip(lines).filter(|(_, l)| *l == "commit").map(|(c, _)| c).collect()
    }

    fn git_local(&self, args: &[&str]) -> Option<String> {
        self.local_command()
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    /// The trunk commit, the remote-tracking one first because the local one can be behind.
    pub fn trunk(&self) -> Option<String> {
        ["refs/remotes/origin", "refs/heads"]
            .into_iter()
            .flat_map(|at| TRUNK.map(|name| format!("{at}/{name}^{{commit}}")))
            .find_map(|name| self.git_local(&["rev-parse", "--verify", "--quiet", &name]))
            .map(|commit| commit.trim().to_string())
    }

    /// A remote names another repo than `origin` does, so this clone may be a fork: its parent can have any name.
    pub fn has_other_repo(&self) -> bool {
        let remotes = self.git_local(&["config", "--get-regexp", r"^remote\..*\.url$"]).unwrap_or_default();
        remotes.lines().filter_map(|line| line.split_once(' ')).any(|(_, url)| normalize(url) != self.identity)
    }

    /// Reads the merges of the trunk again when its tip moved, from local refs only, and never fetches. False when there
    /// is nothing new to store. It runs Git, so only a background job calls it.
    // ken: reads the whole trunk on each move, so no entry can outlive a rewrite; a very large history costs more each
    // time, and then only the new commits of the trunk's first parents would be read.
    pub fn read_merges(&self, merges: &mut Merges) -> bool {
        let Some(tip) = self.trunk().filter(|tip| *tip != merges.trunk) else {
            return false;
        };
        // A `grep.patternType` of the user's must not change what `^` means.
        let log = |which| self.git_local(&["log", which, "--basic-regexp", "--no-show-signature", "--format=%ct %s", &tip]);
        let (Some(first), Some(all)) = (log("--first-parent"), log("--grep=^Merge pull request #")) else {
            return false;
        };
        *merges = Merges::default();
        let owner = self.identity.rsplit('/').nth(1).unwrap_or("");
        for (log, only) in [(first, None), (all, Some(owner))] {
            for (at, subject) in log.lines().filter_map(|line| line.split_once(' ')) {
                if let Ok(at) = at.parse() {
                    merges.add(subject, at, only);
                }
            }
        }
        merges.trunk = tip;
        true
    }

    /// Whether the current task branch's work is already on local or origin trunk.
    /// Fail open when Git cannot establish both that the branch has work and that it was integrated.
    pub fn merged_task(&self, branch: &str) -> bool {
        if !is_task(branch) {
            return false;
        }
        let branch_ref = format!("refs/heads/{branch}");
        let run = |args: &[&str]| self.git_local(args);
        let has_work = run(&["reflog", "show", "--format=%gs", &branch_ref]).is_some_and(|log| {
            log.lines()
                .any(|line| line.starts_with("commit") || line.starts_with("cherry-pick"))
        });
        has_work
            && TRUNK
                .into_iter()
                .flat_map(|name| {
                    [
                        format!("refs/heads/{name}"),
                        format!("refs/remotes/origin/{name}"),
                    ]
                })
                .filter(|trunk| run(&["rev-parse", "--verify", trunk]).is_some())
                .any(|trunk| {
                    // A partial clone can lack blobs for patch IDs but still have
                    // both final trees. A clean merge that changes nothing is proof.
                    run(&["cherry", &trunk, &branch_ref])
                        .is_some_and(|lines| !lines.lines().any(|line| line.starts_with('+')))
                        || run(&["merge-tree", "--write-tree", &trunk, &branch_ref])
                            .zip(run(&["rev-parse", &format!("{trunk}^{{tree}}")]))
                            .is_some_and(|(merged, trunk_tree)| merged.trim() == trunk_tree.trim())
                })
    }
}

pub fn is_task(branch: &str) -> bool {
    !branch.is_empty() && !TRUNK.contains(&branch)
}

/// The repo owner (issue 14): the repo identity without its last part, such as `github.com/acme`. A repo with no
/// remote has none.
pub fn owner(identity: &str) -> Option<&str> {
    if identity.starts_with("local/") {
        return None;
    }
    identity.rsplit_once('/').map(|(owner, _)| owner)
}

/// The files `git` tracks in the folder, or an empty list when `git` fails.
pub fn tracked(folder: &Path) -> Vec<String> {
    let out = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(folder)
        .output();
    out.ok().filter(|o| o.status.success()).map_or(vec![], |o| {
        String::from_utf8_lossy(&o.stdout)
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    })
}

fn origin(common: &Path) -> Option<String> {
    let config = fs::read_to_string(common.join("config")).ok();
    let parsed = config.as_deref().and_then(|c| {
        let section = c.split_once("[remote \"origin\"]")?.1;
        let section = section.split('[').next()?;
        section.lines().find_map(|l| {
            let (key, value) = l.split_once('=')?;
            (key.trim() == "url").then(|| value.trim().to_string())
        })
    });
    // Only these can name a remote that the lines above miss. A start of git takes some ms, and an import offer comes here
    // for each folder of the user's old sessions.
    let unsure = config.is_none_or(|c| ["remote", "include", "worktreeconfig"].iter().any(|w| c.to_lowercase().contains(w)));
    parsed.or_else(|| {
        if !unsure {
            return None;
        }
        let out = std::process::Command::new("git")
            .args(["remote", "get-url", "origin"])
            .current_dir(common)
            .output()
            .ok()?;
        let url = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !url.trim().is_empty()).then(|| url.trim().to_string())
    })
}

/// `git@github.com:Owner/Repo.git` and `https://github.com/owner/repo` both give `github.com/owner/repo`.
pub fn normalize(url: &str) -> String {
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w+.-]+://").unwrap());
    static USER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^@/]+@").unwrap());
    static PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([^/:]+):(\d+/)?").unwrap());
    static TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\.git)?/*$").unwrap());
    let u = SCHEME.replace(url, "");
    let u = USER.replace(&u, "");
    let u = PORT.replace(&u, "$1/");
    TAIL.replace(&u, "").to_lowercase()
}

pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn merged_fixture(name: &str) -> PathBuf {
        let tmp = std::env::temp_dir().join(format!("monot-merged-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        git(&tmp, &["init", "-q", "-b", "main"]);
        git(&tmp, &["config", "user.name", "Test"]);
        git(&tmp, &["config", "user.email", "test@example.invalid"]);
        fs::write(tmp.join("base"), "base").unwrap();
        git(&tmp, &["add", "."]);
        git(&tmp, &["commit", "-qm", "base"]);
        tmp
    }

    #[test]
    fn identity_forms() {
        for url in [
            "git@github.com:someone/app.git",
            "https://github.com/someone/app",
            "ssh://git@github.com:22/someone/app/",
        ] {
            assert_eq!(normalize(url), "github.com/someone/app");
        }
    }

    #[test]
    fn origin_forms() {
        let tmp = std::env::temp_dir().join(format!("monot-origin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        git(&tmp, &["init", "-q", "-b", "main"]);
        let config = tmp.join(".git/config");
        let base = fs::read_to_string(&config).unwrap();
        let identity = |added: &str| {
            fs::write(&config, format!("{base}{added}")).unwrap();
            Repo::find(tmp.to_str().unwrap()).unwrap().identity
        };
        // A host that no `insteadOf` in the Git settings of a developer can rewrite.
        let url = "https://git.example.invalid/someone/app.git";
        fs::write(tmp.join(".git/more"), format!("[remote \"origin\"]\n\turl = {url}\n")).unwrap();
        for added in [
            format!("[remote \"origin\"]\n\turl = {url}\n"),
            format!("[Remote \"origin\"]\n\tURL = {url}\n"),
            format!("[remote.origin]\n\turl = {url}\n"),
            "[include]\n\tpath = more\n".to_string(),
        ] {
            assert_eq!(identity(&added), "git.example.invalid/someone/app", "{added}");
        }
        assert_eq!(identity(""), format!("local{}", tmp.display()));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn repo_owners() {
        assert_eq!(owner("github.com/acme/web"), Some("github.com/acme"));
        assert_eq!(owner("gitlab.com/acme/ui/web"), Some("gitlab.com/acme/ui"));
        assert_eq!(owner("local/Users/me/loose/one"), None);
        assert_eq!(owner("web"), None);
    }

    #[test]
    fn tracked_lists_the_folders_files_and_is_empty_when_git_fails() {
        let tmp = std::env::temp_dir().join(format!("monot-tracked-{}", std::process::id()));
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/é b.py"), "").unwrap();
        fs::write(tmp.join("untracked.py"), "").unwrap();
        assert!(tracked(&tmp).is_empty(), "not a repo");
        for args in [&["init", "-q"][..], &["add", "src"]] {
            assert!(std::process::Command::new("git").args(args).current_dir(&tmp).status().unwrap().success());
        }
        assert_eq!(tracked(&tmp), ["src/é b.py"]);
        assert!(tracked(&tmp.join("gone")).is_empty());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn worktree_and_refs() {
        let main = merged_fixture("refs").canonicalize().unwrap();
        let wt = main.join("wt");
        git(&main, &["remote", "add", "origin", "git@github.com:Someone/App.git"]);
        git(&main, &["branch", "old"]);
        git(&main, &["pack-refs", "--all"]);
        git(&main, &["worktree", "add", "-q", "-b", "feat/one", "wt"]);

        let repo = Repo::find(wt.join("src/deep").to_str().unwrap()).unwrap();
        assert_eq!(repo.folder, wt);
        assert_eq!(repo.identity, "github.com/someone/app");
        assert_eq!(repo.branch().unwrap().as_deref(), Some("feat/one"));
        assert_eq!(repo.main_checkout().as_deref(), Some(main.as_path()));
        assert!(repo.has_branch("feat/one").unwrap());
        assert!(repo.has_branch("old").unwrap());
        assert!(!repo.has_branch("gone").unwrap());

        fs::write(main.join(".git/config"), "[bad").unwrap();
        assert!(repo.branch().is_err());
        assert!(repo.has_branch("old").is_err());

        fs::write(main.join(".git/config"), "[core]\n").unwrap();
        let local = Repo::find(main.to_str().unwrap()).unwrap();
        assert_eq!(local.identity, format!("local{}", main.display()));
        fs::remove_dir_all(main).unwrap();
    }

    #[test]
    fn merged_task_detects_squash_rebase_and_merge_but_not_live_or_empty_branches() {
        let tmp = merged_fixture("basic");
        git(&tmp, &["checkout", "-qb", "empty"]);
        assert!(
            !Repo::find(tmp.to_str().unwrap())
                .unwrap()
                .merged_task("empty")
        );
        git(&tmp, &["checkout", "-q", "main"]);
        for mode in ["squash", "rebase", "merge"] {
            git(&tmp, &["checkout", "-qb", mode]);
            fs::write(tmp.join(mode), mode).unwrap();
            git(&tmp, &["add", "."]);
            git(&tmp, &["commit", "-qm", mode]);
            let repo = Repo::find(tmp.to_str().unwrap()).unwrap();
            assert!(!repo.merged_task(mode), "{mode} is still live");
            git(&tmp, &["checkout", "-q", "main"]);
            match mode {
                "squash" => {
                    git(&tmp, &["merge", "--squash", mode]);
                    git(&tmp, &["commit", "-qm", "squash result"]);
                }
                "rebase" => git(&tmp, &["cherry-pick", mode]),
                _ => git(&tmp, &["merge", "--no-ff", "-qm", "merge result", mode]),
            }
            git(&tmp, &["checkout", "-q", mode]);
            assert!(
                Repo::find(tmp.to_str().unwrap()).unwrap().merged_task(mode),
                "{mode} was integrated"
            );
            git(&tmp, &["checkout", "-q", "main"]);
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn updating_a_new_branch_does_not_count_as_its_own_work() {
        for mode in ["merge", "rebase"] {
            let tmp = merged_fixture(mode);
            git(&tmp, &["checkout", "-qb", "feat/new"]);
            git(&tmp, &["checkout", "-q", "main"]);
            fs::write(tmp.join("new"), "new on main").unwrap();
            git(&tmp, &["add", "."]);
            git(&tmp, &["commit", "-qm", "main moved"]);
            git(&tmp, &["checkout", "-q", "feat/new"]);
            if mode == "merge" {
                git(&tmp, &["merge", "--ff-only", "main"]);
            } else {
                git(&tmp, &["rebase", "main"]);
            }
            assert!(
                !Repo::find(tmp.to_str().unwrap())
                    .unwrap()
                    .merged_task("feat/new"),
                "{mode}"
            );
            fs::remove_dir_all(tmp).unwrap();
        }
    }

    #[test]
    fn merged_task_detects_a_squash_of_multiple_commits() {
        let tmp = merged_fixture("multi-squash");
        git(&tmp, &["checkout", "-qb", "feat/multi"]);
        for name in ["first", "second"] {
            fs::write(tmp.join(name), name).unwrap();
            git(&tmp, &["add", "."]);
            git(&tmp, &["commit", "-qm", name]);
        }
        git(&tmp, &["checkout", "-q", "main"]);
        git(&tmp, &["merge", "--squash", "feat/multi"]);
        git(&tmp, &["commit", "-qm", "squashed"]);
        git(&tmp, &["checkout", "-q", "feat/multi"]);
        assert!(
            Repo::find(tmp.to_str().unwrap())
                .unwrap()
                .merged_task("feat/multi")
        );
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn merged_task_checks_origin_when_local_main_is_behind() {
        let tmp = merged_fixture("origin");
        git(&tmp, &["checkout", "-qb", "feat/remote"]);
        fs::write(tmp.join("task"), "task").unwrap();
        git(&tmp, &["add", "."]);
        git(&tmp, &["commit", "-qm", "task"]);
        let repo = Repo::find(tmp.to_str().unwrap()).unwrap();
        assert!(!repo.merged_task("feat/remote"));
        git(&tmp, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert!(repo.merged_task("feat/remote"));
        fs::remove_dir_all(tmp).unwrap();
    }

    fn commit(dir: &Path, subject: &str, at: i64) {
        let out = std::process::Command::new("git")
            .args(["commit", "-q", "--allow-empty", "-m", subject])
            .env("GIT_COMMITTER_DATE", format!("@{at} +0000"))
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{subject}");
    }

    #[test]
    fn merges_come_from_the_first_parents_of_the_trunk_and_a_later_read_takes_the_new_commits() {
        let tmp = merged_fixture("merges");
        git(&tmp, &["remote", "add", "origin", "git@github.com:Acme/app.git"]);
        let repo = Repo::find(tmp.to_str().unwrap()).unwrap();
        let base = repo.head("main").unwrap().trim().to_string();
        git(&tmp, &["checkout", "-qb", "feat/x"]);
        commit(&tmp, "Fix the header (#187)", 100);
        commit(&tmp, "Merge pull request #188 from ACME/inner", 110);
        commit(&tmp, "Merge pull request #189 from other/outer", 120);
        git(&tmp, &["checkout", "-q", "main"]);
        git(&tmp, &["merge", "-q", "--no-ff", "-m", "Merge pull request #182 from other/feat/x", "feat/x"]);
        let first = repo.trunk().unwrap();
        for (subject, at) in [
            ("Add the walrus export (#183)", 300),
            ("Port the walrus export (#183)", 400),
            ("Explain why Merge pull request #186 from acme/x failed", 500),
            ("(#184) is the issue", 600),
        ] {
            commit(&tmp, subject, at);
        }
        let numbers = |list: &BTreeMap<u64, i64>| list.keys().copied().collect::<Vec<_>>();
        git(&tmp, &["config", "grep.patternType", "fixed"]);
        let mut merges = Merges::default();
        assert!(repo.read_merges(&mut merges));
        assert_eq!(numbers(&merges.merged), [182, 188], "inside a merged branch only the repo's own owner counts");
        assert_eq!(merges.squashed, BTreeMap::from([(183, 300)]), "the first commit of a number gives its time");
        assert_eq!(merges.branches.iter().collect::<Vec<_>>(), ["ACME/inner", "feat/x", "inner", "other/feat/x"], "of the merges that count");
        assert!(!repo.read_merges(&mut merges), "the trunk did not move");

        // The trunk moved, so it is read whole again, with the merge inside the new integration branch.
        git(&tmp, &["checkout", "-qb", "integration"]);
        commit(&tmp, "Merge pull request #190 from acme/next", 700);
        git(&tmp, &["checkout", "-q", "main"]);
        git(&tmp, &["merge", "-q", "--no-ff", "-m", "Merge branch 'integration'", "integration"]);
        assert!(repo.read_merges(&mut merges));
        assert_eq!((numbers(&merges.merged), numbers(&merges.squashed)), (vec![182, 188, 190], vec![183]));

        // The remote-tracking trunk comes first, because the local one can be ahead or behind.
        git(&tmp, &["update-ref", "refs/remotes/origin/main", &first]);
        let mut remote = Merges::default();
        assert!(repo.read_merges(&mut remote));
        assert_eq!((numbers(&remote.merged), numbers(&remote.squashed)), (vec![182, 188], vec![]));
        git(&tmp, &["update-ref", "-d", "refs/remotes/origin/main"]);

        // The trunk is rewritten: nothing of the old one stays.
        git(&tmp, &["reset", "-q", "--hard", &base]);
        commit(&tmp, "Merge pull request #191 from acme/other", 800);
        assert!(repo.read_merges(&mut merges));
        assert_eq!((numbers(&merges.merged), numbers(&merges.squashed)), (vec![191], vec![]));

        git(&tmp, &["branch", "-m", "main", "develop"]);
        let mut none = Merges::default();
        assert!(repo.trunk().is_none() && !repo.read_merges(&mut none) && none.is_empty(), "no trunk ref");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn checking_a_commit_in_a_partial_clone_never_fetches_it() {
        let tmp = merged_fixture("partial");
        git(&tmp, &["config", "uploadpack.allowFilter", "true"]);
        git(&tmp, &["clone", "-q", "--filter=blob:none", "-o", "storage",
                    &format!("file://{}", tmp.display()), "copy"]);
        let copy = Repo::find(tmp.join("copy").to_str().unwrap()).unwrap();
        let local = copy.head("main").unwrap().trim().to_string();
        git(&tmp, &["commit", "-q", "--allow-empty", "-m", "remote only"]);
        let remote = Repo::find(tmp.to_str().unwrap()).unwrap().head("main").unwrap().trim().to_string();
        assert_eq!(copy.commits(vec![local.clone(), remote]), [local]);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_partial_clone_detects_a_squash_without_fetching_missing_files() {
        let tmp = merged_fixture("partial-squash");
        git(&tmp, &["config", "uploadpack.allowFilter", "true"]);
        git(&tmp, &["clone", "-q", "--filter=blob:none", "-o", "storage",
                    &format!("file://{}", tmp.display()), "copy"]);
        let copy = tmp.join("copy");
        let repo = Repo::find(copy.to_str().unwrap()).unwrap();
        git(&copy, &["config", "user.name", "Test"]);
        git(&copy, &["config", "user.email", "test@example.invalid"]);
        git(&copy, &["switch", "-qc", "feat/export"]);
        for text in ["draft", "done"] {
            fs::write(copy.join("export"), text).unwrap();
            git(&copy, &["add", "export"]);
            git(&copy, &["commit", "-qm", text]);
        }
        assert!(!repo.merged_task("feat/export"));
        fs::write(tmp.join("export"), "trunk draft").unwrap();
        git(&tmp, &["add", "export"]);
        git(&tmp, &["commit", "-qm", "other work"]);
        fs::write(tmp.join("export"), "done").unwrap();
        fs::write(tmp.join("other"), "trunk only").unwrap();
        git(&tmp, &["add", "export", "other"]);
        git(&tmp, &["commit", "-qm", "squash"]);
        git(&copy, &["fetch", "-q", "storage", "main:main"]);
        assert!(repo.merged_task("feat/export"));
        let objects = repo.git_local(&["rev-list", "--objects", "--missing=print", "main"]).unwrap();
        assert!(objects.lines().any(|l| l.starts_with('?')), "{objects}");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn commits_keeps_only_the_commits_of_this_repo() {
        let tmp = merged_fixture("commits");
        let repo = Repo::find(tmp.to_str().unwrap()).unwrap();
        let head = repo.head("main").unwrap().trim().to_string();
        let found = vec![head[..7].to_string(), "ed25519".to_string(), "deadbeef1".to_string(), head.clone()];
        assert_eq!(repo.commits(found), [head[..7].to_string(), head]);
        assert!(repo.commits(vec![]).is_empty());
        fs::remove_dir_all(tmp).unwrap();
    }
}

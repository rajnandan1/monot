use regex::Regex;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

/// The worktree around a hook's `cwd`, read from `.git` by hand (ticket 10).
pub struct Repo {
    /// The worktree root: the directory that holds `.git`.
    pub folder: PathBuf,
    gitdir: PathBuf,
    common: PathBuf,
    pub identity: String,
}

pub const TRUNK: [&str; 2] = ["main", "master"];

impl Repo {
    pub fn find(cwd: &str) -> Option<Repo> {
        let mut dir = Path::new(cwd);
        loop {
            let dotgit = dir.join(".git");
            if dotgit.is_dir() {
                return Repo::open(dir, dotgit.clone(), dotgit);
            }
            if dotgit.is_file() {
                let text = fs::read_to_string(&dotgit).ok()?;
                let gitdir = dir.join(text.trim().strip_prefix("gitdir:")?.trim());
                let common = match fs::read_to_string(gitdir.join("commondir")) {
                    Ok(rel) => gitdir.join(rel.trim()),
                    Err(_) => gitdir.clone(),
                };
                return Repo::open(dir, gitdir, common);
            }
            dir = dir.parent()?;
        }
    }

    fn open(folder: &Path, gitdir: PathBuf, common: PathBuf) -> Option<Repo> {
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
            gitdir,
            common,
            identity,
        })
    }

    /// The checked-out branch, or None on a detached HEAD.
    pub fn branch(&self) -> Option<String> {
        let head = fs::read_to_string(self.gitdir.join("HEAD")).ok()?;
        match head.trim().strip_prefix("ref: refs/heads/")? {
            // A reftable repo keeps this stub in HEAD on a branch and on a detached HEAD alike: only Git can tell.
            // Not --short: it can answer `heads/x` when a tag is also named x.
            ".invalid" => self
                .git(&["symbolic-ref", "-q", "HEAD"])?
                .trim_end_matches('\n')
                .strip_prefix("refs/heads/")
                .filter(|b| !b.is_empty())
                .map(str::to_string),
            name => Some(name.to_string()),
        }
    }

    /// The main checkout, the directory that holds the common `.git`: Claude Code keys its memory on it (ticket 11).
    pub fn main_checkout(&self) -> Option<PathBuf> {
        self.common.parent().map(Path::to_path_buf)
    }

    pub fn has_branch(&self, name: &str) -> bool {
        self.common.join("refs/heads").join(name).is_file()
            || fs::read_to_string(self.common.join("packed-refs")).is_ok_and(|p| {
                p.lines().any(|l| {
                    l.split_once(' ')
                        .is_some_and(|(_, r)| r == format!("refs/heads/{name}"))
                })
            })
            // A reftable repo keeps its refs in binary tables: only Git can read them. rev-parse never reads the tip
            // object, so a partial clone fetches nothing; only its exit 1 means no such branch, and any other failure
            // keeps the branch, so a lookup error never moves a handoff.
            || self.common.join("reftable").is_dir()
                && self
                    .command(&["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")])
                    .output()
                    .map_or(true, |o| o.status.code() != Some(1))
    }

    pub fn head(&self, branch: &str) -> Option<String> {
        self.git(&["rev-parse", &format!("refs/heads/{branch}")])
    }

    /// The candidates that name a commit of this repo, by one `git cat-file --batch-check` call (issue 10).
    /// Keeps them all when Git fails, as before the check.
    pub fn commits(&self, candidates: Vec<String>) -> Vec<String> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if candidates.is_empty() {
            return candidates;
        }
        let input: String = candidates.iter().map(|c| format!("{c}^{{commit}}\n")).collect();
        let out = Command::new("git")
            .args(["cat-file", "--batch-check=%(objecttype)"])
            .current_dir(&self.folder)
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

    fn git(&self, args: &[&str]) -> Option<String> {
        self.command(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut git = std::process::Command::new("git");
        git.args(args)
            .current_dir(&self.folder)
            // The repo is the one found from cwd, never one that the caller's environment points at.
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE");
        git
    }

    /// A task branch whose work is already on local or origin trunk.
    /// Fail open when Git cannot establish both that the branch has work and that it was integrated.
    pub fn merged_task(&self, branch: &str) -> bool {
        if self.branch().as_deref() != Some(branch) || !is_task(branch) {
            return false;
        }
        let branch_ref = format!("refs/heads/{branch}");
        let run = |args: &[&str]| self.git(args);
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
                    run(&["cherry", &trunk, &branch_ref]).is_some_and(|lines| {
                        !lines.lines().any(|line| line.starts_with('+'))
                            || run(&["merge-tree", "--write-tree", &trunk, &branch_ref])
                                .zip(run(&["rev-parse", &format!("{trunk}^{{tree}}")]))
                                .is_some_and(|(merged, trunk_tree)| {
                                    merged.trim() == trunk_tree.trim()
                                })
                    })
                })
    }
}

pub fn is_task(branch: &str) -> bool {
    // `.invalid` is the reftable stub that older versions saved as a branch; Git allows no branch of that name.
    !branch.is_empty() && !TRUNK.contains(&branch) && branch != ".invalid"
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
    parsed.or_else(|| {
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

fn clean(path: &Path) -> PathBuf {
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
    fn a_reftable_repo_asks_git_whether_a_branch_is_gone() {
        let tmp = merged_fixture("reftable");
        fs::create_dir_all(tmp.join(".git/reftable")).unwrap();
        let repo = Repo::find(tmp.to_str().unwrap()).unwrap();
        assert!(!repo.has_branch("gone"), "only Git's exit 1 means no such branch");
        fs::remove_dir_all(tmp).unwrap();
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
        let tmp = std::env::temp_dir().join(format!("monot-git-{}", std::process::id()));
        let main = tmp.join("main");
        let wt = tmp.join("wt");
        fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
        fs::create_dir_all(main.join(".git/refs/heads/feat")).unwrap();
        fs::create_dir_all(wt.join("src/deep")).unwrap();
        fs::write(
            main.join(".git/config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:Someone/App.git\n",
        )
        .unwrap();
        fs::write(main.join(".git/refs/heads/feat/one"), "abc\n").unwrap();
        fs::write(
            main.join(".git/packed-refs"),
            "# pack-refs\nabc123 refs/heads/old\n",
        )
        .unwrap();
        fs::write(
            main.join(".git/worktrees/wt/HEAD"),
            "ref: refs/heads/feat/one\n",
        )
        .unwrap();
        fs::write(main.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
        fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()),
        )
        .unwrap();

        let repo = Repo::find(wt.join("src/deep").to_str().unwrap()).unwrap();
        assert_eq!(repo.folder, wt);
        assert_eq!(repo.identity, "github.com/someone/app");
        assert_eq!(repo.branch().as_deref(), Some("feat/one"));
        assert_eq!(repo.main_checkout().as_deref(), Some(main.as_path()));
        assert!(repo.has_branch("feat/one") && repo.has_branch("old") && !repo.has_branch("gone"));
        fs::write(main.join(".git/worktrees/wt/HEAD"), "ref: refs/heads/.invalid\n").unwrap();
        assert_eq!(repo.branch(), None, "a reftable stub is never sent as the branch .invalid");
        assert!(!is_task(".invalid"), "a stub saved by an older version never renames a handoff");
        fs::create_dir_all(main.join(".git/reftable")).unwrap();
        assert!(repo.has_branch("gone"), "in a reftable repo a failed lookup keeps the branch: Git finds no repo here");

        fs::write(main.join(".git/config"), "[core]\n").unwrap();
        let local = Repo::find(main.to_str().unwrap()).unwrap();
        assert_eq!(local.identity, format!("local{}", main.display()));
        fs::remove_dir_all(tmp).unwrap();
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

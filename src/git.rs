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
        head.trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_string)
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
    }

    /// A task branch whose commits are already on trunk (including equivalent squash/rebase commits).
    /// Fail open when Git cannot establish both that the branch has work and that it was integrated.
    pub fn merged_task(&self, branch: &str) -> bool {
        if self.branch().as_deref() != Some(branch) || !is_task(branch) {
            return false;
        }
        let Some(trunk) = TRUNK.into_iter().find(|b| self.has_branch(b)) else {
            return false;
        };
        let trunk_ref = format!("refs/heads/{trunk}");
        let branch_ref = format!("refs/heads/{branch}");
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&self.folder)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        let has_work = run(&["rev-list", "--count", &format!("{trunk_ref}..{branch_ref}")])
            .and_then(|n| n.trim().parse::<u64>().ok())
            .is_some_and(|n| n > 0)
            || run(&["reflog", "show", "--format=%H", &branch_ref])
                .is_some_and(|log| log.lines().collect::<std::collections::HashSet<_>>().len() > 1);
        has_work && run(&["cherry", &trunk_ref, &branch_ref]).is_some_and(|lines| !lines.lines().any(|l| l.starts_with('+')))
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

        fs::write(main.join(".git/config"), "[core]\n").unwrap();
        let local = Repo::find(main.to_str().unwrap()).unwrap();
        assert_eq!(local.identity, format!("local{}", main.display()));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn merged_task_detects_squash_rebase_and_merge_but_not_live_or_empty_branches() {
        fn git(dir: &Path, args: &[&str]) {
            let out = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
        let tmp = std::env::temp_dir().join(format!("monot-merged-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        git(&tmp, &["init", "-q", "-b", "main"]);
        git(&tmp, &["config", "user.name", "Test"]);
        git(&tmp, &["config", "user.email", "test@example.invalid"]);
        fs::write(tmp.join("base"), "base").unwrap();
        git(&tmp, &["add", "."]);
        git(&tmp, &["commit", "-qm", "base"]);
        git(&tmp, &["checkout", "-qb", "empty"]);
        assert!(!Repo::find(tmp.to_str().unwrap()).unwrap().merged_task("empty"));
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
            assert!(Repo::find(tmp.to_str().unwrap()).unwrap().merged_task(mode), "{mode} was integrated");
            git(&tmp, &["checkout", "-q", "main"]);
        }
        fs::remove_dir_all(tmp).unwrap();
    }
}

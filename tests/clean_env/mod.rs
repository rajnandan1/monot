//! The environment of a program that a test starts.

use std::path::Path;
use std::process::Command;

/// Turns team memory on in a home for a code repo. Its memory repo is an empty one on this disk, which the Git settings of
/// the home put in the place of GitHub. Gives the folder of that repo.
#[allow(dead_code)]
pub fn team_on(home: &Path, code_repo: &str) -> std::path::PathBuf {
    let server = home.join("server/acme/monot-memory.git");
    std::fs::create_dir_all(&server).unwrap();
    assert!(Command::new("git").args(["init", "-q", "--bare", "-b", "main"]).arg(&server).status().unwrap().success());
    let person = "[user]\n\tname = Asha Rao\n\temail = asha@example.invalid\n";
    std::fs::write(home.join(".gitconfig"), format!("[url \"file://{}/\"]\n\tinsteadOf = git@github.com:\n{person}", home.join("server").display())).unwrap();
    let toml = home.join(".monot/extract.toml");
    let old = std::fs::read_to_string(&toml).unwrap_or_default();
    std::fs::write(toml, format!("{old}team = \"{code_repo} git@github.com:acme/monot-memory.git\"\n")).unwrap();
    std::fs::create_dir_all(home.join(".monot/team")).unwrap();
    std::fs::write(home.join(".monot/team/state.json"), "{\"folder\": \"asha-rao-3f9a1c\"}").unwrap();
    server
}

/// The files on a branch of a bare repo.
#[allow(dead_code)]
pub fn paths_of(server: &Path) -> Vec<String> {
    let out = Command::new("git").arg("--git-dir").arg(server).args(["ls-tree", "-r", "--name-only", "main"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect()
}

pub trait CleanEnv {
    /// `env_clear` that keeps where a coverage run (`cargo llvm-cov`) wants the program's counts. Without that
    /// variable, code that only a started program runs counts as not covered.
    fn clean_env(&mut self) -> &mut Command;
}

impl CleanEnv for Command {
    fn clean_env(&mut self) -> &mut Command {
        self.env_clear().envs(std::env::var_os("LLVM_PROFILE_FILE").map(|path| ("LLVM_PROFILE_FILE", path)))
    }
}

mod clean_env;

use clean_env::CleanEnv;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;

// A script that one test is still writing must not be inherited by another test's spawn (ETXTBSY).
static SPAWN: Mutex<()> = Mutex::new(());

fn scratch() -> PathBuf {
    let tmp = std::env::temp_dir();
    if !tmp.starts_with("/tmp") {
        return tmp;
    }
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/monot-tests");
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Install {
    root: PathBuf,
    folder: PathBuf,
}

impl Drop for Install {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

impl Install {
    fn new(name: &str) -> Install {
        let root = scratch().join(format!("monot-doctor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let folder = root.join("w");
        fs::create_dir_all(folder.join(".git/refs/heads")).unwrap();
        fs::create_dir_all(folder.join(".git/objects")).unwrap();
        fs::write(folder.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        Install { root, folder }
    }

    fn with_monot(&self) {
        let bin = self.root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        symlink(env!("CARGO_BIN_EXE_monot"), bin.join("monot")).unwrap();
    }

    fn with_claude(&self, plugin_version: &str) {
        let bin = self.root.join("claude-bin");
        fs::create_dir_all(&bin).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\
             \"plugin list\") echo '[{{\"id\":\"monot@monot\",\"version\":\"{plugin_version}\",\"enabled\":true}}]' ;;\n\
             \"auth status\") echo '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}' ;;\n\
             *) exit 1 ;;\nesac\n"
        );
        fs::write(bin.join("claude"), script).unwrap();
        fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn doctor(&self, path_dirs: &[&str], args: &[&str]) -> Output {
        self.doctor_in("/bin/zsh", path_dirs, args)
    }

    fn doctor_in(&self, shell: &str, path_dirs: &[&str], args: &[&str]) -> Output {
        let dirs: Vec<String> = path_dirs
            .iter()
            .map(|d| self.root.join(d).display().to_string())
            .chain(["/usr/bin".into(), "/bin".into()])
            .collect();
        Command::new(env!("CARGO_BIN_EXE_monot"))
            .arg("doctor")
            .args(args)
            .current_dir(&self.folder)
            .clean_env()
            .env("HOME", self.root.join("home"))
            .env("MONOT_HOME", self.root.join("home/.monot"))
            .env("PATH", dirs.join(":"))
            .env("SHELL", shell)
            .output()
            .unwrap()
    }
}

fn lines(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn line<'a>(lines: &'a [String], name: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.split_whitespace().nth(1) == Some(name))
        .unwrap_or_else(|| panic!("no {name} line in {lines:?}"))
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    SPAWN.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn a_healthy_install_prints_six_ok_lines_and_exits_0() {
    let _guard = lock();
    let install = Install::new("healthy");
    install.with_monot();
    install.with_claude(env!("CARGO_PKG_VERSION"));
    let out = install.doctor(&["bin", "claude-bin"], &[]);
    let lines = lines(&out);
    assert_eq!(out.status.code(), Some(0), "{lines:?}");
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert!(lines.iter().all(|l| l.starts_with("ok ")), "{lines:?}");
    assert!(line(&lines, "binary").contains(env!("CARGO_PKG_VERSION")));
    assert!(
        line(&lines, "plugin").ends_with("is installed and enabled in Claude Code"),
        "{lines:?}"
    );
    assert!(line(&lines, "repo").contains("github.com/someone/app: branch main is trunk"));
    assert!(
        !install.root.join("home/.monot").exists(),
        "doctor wrote into the Monot home"
    );
}

#[test]
fn the_github_line_says_whether_the_check_is_on_its_last_success_and_its_last_failure() {
    let _guard = lock();
    let install = Install::new("github");
    install.with_monot();
    install.with_claude(env!("CARGO_PKG_VERSION"));
    let home = install.root.join("home/.monot");
    let toml = home.join("extract.toml");
    let github = || {
        let out = install.doctor(&["bin", "claude-bin"], &[]);
        (line(&lines(&out), "github").to_string(), out.status.code())
    };
    let app = "github.com/someone/app";
    let off = format!("ok   github   off for {app}. To turn it on, add it to the github line of {}: github = \"{app}\"", toml.display());
    assert_eq!(github(), (off, Some(0)));

    fs::create_dir_all(home.join("github")).unwrap();
    fs::write(&toml, format!("github = \"github.com/someone/web, {app}\"\n")).unwrap();
    assert_eq!(github(), (format!("ok   github   on for {app}; no successful check yet"), Some(0)));

    let state = |failed_at: i64, why: &str, stopped: bool| {
        let repo = serde_json::json!({"ok_at": 1_800_000_000_000i64, "failed_at": failed_at, "why": why, "stopped": stopped});
        fs::write(home.join("github/state.json"), serde_json::json!({"repos": {app: repo}}).to_string()).unwrap();
    };
    let on = format!("on for {app}; last successful check 2027-01-15T08:00:00Z");
    state(1_700_000_000_000, "an older failure", false);
    assert_eq!(github(), (format!("ok   github   {on}"), Some(0)));
    state(1_800_000_060_000, "#5 does not exist", false);
    assert_eq!(github(), (format!("ok   github   {on}; the last attempt, at 2027-01-15T08:01:00Z, failed: #5 does not exist"), Some(0)));
    state(1_800_000_060_000, "Run: gh auth login", true);
    let failed = "; the last attempt, at 2027-01-15T08:01:00Z, failed, so Monot waits 15 minutes before the next one: Run: gh auth login";
    assert_eq!(github(), (format!("fail github   {on}{failed}"), Some(1)));

    fs::write(install.folder.join(".git/config"), "").unwrap();
    assert!(github().0.contains("It can be on only for a repo with an origin remote"), "{}", github().0);
}

#[test]
fn a_search_file_that_is_not_a_database_is_rebuilt_by_the_repo_check() {
    let _guard = lock();
    let install = Install::new("damaged-index");
    install.with_monot();
    install.with_claude(env!("CARGO_PKG_VERSION"));
    let home = install.root.join("home/.monot");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("index.db"), "not a database, and long enough to be read as a header\n".repeat(80)).unwrap();
    let out = install.doctor(&["bin", "claude-bin"], &[]);
    let lines = lines(&out);
    assert!(line(&lines, "repo").starts_with("ok "), "{lines:?}");
    assert!(home.join("index-damaged.db").is_file());
}

#[test]
fn no_monot_on_path_exits_1_and_prints_the_fix() {
    let _guard = lock();
    let install = Install::new("no-monot");
    install.with_claude(env!("CARGO_PKG_VERSION"));
    let out = install.doctor(&["claude-bin"], &[]);
    let lines = lines(&out);
    assert_eq!(out.status.code(), Some(1), "{lines:?}");
    let binary = line(&lines, "binary");
    assert!(binary.starts_with("fail "), "{binary}");
    assert!(
        binary.contains("in ~/.zshrc or ~/.bashrc and open a new terminal: export PATH="),
        "{binary}"
    );
    assert!(line(&lines, "plugin").starts_with("ok "));
}

#[test]
fn a_fish_user_gets_the_fish_command_to_put_monot_on_path() {
    let _guard = lock();
    let install = Install::new("fish");
    install.with_claude(env!("CARGO_PKG_VERSION"));
    let out = install.doctor_in("/opt/homebrew/bin/fish", &["claude-bin"], &[]);
    assert_eq!(
        line(&lines(&out), "binary"),
        "fail binary   monot is not on PATH, and the plugin's hooks call monot through PATH. Add its folder to PATH and open a new terminal: fish_add_path ~/.local/bin"
    );
}

#[test]
fn an_unknown_provider_exits_1_with_the_loaders_message() {
    let _guard = lock();
    let install = Install::new("provider");
    install.with_monot();
    install.with_claude(env!("CARGO_PKG_VERSION"));
    fs::create_dir_all(install.root.join("home/.monot")).unwrap();
    fs::write(
        install.root.join("home/.monot/extract.toml"),
        "provider = \"openai\"\n",
    )
    .unwrap();
    let out = install.doctor(&["bin", "claude-bin"], &[]);
    let lines = lines(&out);
    assert_eq!(out.status.code(), Some(1), "{lines:?}");
    let settings = line(&lines, "settings");
    assert!(settings.starts_with("fail "), "{settings}");
    assert!(
        settings.contains("unknown provider openai in extract.toml"),
        "{settings}"
    );
}

#[test]
fn no_claude_on_path_does_not_crash() {
    let _guard = lock();
    let install = Install::new("no-claude");
    install.with_monot();
    let out = install.doctor(&["bin"], &[]);
    let lines = lines(&out);
    assert_eq!(out.status.code(), Some(1), "{lines:?}");
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert_eq!(
        line(&lines, "plugin"),
        "skip plugin   claude is not on PATH, so doctor cannot check the plugin in Claude Code"
    );
    let login = line(&lines, "login");
    assert!(
        login.starts_with("fail ") && login.ends_with("claude auth login"),
        "{login}"
    );
}

#[test]
fn a_plugin_that_differs_from_the_binary_fails_with_the_update_command() {
    let _guard = lock();
    let install = Install::new("old-plugin");
    install.with_monot();
    install.with_claude("0.0.1");
    let out = install.doctor(&["bin", "claude-bin"], &[]);
    let lines = lines(&out);
    assert_eq!(out.status.code(), Some(1), "{lines:?}");
    let plugin = line(&lines, "plugin");
    assert!(
        plugin.starts_with("fail ") && plugin.contains("claude plugin update monot@monot"),
        "{plugin}"
    );
}

#[test]
fn help_and_unknown_arguments() {
    let _guard = lock();
    let install = Install::new("help");
    for flag in ["--help", "-h"] {
        let out = install.doctor(&[], &[flag]);
        assert_eq!(out.status.code(), Some(0));
        let help = String::from_utf8_lossy(&out.stdout);
        assert!(help.starts_with("Usage: monot doctor"));
        assert!(
            help.ends_with("It checks each coding agent that has Monot. It changes no memory or setting and spends no tokens.\n"),
            "{help}"
        );
    }
    let out = install.doctor(&[], &["--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Usage: monot doctor"));
}

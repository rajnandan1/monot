use crate::{codex, extract, git, github, index, opencode, record, team, update};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const OWN_TERMINAL: &str = "Run monot doctor in your own terminal, not through a coding agent";

pub const HELP: &str = "\
Usage: monot doctor

Checks this install and prints one line per check: ok, fail or skip. skip means the check could not run.
The checks run in this order: the monot binary on PATH, the Claude Code plugin, extract.toml, the Claude Code login,
and the repo of the current folder with its GitHub check and its team memory. A fail line ends with the fix. The
command exits 1 when a check fails.
It checks each coding agent that has Monot. It changes no memory or setting and spends no tokens.
";

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Ok,
    Fail,
    Skip,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            State::Ok => "ok",
            State::Fail => "fail",
            State::Skip => "skip",
        }
    }
}

type Check = (State, String);

#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub path: &'a OsStr,
    pub exe: &'a Path,
    pub home: &'a Path,
    pub user_home: &'a Path,
    pub cwd: &'a Path,
    pub claude: &'a str,
}

fn ok(text: impl Into<String>) -> Check {
    (State::Ok, text.into())
}

fn fail(text: impl Into<String>) -> Check {
    (State::Fail, text.into())
}

fn skip(text: impl Into<String>) -> Check {
    (State::Skip, text.into())
}

pub fn run(env: &Env) -> (String, bool) {
    let codex_home = codex::home(env.user_home);
    let mut claude = codex::installed_in_claude_code(env.user_home);
    let codex = codex::installed_in_codex(&codex_home);
    let opencode = opencode::installed(env.user_home);
    if !claude && !codex && !opencode {
        // With no sign of Codex on the machine, the lines are those of a Claude Code user.
        claude = find(env.claude, env.path).is_some()
            || !(codex_home.is_dir() || find_codex(env).is_some());
    }
    let mut checks = vec![("binary", binaries(env, claude, codex || opencode))];
    if claude {
        checks.push(("plugin", plugin(env)));
    } else if !codex && !opencode {
        checks.push(("plugin", fail("Monot is in no coding agent. To add it to Claude Code, Codex or OpenCode, follow https://monot.dev/docs/install.html")));
    }
    let asked = codex.then(|| ask_codex(env));
    if let Some(asked) = &asked {
        checks.extend(codex_plugin(asked));
    }
    if opencode {
        checks.push(("plugin", opencode_plugin(env.home)));
    }
    let (mut settings, loaded) = settings(env.home);
    if let Some(s) = &loaded
        && (codex || opencode || !claude)
    {
        let set = |key: &str| extract::setting(&extract::settings_text(env.home), key);
        let theirs = codex.then(|| set("codex_model").unwrap_or_else(|| extract::CODEX_MODEL.into()));
        let own = opencode.then(|| set("opencode_model").unwrap_or_else(|| "each OpenCode session's own".into()));
        let models: Vec<String> = claude
            .then(|| s.model.clone())
            .into_iter()
            .chain(theirs)
            .chain(own)
            .collect();
        settings = ok(settings_line(&models, s));
    }
    checks.push(("settings", settings));
    let login_needed = loaded.as_ref().is_none_or(|s| s.extract || s.pick);
    if claude {
        checks.push(("login", login(env, login_needed)));
    }
    if let Some(asked) = &asked {
        checks.push(("login", codex_login(asked, login_needed)));
    }
    let theirs: Vec<&str> = [("codex", codex), ("opencode", opencode)].iter().filter(|(_, on)| *on).map(|(name, _)| *name).collect();
    if !theirs.is_empty() {
        let extract_on = loaded.as_ref().is_none_or(|s| s.extract);
        checks.extend(sessions(env.home, &codex_home, claude, &theirs, extract_on).into_iter().map(|check| ("sessions", check)));
    }
    let mut repo = repo(env);
    if !claude {
        repo.1 = repo.1.replace("Claude Code", if codex || !opencode { "Codex" } else { "OpenCode" });
    }
    checks.push(("repo", repo));
    if let Some(repo) = git::Repo::find(&env.cwd.to_string_lossy()) {
        let (failing, text) = github::report(env.home, &repo);
        checks.push(("github", if failing { fail(text) } else { ok(text) }));
        let (failing, text) = team::report(env.home, &repo);
        checks.push(("team", if failing { fail(text) } else { ok(text) }));
    }
    let text = checks
        .iter()
        .map(|(name, (state, text))| format!("{:<4} {name:<8} {text}\n", state.word()))
        .collect();
    (
        text,
        checks.iter().all(|(_, (state, _))| *state != State::Fail),
    )
}

fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn find(program: &str, path: &OsStr) -> Option<PathBuf> {
    if program.contains('/') {
        return is_executable(Path::new(program)).then(|| program.into());
    }
    std::env::split_paths(path)
        .map(|dir| dir.join(program))
        .find(|p| is_executable(p))
}

fn path_line(exe: &Path) -> String {
    let dir = exe.parent().unwrap_or(exe);
    format!("export PATH=\"{}:$PATH\"", dir.display())
}

fn binary(env: &Env) -> Check {
    let Some(found) = find("monot", env.path) else {
        let shell = std::env::var_os("SHELL").unwrap_or_default();
        let fix = match Path::new(&shell).file_name() {
            Some(name) if name == "fish" => {
                " and open a new terminal: fish_add_path ~/.local/bin".into()
            }
            _ => format!(
                " in ~/.zshrc or ~/.bashrc and open a new terminal: {}",
                path_line(env.exe)
            ),
        };
        return fail(format!(
            "monot is not on PATH, and the plugin's hooks call monot through PATH. Add its folder to PATH{fix}"
        ));
    };
    match (found.canonicalize().ok(), env.exe.canonicalize().ok()) {
        (Some(a), Some(b)) if a == b => ok(format!(
            "monot {} at {}",
            update::version(),
            found.display()
        )),
        _ => fail(format!(
            "PATH finds {} but this is {}. Remove the one on PATH, or put this folder first: {}",
            found.display(),
            env.exe.display(),
            path_line(env.exe)
        )),
    }
}

/// Claude Code's hooks find `monot` on PATH, and those of Codex and OpenCode look in `~/.local/bin` first.
fn binaries(env: &Env, claude: bool, others: bool) -> Check {
    if claude && !others {
        return binary(env);
    }
    let local = env.user_home.join(".local/bin");
    let dirs = [local].into_iter().chain(std::env::split_paths(env.path));
    let wide = std::env::join_paths(dirs).unwrap_or_else(|_| env.path.into());
    let theirs = binary(&Env {
        path: &wide,
        ..*env
    });
    match claude.then(|| binary(env)) {
        Some(ours) if ours.0 == State::Fail => ours,
        _ => theirs,
    }
}

/// The `codex` that the last Codex session ran, else the one on PATH.
fn find_codex(env: &Env) -> Option<PathBuf> {
    let saved = std::fs::read_to_string(env.home.join("codex-path")).unwrap_or_default();
    find(saved.trim(), env.path).or_else(|| find("codex", env.path))
}

/// What one `codex app-server` answers: its version, the hooks, the settings, the account and the plugins.
type Asked = Result<[Value; 5], String>;

fn ask_codex(env: &Env) -> Asked {
    let program = find_codex(env).ok_or(
        "codex is not on PATH, and no Codex session has told Monot where it is. Open a session in Codex, approve Monot's hooks there, then run monot doctor again",
    )?;
    let silent = || format!("codex app-server did not answer. {OWN_TERMINAL}");
    let questions = [
        (
            "initialize",
            json!({"clientInfo": {"name": "monot", "version": update::VERSION}}),
        ),
        ("hooks/list", json!({"cwds": [env.cwd]})),
        ("config/read", json!({})),
        ("account/read", json!({})),
        ("plugin/installed", json!({})),
    ];
    let mut child = Command::new(program)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| silent())?;
    let (mut stdin, stdout) = (child.stdin.take(), child.stdout.take());
    if let Some(pipe) = &mut stdin {
        for (id, (method, params)) in questions.iter().enumerate() {
            // A server that is gone already gives no answers, which is reported below.
            let _ = writeln!(
                pipe,
                "{}",
                json!({"id": id, "method": method, "params": params})
            );
            if id == 0 {
                let _ = writeln!(pipe, "{}", json!({"method": "initialized"}));
            }
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout
            .into_iter()
            .flat_map(|out| BufReader::new(out).lines().map_while(Result::ok))
        {
            let _ = tx.send(serde_json::from_str::<Value>(&line).unwrap_or_default());
        }
    });
    // The server answers only while its input is open, and ends by itself when that closes.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut answers: [Value; 5] = Default::default();
    while answers.iter().any(Value::is_null) {
        let Ok(mut line) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            break;
        };
        if let Some(slot) = line["id"]
            .as_u64()
            .and_then(|id| answers.get_mut(id as usize))
        {
            *slot = match line["result"].is_null() {
                true => json!({"error": line["error"]}),
                false => line["result"].take(),
            };
        }
    }
    drop(stdin);
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill();
    let _ = child.wait();
    match answers.iter().any(Value::is_null) {
        true => Err(silent()),
        false => Ok(answers),
    }
}

/// The `plugin` line of Codex and, unless something stops every hook, the `hooks` line.
fn codex_plugin(asked: &Asked) -> Vec<(&'static str, Check)> {
    let [init, listed, _, _, plugins] = match asked {
        Ok(answers) => answers,
        Err(why) => {
            let installed = ok(format!("{} is installed in Codex", update::PLUGIN));
            return vec![("plugin", installed), ("hooks", skip(why.as_str()))];
        }
    };
    // The name before the slash can contain spaces, as in "Codex Desktop/0.180.0".
    let version = init["userAgent"]
        .as_str()
        .and_then(|agent| agent.split_once('/'))
        .and_then(|(_, rest)| rest.split_whitespace().next());
    let shown = version.unwrap_or("of an unknown version");
    if version.is_some_and(codex::too_old) {
        return vec![(
            "plugin",
            fail(format!(
                "Codex {shown} is too old for Monot. Update Codex to 0.157.0 or later"
            )),
        )];
    }
    let here = &listed["data"][0];
    if let Some(why) = here["errors"][0]["message"].as_str() {
        return vec![(
            "plugin",
            fail(format!(
                "Codex {shown} cannot read its settings, so no hook runs. Fix this: {why}"
            )),
        )];
    }
    let disabled = plugins["marketplaces"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["plugins"].as_array().into_iter().flatten())
        .any(|p| p["id"] == update::PLUGIN && p["enabled"] == false);
    if disabled {
        return vec![(
            "plugin",
            fail(format!(
                "{} is installed in Codex but disabled. Run codex, type /plugins and enable monot",
                update::PLUGIN
            )),
        )];
    }
    let plugin = ok(format!(
        "{} is installed and enabled in Codex {shown}",
        update::PLUGIN
    ));
    let ours: Vec<&Value> = here["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|h| h["pluginId"] == update::PLUGIN)
        .collect();
    let n = ours.len();
    let waiting = ours
        .iter()
        .filter(|h| h["trustStatus"] != "trusted" && h["trustStatus"] != "managed")
        .count();
    let off = ours.iter().filter(|h| h["enabled"] == false).count();
    let warning = here["warnings"][0]
        .as_str()
        .or_else(|| listed["error"]["message"].as_str());
    let hooks = match warning {
        Some(why) if n == 0 => skip(format!(
            "Codex could not check the hooks: {why}. {OWN_TERMINAL}"
        )),
        _ if n == 0 => fail(
            "Codex runs no hook of Monot. Look for hooks = false under [features] in Codex's config.toml and remove it",
        ),
        _ if waiting > 0 => fail(format!(
            "{waiting} of {n} hooks wait for your approval in Codex, and a hook without it does not run. Run codex and choose Trust all and continue, or Review hooks to read them first; in the Codex app, open Settings > Coding > Hooks and choose Trust all"
        )),
        _ if off > 0 => fail(format!(
            "hooks turned off in Codex: {off} of {n}. Run codex, type /hooks and turn them on"
        )),
        _ => ok(format!("all {n} hooks are approved in Codex")),
    };
    vec![("plugin", plugin), ("hooks", hooks)]
}

fn codex_login(asked: &Asked, needed: bool) -> Check {
    if !needed {
        return skip("extract.toml turns extraction and picks off, so nothing needs the login");
    }
    let [_, _, config, account, _] = match asked {
        Ok(answers) => answers,
        Err(why) => return skip(why.as_str()),
    };
    if let Some(provider) = config["config"]["model_provider"]
        .as_str()
        .filter(|p| *p != "openai")
    {
        return skip(format!(
            "Codex uses the model provider {provider}, so Monot makes no model call for its sessions: no extraction and no picks"
        ));
    }
    if let Some(why) = account["error"]["message"].as_str() {
        return skip(format!(
            "Codex could not read the login: {why}. {OWN_TERMINAL}"
        ));
    }
    match account["account"]["type"].as_str() {
        Some("chatgpt") => ok("codex is logged in with ChatGPT"),
        Some("apiKey") => ok("codex is logged in with an API key"),
        Some(other) => ok(format!("codex is logged in with {other}")),
        None => fail("codex is not logged in. Run: codex login"),
    }
}

/// The sessions of Codex or OpenCode with new turns that extraction leaves in the queue because of their account.
fn waiting(home: &Path, codex_home: &Path, agent: &str) -> usize {
    std::fs::read_dir(home.join("extract"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|item| item.path())
        .filter(|path| path.extension().is_some_and(|x| x == "json"))
        .filter_map(|path| serde_json::from_str::<Value>(&std::fs::read_to_string(path).ok()?).ok())
        .filter(|e| e["coding_agent"] == agent && e["failed"] != true)
        .filter_map(|e| {
            let transcript = Path::new(e["transcript"].as_str()?);
            let (size, kept) = match agent {
                "codex" => (codex::size(transcript, e["inherited"].as_u64().unwrap_or(0))?, extract::kept_back(transcript, codex_home)),
                _ => (opencode::head(transcript).ok()??.size, opencode::model_of(transcript).err()),
            };
            let unread =
                size > e["cursor"].as_u64().unwrap_or(0) && Some(size) != e["held"].as_u64();
            (unread && kept == Some("account")).then_some(())
        })
        .count()
}

/// One line for each of Codex and OpenCode whose sessions Monot cannot take facts from, else one line for all.
fn sessions(home: &Path, codex_home: &Path, claude: bool, theirs: &[&str], extract_on: bool) -> Vec<Check> {
    let mut out = vec![];
    for (agent, name) in [("codex", "Codex"), ("opencode", "OpenCode")].into_iter().filter(|(agent, _)| theirs.contains(agent)) {
        if let Ok(version) = std::fs::read_to_string(home.join(format!("{agent}-unread"))) {
            let what = if agent == "codex" { "session files" } else { "sessions" };
            out.push(fail(format!(
                "Monot cannot read the {what} of {name} {}, so it stores nothing new from them. Update Monot: {}",
                version.trim(),
                crate::INSTALL
            )));
            continue;
        }
        let n = if extract_on { waiting(home, codex_home, agent) } else { 0 };
        if n > 0 {
            out.push(skip(waiting_line(agent, n as u64)));
        }
    }
    if out.is_empty() {
        let names = [("Claude Code", claude), ("Codex", theirs.contains(&"codex")), ("OpenCode", theirs.contains(&"opencode"))];
        let names: Vec<&str> = names.iter().filter(|(_, on)| *on).map(|(name, _)| *name).collect();
        let (last, first) = names.split_last().expect("called with an agent");
        let names = if first.is_empty() { last.to_string() } else { format!("{} and {last}", first.join(", ")) };
        out.push(ok(format!("history searches the sessions of {names}")));
    }
    out
}

/// Also what the dashboard says of them.
pub(crate) fn waiting_line(agent: &str, n: u64) -> String {
    let (name, account) = match agent {
        "opencode" => ("OpenCode", "run under the login that OpenCode uses now for their model provider"),
        _ => ("Codex", "run under the ChatGPT account that is signed in now"),
    };
    match n {
        1 => format!("1 {name} session waits: it did not {}", account.replace("their", "its")),
        n => format!("{n} {name} sessions wait: they did not {account}"),
    }
}

/// OpenCode loads its plugins at its start, and Monot's prompt hook then notes where the sessions are.
fn opencode_plugin(home: &Path) -> Check {
    match home.join("opencode-path").exists() {
        true => ok("rajnandan1/monot is in the plugins of OpenCode"),
        false => skip(
            "rajnandan1/monot is in the plugins of OpenCode, and no session has used it yet. Restart OpenCode with opencode service restart, then send a prompt in a Git repository",
        ),
    }
}

fn ask(claude: &Path, args: &[&str], secs: u64) -> Result<Value, String> {
    let (_, out) = update::run_for(
        Command::new(claude).args(args),
        None,
        Duration::from_secs(secs),
    )?;
    serde_json::from_str(&out).map_err(|_| format!("claude {} printed no JSON", args.join(" ")))
}

fn plugin(env: &Env) -> Check {
    let Some(claude) = find(env.claude, env.path) else {
        return skip("claude is not on PATH, so doctor cannot check the plugin in Claude Code");
    };
    match ask(&claude, &["plugin", "list", "--json"], 20) {
        Ok(list) => plugin_state(&list, update::VERSION),
        Err(why) => skip(format!("{why}. Run: claude plugin list")),
    }
}

fn plugin_state(list: &Value, binary: &str) -> Check {
    let Some(all) = list.as_array() else {
        return skip(
            "claude plugin list --json printed a shape Monot does not know. Run: claude plugin list",
        );
    };
    let named: Vec<(&str, &Value)> = all
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?, p)))
        .filter(|(id, _)| id.starts_with("monot@"))
        .collect();
    let mut checks: Vec<Check> = named
        .iter()
        .filter(|(_, p)| p["enabled"] == true)
        .map(|(id, p)| copy_state(id, p, binary))
        .collect();
    if checks.is_empty() {
        checks.extend(named.first().map(|(id, p)| copy_state(id, p, binary)));
    }
    if checks.is_empty() {
        return fail(format!(
            "{} is not installed. Run: claude plugin marketplace add rajnandan1/monot && claude plugin install {}",
            update::PLUGIN,
            update::PLUGIN
        ));
    }
    // Claude Code runs only one of several enabled copies, and its list does not say which.
    let shown = checks.iter().position(|c| c.0 != State::Ok).unwrap_or(0);
    checks.swap_remove(shown)
}

fn copy_state(id: &str, found: &Value, binary: &str) -> Check {
    let Some(version) = found["version"].as_str() else {
        return skip("the plugin entry has no version. Run: claude plugin list");
    };
    if found["enabled"] != true {
        return fail(format!(
            "{id} {version} is installed but disabled. Run: claude plugin enable {id}"
        ));
    }
    // Anthropic's directory adds "-<commit>" to the version, and Claude Code updates that copy itself, after the binary.
    let number = update::parse(version.split('-').next().unwrap_or(version));
    if version == binary || id != update::PLUGIN && number <= update::parse(binary) {
        return ok(format!(
            "{id} {version} is installed and enabled in Claude Code"
        ));
    }
    if number > update::parse(binary) {
        return fail(format!(
            "plugin {version} is newer than binary {binary}. Update the binary: {}",
            crate::INSTALL
        ));
    }
    fail(format!(
        "plugin {version} does not match binary {binary}. Run: claude plugin update {}, then restart Claude Code",
        update::PLUGIN
    ))
}

fn settings_line(models: &[String], s: &extract::Settings) -> String {
    let word = |on| if on { "on" } else { "off" };
    let models = match models.is_empty() {
        true => String::new(),
        false => format!("model {}, ", models.join(" and ")),
    };
    format!(
        "{models}extraction {}, picks {}",
        word(s.extract),
        word(s.pick)
    )
}

fn settings(home: &Path) -> (Check, Option<extract::Settings>) {
    let path = home.join("extract.toml");
    if path.symlink_metadata().is_err() {
        return (
            ok("no extract.toml yet; the first session writes the default"),
            None,
        );
    }
    match extract::Settings::load(home) {
        Ok(s) => (
            ok(settings_line(std::slice::from_ref(&s.model), &s)),
            Some(s),
        ),
        Err(e) => (
            fail(format!(
                "{e}. Fix: set provider = \"claude-code\" in {}",
                path.display()
            )),
            None,
        ),
    }
}

fn login(env: &Env, needed: bool) -> Check {
    if !needed {
        return skip("extract.toml turns extraction and picks off, so nothing needs the login");
    }
    let Some(claude) = find(env.claude, env.path) else {
        return fail(
            "claude is not on PATH, and Monot calls it. Install Claude Code from https://code.claude.com, then run: claude auth login",
        );
    };
    match ask(&claude, &["auth", "status", "--json"], 10) {
        Ok(status) => login_state(&status),
        Err(why) => skip(format!("{why}. Run: claude auth status")),
    }
}

fn login_state(status: &Value) -> Check {
    match status["loggedIn"].as_bool() {
        Some(true) => ok(format!(
            "claude is logged in with {}",
            status["authMethod"].as_str().unwrap_or("an unknown method")
        )),
        Some(false) => fail("claude is not logged in. Run: claude auth login"),
        None => skip(
            "claude auth status --json printed a shape Monot does not know. Run: claude auth status",
        ),
    }
}

fn repo(env: &Env) -> Check {
    let Some(repo) = git::Repo::find(&env.cwd.to_string_lossy()) else {
        return ok("this folder is not a git repo, so there is no repo to check");
    };
    let branch = match repo.branch() {
        Ok(branch) => branch,
        Err(e) => return fail(format!("{}: cannot read HEAD: {e}", repo.identity)),
    };
    let record = match branch.as_deref() {
        None => "detached HEAD, so no handoff record".to_string(),
        Some(b) if !git::is_task(b) => {
            format!("branch {b} is trunk, which gets no handoff record by design")
        }
        Some(b)
            if record::dir(env.home, &repo.identity)
                .join(format!("{}.md", record::stem(b)))
                .is_file() =>
        {
            format!("branch {b} has a handoff record")
        }
        Some(b) => format!("branch {b} has no handoff record yet"),
    };
    let index_file = env.home.join("index.db");
    if !index_file.exists() {
        return ok(format!(
            "{}: {record}; no index yet, so no memories",
            repo.identity
        ));
    }
    let prefix = format!("{}/", repo.identity);
    let counted = index::open_for(env.home, env.user_home, Some(&repo))
        .and_then(|(ix, scopes)| ix.all(&scopes))
        .map(|all| {
            all.iter()
                .filter(|c| c.address.starts_with(&prefix))
                .count()
        });
    match counted {
        Ok(n) => ok(format!(
            "{}: {record}; {n} {}",
            repo.identity,
            if n == 1 { "memory" } else { "memories" }
        )),
        Err(e) => fail(format!(
            "cannot open the index: {e}. Fix: close other Claude Code sessions, or move {} away and Monot rebuilds it",
            index_file.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    /// A test's folder, removed when the test passes and kept when it fails.
    struct Scratch(PathBuf);

    impl std::ops::Deref for Scratch {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn scratch(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("monot-doctor-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn program(path: &Path) {
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn env<'a>(path: &'a OsStr, exe: &'a Path, home: &'a Path, cwd: &'a Path) -> Env<'a> {
        Env {
            path,
            exe,
            home,
            user_home: home,
            cwd,
            claude: "claude",
        }
    }

    #[test]
    fn binary_is_ok_when_path_finds_the_running_file() {
        let dir = scratch("binary-ok");
        program(&dir.join("monot"));
        let (state, text) = binary(&env(dir.as_os_str(), &dir.join("monot"), &dir, &dir));
        assert_eq!(state, State::Ok, "{text}");
        assert!(text.contains(&dir.join("monot").display().to_string()));
    }

    #[test]
    fn binary_fails_with_the_fix_when_path_has_no_monot() {
        let dir = scratch("binary-missing");
        let (state, text) = binary(&env(OsStr::new(""), &dir.join("monot"), &dir, &dir));
        assert_eq!(state, State::Fail);
        assert!(
            text.ends_with(&format!("export PATH=\"{}:$PATH\"", dir.display())),
            "{text}"
        );
    }

    #[test]
    fn binary_fails_with_both_paths_when_path_finds_another_file() {
        let (on_path, running) = (scratch("binary-other-a"), scratch("binary-other-b"));
        program(&on_path.join("monot"));
        program(&running.join("monot"));
        let (state, text) = binary(&env(
            on_path.as_os_str(),
            &running.join("monot"),
            &on_path,
            &on_path,
        ));
        assert_eq!(state, State::Fail);
        assert!(text.contains(&on_path.join("monot").display().to_string()));
        assert!(text.contains(&running.join("monot").display().to_string()));
    }

    #[test]
    fn plugin_state_judges_each_listing() {
        let listed = |entry: Value| {
            plugin_state(
                &json!([{"id": "other@x", "version": "9.9.9", "enabled": true}, entry]),
                "0.26.0",
            )
        };
        let state = |entry| listed(entry).0;
        assert_eq!(
            state(json!({"id": "monot@monot", "version": "0.26.0", "enabled": true})),
            State::Ok
        );
        assert_eq!(
            state(json!({"id": "monot@monot", "version": "0.26.0", "enabled": false})),
            State::Fail
        );
        assert_eq!(
            state(json!({"id": "monot@monot", "version": "0.25.0", "enabled": true})),
            State::Fail
        );
        assert!(
            listed(json!({"id": "monot@monot", "version": "0.25.0", "enabled": true}))
                .1
                .contains("claude plugin update monot@monot")
        );
        assert!(
            listed(json!({"id": "monot@monot", "version": "0.27.0", "enabled": true}))
                .1
                .contains("Update the binary")
        );
        assert!(
            listed(json!({"id": "monot@monot", "enabled": true}))
                .1
                .contains("no version")
        );
        assert_eq!(plugin_state(&json!([]), "0.26.0").0, State::Fail);
        assert!(
            plugin_state(&json!([]), "0.26.0")
                .1
                .contains("claude plugin install monot@monot")
        );
        assert_eq!(
            plugin_state(&json!({"plugins": []}), "0.26.0").0,
            State::Skip
        );
    }

    #[test]
    fn plugin_state_knows_a_copy_from_anthropics_directory() {
        let listed = |id: &str, version: &str, enabled: bool| {
            plugin_state(
                &json!([{"id": id, "version": version, "enabled": enabled}]),
                "0.26.0",
            )
        };
        let directory = "monot@anthropic-plugin-directory";
        let (state, text) = listed(directory, "0.26.0-9cadd78e8fcd", true);
        assert_eq!(state, State::Ok, "{text}");
        assert!(text.starts_with(directory), "{text}");
        assert_eq!(listed("monot@synced", "0.26.0", true).0, State::Ok);
        assert_eq!(
            listed(directory, "0.25.0-9cadd78e8fcd", true).0,
            State::Ok,
            "Claude Code updates this copy itself, after the binary"
        );
        let (state, text) = listed(directory, "0.27.0-9cadd78e8fcd", true);
        assert!(
            state == State::Fail && text.contains("Update the binary"),
            "{text}"
        );
        let (state, text) = listed("monot@synced", "0.26.0", false);
        assert!(
            state == State::Fail && text.ends_with("claude plugin enable monot@synced"),
            "{text}"
        );
    }

    #[test]
    fn plugin_state_prefers_the_enabled_entry() {
        let list = json!([
            {"id": "monot@monot", "version": "0.20.0", "enabled": false},
            {"id": "monot@monot", "version": "0.26.0", "enabled": true},
        ]);
        assert_eq!(plugin_state(&list, "0.26.0").0, State::Ok);
    }

    #[test]
    fn plugin_state_checks_every_enabled_copy() {
        let list = json!([
            {"id": "monot@anthropic-plugin-directory", "version": "0.26.0-9cadd78e8fcd", "enabled": true},
            {"id": "monot@monot", "version": "0.25.0", "enabled": true},
        ]);
        let (state, text) = plugin_state(&list, "0.26.0");
        assert!(
            state == State::Fail && text.contains("claude plugin update monot@monot"),
            "{text}"
        );
    }

    #[test]
    fn login_state_judges_each_status() {
        assert_eq!(
            login_state(&json!({"loggedIn": true, "authMethod": "claude.ai"})).0,
            State::Ok
        );
        let (state, text) = login_state(&json!({"loggedIn": false}));
        assert_eq!(
            (state, text.ends_with("claude auth login")),
            (State::Fail, true)
        );
        assert_eq!(login_state(&json!({})).0, State::Skip);
    }

    #[test]
    fn settings_reads_the_file_the_loader_reads() {
        let home = scratch("settings");
        let (state, text) = settings(&home).0;
        assert_eq!(state, State::Ok);
        assert!(text.contains("first session writes the default"));

        fs::write(
            home.join("extract.toml"),
            "provider = \"claude-code\"\npick = true\nextract = false\n",
        )
        .unwrap();
        let ((state, text), loaded) = settings(&home);
        assert_eq!(state, State::Ok);
        assert_eq!(text, "model claude-sonnet-5-5, extraction off, picks on");
        assert!(loaded.is_some());

        fs::write(home.join("extract.toml"), "provider = \"openai\"\n").unwrap();
        let ((state, text), loaded) = settings(&home);
        assert_eq!(state, State::Fail);
        assert!(
            text.starts_with("unknown provider openai in extract.toml"),
            "{text}"
        );
        assert!(loaded.is_none());
    }

    #[test]
    fn login_is_skipped_when_nothing_needs_it() {
        let dir = scratch("login-skip");
        let (state, text) = login(&env(OsStr::new(""), &dir, &dir, &dir), false);
        assert_eq!(state, State::Skip);
        assert!(text.contains("nothing needs the login"));
        assert_eq!(
            login(&env(OsStr::new(""), &dir, &dir, &dir), true).0,
            State::Fail
        );
    }

    #[test]
    fn a_claude_that_prints_no_json_is_skipped() {
        let dir = scratch("claude-silent");
        program(&dir.join("claude"));
        let env = env(dir.as_os_str(), &dir, &dir, &dir);
        assert_eq!(plugin(&env).0, State::Skip);
        assert_eq!(login(&env, true).0, State::Skip);
    }

    #[test]
    fn repo_reports_the_branch_and_its_record() {
        let root = scratch("repo");
        let (home, folder) = (root.join("home"), root.join("app"));
        fs::create_dir_all(folder.join(".git/refs/heads")).unwrap();
        fs::create_dir_all(folder.join(".git/objects")).unwrap();
        fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n",
        )
        .unwrap();
        let on = |branch: &str| {
            fs::write(
                folder.join(".git/HEAD"),
                format!("ref: refs/heads/{branch}\n"),
            )
            .unwrap()
        };
        let check = || repo(&env(OsStr::new(""), &folder, &home, &folder));

        assert!(
            repo(&env(OsStr::new(""), &root, &home, &root))
                .1
                .contains("not a git repo")
        );

        on("main");
        let (state, text) = check();
        assert_eq!(state, State::Ok);
        assert!(
            text.contains("trunk, which gets no handoff record by design"),
            "{text}"
        );
        assert!(text.contains("no index yet"), "{text}");

        on("fix/login");
        assert!(
            check()
                .1
                .contains("branch fix/login has no handoff record yet")
        );
        let records = home.join("repos/github.com/someone/app/handoffs");
        fs::create_dir_all(&records).unwrap();
        fs::write(
            records.join("fix--login.md"),
            "---\nbranch: fix/login\n---\n",
        )
        .unwrap();
        fs::write(
            home.join("repos/github.com/someone/app/note.md"),
            "---\nname: note\ndescription: a note\n---\nbody\n",
        )
        .unwrap();
        fs::write(home.join("index.db"), "").unwrap();
        let (state, text) = check();
        assert_eq!(state, State::Ok, "{text}");
        assert!(
            text.contains("branch fix/login has a handoff record; 1 memory"),
            "{text}"
        );
    }

    #[test]
    fn repo_fails_when_the_index_cannot_be_opened() {
        let root = scratch("repo-bad-index");
        let (home, folder) = (root.join("home"), root.join("app"));
        fs::create_dir_all(folder.join(".git/refs")).unwrap();
        fs::create_dir_all(folder.join(".git/objects")).unwrap();
        fs::write(folder.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("index.db"),
            "this is not a database, and it is long enough to read as a header\n".repeat(80),
        )
        .unwrap();
        let (state, text) = repo(&env(OsStr::new(""), &folder, &home, &folder));
        assert_eq!(state, State::Fail);
        assert!(text.contains("cannot open the index"), "{text}");
    }
}

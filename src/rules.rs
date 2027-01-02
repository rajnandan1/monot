//! A repo rule's `when` entries, and the showing of a rule that the start list left out, once a tool call touches them.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::index::{self, Candidate, Memory, Rank};

/// The most that one tool call adds.
const MAX_RULES: usize = 5;
const MAX_CHARS: usize = 2_000;

/// `file:<glob>` or `run:<first words>`, tidied, or None. A comma cannot stand inside the frontmatter's list.
pub fn entry(text: &str) -> Option<String> {
    let (kind, rest) = text.trim().split_once(':')?;
    if rest.contains([',', '\n']) {
        return None;
    }
    match kind {
        "file" => {
            let glob = rest.trim().trim_start_matches("./");
            let everything = glob.chars().all(|c| matches!(c, '*' | '/'));
            let outside = glob.starts_with(['/', '~']) || glob.split('/').any(|s| s == "..");
            (!everything && !outside).then(|| format!("file:{glob}"))
        }
        "run" => {
            let words = rest.split_whitespace().collect::<Vec<_>>().join(" ");
            (!words.is_empty()).then(|| format!("run:{words}"))
        }
        _ => None,
    }
}

fn entries_of(memory: &Memory, description: &str) -> Vec<String> {
    if memory.when.is_empty() { derived(&format!("{description}\n{}", memory.body)) } else { memory.when.clone() }
}

/// The entries of a rule without a `when` line: the repo paths that its text names, and its backticked commands, each as
/// its first two words and the plain words right after them.
fn derived(text: &str) -> Vec<String> {
    let paths = crate::turn::paths_in(text).into_iter().filter(|p| !p.starts_with(['/', '~']));
    let mut out: Vec<String> = paths.filter_map(|p| entry(&format!("file:{}", p.split(':').next()?))).collect();
    // Every second piece between backticks stands inside a pair.
    for code in text.split('`').skip(1).step_by(2) {
        let mut words = code.split_whitespace();
        if let (Some(first), Some(second)) = (words.next(), words.next())
            && first.starts_with(|c: char| c.is_ascii_alphabetic())
            && !first.contains(['/', ':', '='])
        {
            let plain = |w: &&str| {
                w.starts_with(|c: char| c.is_ascii_alphabetic()) && w.chars().all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
            };
            let rest: String = words.take_while(plain).map(|w| format!(" {w}")).collect();
            out.extend(entry(&format!("run:{first} {second}{rest}")));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The folders of the repo at `root` that a rule's text names outside its commands, also one that is gone from a top
/// folder that is still there.
fn folders_in(text: &str, root: &Path) -> Vec<String> {
    // Read, not asked for by name, because macOS finds `api` under the name `API`.
    let files = fs::read_dir(root).into_iter().flatten().flatten();
    let top: Vec<String> = files.filter(|f| f.path().is_dir()).map(|f| f.file_name().to_string_lossy().into_owned()).collect();
    let prose = text.split('`').enumerate().filter(|(i, part)| i % 2 == 0 || part.split_whitespace().count() == 1);
    prose
        .flat_map(|(_, part)| part.split(|c: char| c.is_whitespace() || "'\",;:()".contains(c)))
        .map(|w| w.trim_start_matches("./").trim_end_matches(['/', '.']))
        .filter(|w| {
            let (first, last) = (w.split('/').next().unwrap_or(""), w.rsplit('/').next().unwrap_or(""));
            let path = root.join(w);
            top.iter().any(|t| t == first) && !w.contains(['*', '<']) && (path.is_dir() || !path.exists() && !last.contains('.'))
        })
        .map(String::from)
        .collect()
}

/// Whether `text` fits `pattern`, where a star is any run of items. It backtracks to the last star only.
fn wild<P, T>(pattern: &[P], text: &[T], star: impl Fn(&P) -> bool, same: impl Fn(&P, &T) -> bool) -> bool {
    let (mut p, mut t, mut back) = (0, 0, None);
    while t < text.len() {
        if pattern.get(p).is_some_and(&star) {
            back = Some((p, t));
            p += 1;
        } else if pattern.get(p).is_some_and(|x| same(x, &text[t])) {
            p += 1;
            t += 1;
        } else if let Some((at, from)) = back {
            (p, t, back) = (at + 1, from + 1, Some((at, from + 1)));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(star)
}

/// The glob matches any end of `path` that starts at a folder, because a worktree inside the repo adds a prefix.
fn file_matches(glob: &str, path: &str) -> bool {
    let mut pattern: Vec<&str> = std::iter::once("**").chain(glob.split('/')).collect();
    if let Some(last) = pattern.last_mut().filter(|s| s.is_empty()) {
        *last = "**";
    }
    if pattern.last() == Some(&"**") {
        pattern.push("*");
    }
    let path: Vec<&str> = path.split('/').collect();
    let name = |p: &&str, s: &&str| wild(p.as_bytes(), s.as_bytes(), |&c| c == b'*', |a, b| a == b);
    wild(&pattern, &path, |&s| s == "**", name)
}

/// Whether a search of the folder `dir` can reach a file of `glob`, for a glob that covers a whole folder tree.
fn folder_matches(glob: &str, dir: &str) -> bool {
    let Some(tree) = glob.strip_suffix("**").or_else(|| glob.ends_with('/').then_some(glob)) else { return false };
    let folders = tree.split('/').filter(|s| !s.is_empty());
    let pattern: Vec<&str> = std::iter::once("**").chain(folders).chain(["**"]).collect();
    let dir: Vec<&str> = dir.split('/').collect();
    let name = |p: &&str, s: &&str| wild(p.as_bytes(), s.as_bytes(), |&c| c == b'*', |a, b| a == b);
    wild(&pattern, &dir, |&s| s == "**", name)
}

/// The folder that a Claude Code `Grep` or `Glob` searches: its path, then what its glob names before the first wildcard.
fn searched(input: &Value) -> Option<PathBuf> {
    let args = &input["tool_input"];
    let glob = match input["tool_name"].as_str()? {
        "Glob" => &args["pattern"],
        "Grep" => &args["glob"],
        _ => return None,
    };
    let dir = PathBuf::from(input["cwd"].as_str().unwrap_or("")).join(args["path"].as_str().unwrap_or(""));
    let glob = glob.as_str().unwrap_or("");
    let fixed = glob.split('/').take_while(|s| !s.contains(['*', '?', '[', '{']));
    Some(fixed.fold(dir, |dir, s| dir.join(s)))
}

fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Each command of a shell line as its words: cut at `&&`, `||`, `;`, `|`, `&`, brackets and new lines, without quotes,
/// redirect signs, comments, leading `NAME=value` words and here-document bodies.
pub(crate) fn commands(line: &str) -> Vec<Vec<String>> {
    let mut all: Vec<Vec<String>> = vec![];
    let (mut words, mut word) = (vec![], String::new());
    let (mut quote, mut wants_end, mut ends, mut before) = (None, false, Vec::<String>::new(), ' ');
    let mut chars = line.chars().chain(['\n']).peekable();
    while let Some(c) = chars.next() {
        let last = std::mem::replace(&mut before, c);
        if let Some(q) = quote {
            match c {
                _ if c == q => quote = None,
                '\\' if q == '"' => {
                    word.extend(chars.peek().filter(|n| !matches!(n, '$' | '`' | '"' | '\\' | '\n')).map(|_| '\\'));
                    word.extend(chars.next());
                }
                _ => word.push(c),
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '\\' => match chars.next() {
                // A joined line leaves what came before the backslash, so a `#` after it can still start a comment.
                Some('\n') => before = last,
                next => word.extend(next),
            },
            // A comment runs to the end of its line. The new line stays: it ends the command and starts a here-document.
            '#' if word.is_empty() && " \t\n;|&()<>".contains(last) => while chars.next_if(|&c| c != '\n').is_some() {},
            ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '(' | ')' | '<' | '>' => {
                if !word.is_empty() {
                    let done = std::mem::take(&mut word);
                    if std::mem::take(&mut wants_end) { ends.push(done) } else { words.push(done) }
                }
                match c {
                    '<' if chars.next_if_eq(&'<').is_some() => {
                        if chars.next_if_eq(&'<').is_none() {
                            chars.next_if_eq(&'-');
                            wants_end = true;
                        }
                    }
                    ' ' | '\t' | '\r' | '<' | '>' => {}
                    '&' if last == '>' || chars.peek() == Some(&'>') => {}
                    _ => {
                        let command: Vec<String> = words.drain(..).skip_while(|w: &String| assignment(w)).collect();
                        if !command.is_empty() {
                            all.push(command);
                        }
                        if matches!(c, '(' | ')') {
                            all.push(vec![c.to_string()]);
                        }
                        if c == '\n' {
                            for end in ends.drain(..) {
                                while chars.peek().is_some() {
                                    let body: String = chars.by_ref().take_while(|&c| c != '\n').collect();
                                    if body.trim() == end {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => word.push(c),
        }
    }
    all
}

fn of_repo(path: &Path, repo: &str) -> Option<crate::git::Repo> {
    crate::git::Repo::find(crate::git::clean(path).to_str()?).filter(|r| r.identity == repo)
}

/// Whether a `gh` command names another repo than `repo` with `-R` or `--repo`, so it does no work on this one.
fn another_repo(words: &[String], repo: &str) -> bool {
    let options = &words[..words.iter().position(|word| word == "--").unwrap_or(words.len())];
    let mut named = options.iter().enumerate().filter_map(|(i, word)| match word.as_str() {
        "-R" | "--repo" => options.get(i + 1).map(String::as_str),
        word => word.strip_prefix("--repo=").or_else(|| word.strip_prefix("-R")).map(|v| v.trim_start_matches('=')),
    });
    // A repo name has no space, which tells it from a title or a body that starts with the flag.
    let named = named.rfind(|v| v.contains('/') && !v.contains(char::is_whitespace));
    words[0] == "gh" && named.is_some_and(|v| !format!("/{repo}").ends_with(&format!("/{}", crate::git::normalize(v))))
}

/// The paths of one tool call, and its commands with the folder that each one runs in. Codex names a file only in a shell
/// command or an apply_patch.
fn touched(input: &Value, roots: &[PathBuf], repo: &str) -> (Vec<PathBuf>, Vec<(PathBuf, Vec<String>)>) {
    let cwd = PathBuf::from(input["cwd"].as_str().unwrap_or(""));
    let args = &input["tool_input"];
    let at = |dir: &Path, path: &str| match path.strip_prefix("~/") {
        Some(rest) => crate::user_home().join(rest),
        None => dir.join(path),
    };
    let named = ["file_path", "notebook_path", "path"].iter().filter_map(|k| args[*k].as_str());
    let mut paths: Vec<PathBuf> = named.map(|p| at(&cwd, p)).collect();
    let text = args["command"].as_str().unwrap_or("");
    let heads = ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "];
    let patched = text.lines().filter_map(|l| heads.iter().find_map(|head| l.strip_prefix(head)));
    paths.extend(patched.map(|p| at(&cwd, p.trim())));
    let mut ran = vec![];
    if input["tool_name"] != "apply_patch" {
        // None once a `cd` has left the repo for a folder that relative paths must not be read from.
        let (mut dir, mut outer) = (Some(cwd.clone()), vec![]);
        let under_home = |rest: &str| Some(crate::user_home().join(rest)).filter(|p| inside(p, roots).is_some() || of_repo(p, repo).is_some());
        for words in commands(text) {
            match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["("] => outer.push(dir.clone()),
                [")"] => dir = outer.pop().unwrap_or(dir),
                ["cd"] | ["cd", "~"] => dir = under_home(""),
                ["cd", "-"] => dir = None,
                ["cd", to] if !to.contains('$') => {
                    dir = match to.strip_prefix("~/") {
                        Some(rest) => under_home(rest),
                        None => Some(dir.unwrap_or_default().join(to)).filter(|p| p.is_absolute()),
                    }
                }
                _ if another_repo(&words, repo) => {}
                _ => {
                    let from = dir.clone().unwrap_or_default();
                    paths.extend(words.iter().filter(|w| !w.starts_with('-')).map(|w| at(&from, w)).filter(|p| p.is_absolute()));
                    ran.extend(dir.clone().map(|d| (d, words)));
                }
            }
        }
    }
    (paths, ran)
}

/// The path from the repo root (empty for the root), or None for a path outside it.
fn inside(path: &Path, roots: &[PathBuf]) -> Option<String> {
    let clean = crate::git::clean(path);
    let under = |p: &Path| roots.iter().find_map(|r| Some(p.strip_prefix(r).ok()?.to_string_lossy().into_owned()));
    under(&clean).or_else(|| under(&fs::canonicalize(&clean).ok()?))
}

fn folder() -> PathBuf {
    crate::home().join("sessions")
}

/// The checkout as it was found and as it resolves, because a tool call may name either.
fn roots(root: &Path) -> [PathBuf; 2] {
    [root.to_path_buf(), fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())]
}

/// Whether the session has a rule file. A fork under a new id has none yet.
pub fn armed(sid: &str) -> bool {
    folder().join(format!("{sid}.rules")).exists()
}

/// A new context: what was shown is forgotten, and the repo's rules that have entries go into the session's rule file.
/// `listed` says for each of `rules` whether the start list holds it, or a line that says the same.
pub fn arm(sid: &str, root: Option<&Path>, rules: &[(Memory, Candidate)], listed: &[bool]) -> crate::Result<()> {
    let own = format!("{sid}.");
    for file in fs::read_dir(folder()).into_iter().flatten().flatten() {
        let name = file.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&own) && name.ends_with(".shown") {
            let _ = fs::remove_file(file.path());
        }
    }
    let rows: Vec<Value> = rules
        .iter()
        .enumerate()
        .filter_map(|(i, (m, c))| {
            let when = entries_of(m, &c.description);
            let by = match m.by {
                Rank::You => "you",
                Rank::Brief => "brief",
                Rank::Unknown => "",
            };
            (!when.is_empty())
                .then(|| json!({"address": c.address, "description": c.description, "when": when, "by": by, "listed": listed.get(i) == Some(&true)}))
        })
        .collect();
    let file = folder().join(format!("{sid}.rules"));
    match root.filter(|_| !rows.is_empty()) {
        Some(root) => {
            crate::write_atomic(&file, &json!({"roots": roots(root), "rules": rows}).to_string())?;
        }
        None => {
            let _ = fs::remove_file(file);
        }
    }
    Ok(())
}

/// As `index::flag_note`, read from `flags.jsonl`, so that the tool hook opens no index.
fn flagged(address: &str, file: &Path) -> bool {
    let changed = fs::metadata(file).and_then(|m| m.modified()).ok();
    let changed = changed.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    let now = crate::now_ms() as i64;
    fs::read_to_string(crate::home().join("flags.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .any(|v| v["address"] == address && v["at"].as_i64().is_some_and(|at| index::flag_holds(at, changed, now)))
}

/// The text of the rules that this tool call brings, and its log line. The main conversation gets the rules that the
/// start list left out, and a subagent, which never saw the list, gets all. Of parallel calls, the one that creates a
/// rule's `.shown` file shows it.
pub fn due(input: &Value, sid: &str) -> Option<(String, Value)> {
    let file = folder().join(format!("{sid}.rules"));
    let list: Value = serde_json::from_str(&fs::read_to_string(&file).ok()?).ok()?;
    // The sweep removes session files that are a week old, and this one is written once per context.
    let _ = fs::File::options().write(true).open(&file).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    let agent = &input["agent_id"];
    let context = if agent.is_null() { "main" } else { agent.as_str().filter(|a| crate::plain(a))? };
    let start: Vec<PathBuf> = list["roots"].as_array()?.iter().filter_map(|r| r.as_str().map(PathBuf::from)).collect();
    let rules = list["rules"].as_array()?;
    // Each address starts with the repo identity, because the file holds this repo's rules only.
    let (repo, _) = rules.first()?["address"].as_str()?.rsplit_once('/')?;
    let (paths, ran) = touched(input, &start, repo);
    let first = start.first()?;
    let mut asked = HashMap::new();
    // The path from the top of the worktree of this repo that holds it, and that top. The nearest `.git` decides outside the
    // start folder, so another repo stays out even below a worktree. One lookup for each, because a lookup can start `git`.
    let mut below = |path: &Path| {
        if let Some(rest) = inside(path, &start) {
            return Some((rest, first.clone()));
        }
        let clean = crate::git::clean(path);
        let top = clean.ancestors().find(|a| a.join(".git").exists())?.to_path_buf();
        let ours = *asked.entry(top.clone()).or_insert_with(|| of_repo(&top, repo).is_some());
        inside(path, &roots(&top)).filter(|_| ours).map(|rest| (rest, top))
    };
    let files: Vec<String> = paths.iter().filter_map(|p| Some(below(p)?.0)).filter(|rest| !rest.is_empty()).collect();
    let dir = searched(input).and_then(|d| Some(below(&d)?.0));
    let ran: Vec<_> = ran.into_iter().filter_map(|(dir, words)| Some((below(&dir)?, words))).collect();
    let near = |dir: &str, root: &Path, folders: &[String]| {
        // A worktree inside the repo has a top folder of its own.
        let top = Path::new(dir).ancestors().find(|a| root.join(a).join(".git").exists()).unwrap_or(Path::new(""));
        let dir = Path::new(dir).strip_prefix(top).unwrap_or(Path::new(dir));
        folders.iter().any(|f| Path::new(f).starts_with(dir) || dir.starts_with(f))
    };
    // A command of two words, such as `make test`, does other work in each folder, so it counts only at, in or above a folder
    // that `text` names in its worktree, when it names any. A longer one names its own target.
    let matches = |entry: &str, text: Option<&str>| match entry.split_once(':') {
        Some(("file", glob)) => files.iter().any(|f| file_matches(glob, f)) || dir.as_ref().is_some_and(|d| folder_matches(glob, d)),
        Some(("run", first)) => {
            let first: Vec<&str> = first.split(' ').collect();
            ran.iter().any(|((dir, root), words)| {
                let in_folder = |text| {
                    let folders = folders_in(text, root);
                    folders.is_empty() || near(dir, root, &folders)
                };
                words.len() >= first.len()
                    && words.iter().zip(&first).all(|(a, b)| a == b)
                    && (first.len() > 2 || text.is_none_or(in_folder))
            })
        }
        _ => false,
    };

    let (mut lines, mut memories, mut entries, mut size) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for rule in rules {
        if lines.len() == MAX_RULES {
            break;
        }
        if agent.is_null() && rule["listed"] == true {
            continue;
        }
        let when = rule["when"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let Some(address) = rule["address"].as_str().filter(|_| when.clone().any(|e| matches(e, None))) else {
            continue;
        };
        let claim = folder().join(format!("{sid}.{context}.{}.shown", address.rsplit('/').next().unwrap_or_default()));
        let file = crate::home().join("repos").join(format!("{address}.md"));
        if claim.exists() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&file) else { continue };
        if flagged(address, &file) {
            continue;
        }
        let memory = index::parse(&text);
        // The rule file holds the entries of the session's start, and the rule may name other work now.
        let current = entries_of(&memory, &memory.description);
        let text = memory.when.is_empty().then(|| format!("{}\n{}", memory.description, memory.body));
        let Some(hit) = when.clone().find(|e| matches(e, text.as_deref()) && current.iter().any(|c| c == e)) else { continue };
        let (whose, yields) = match memory.by {
            Rank::You => ("the user's rule", ""),
            _ => ("a rule", " Where it disagrees with a rule in the user's own words, the user's rule wins."),
        };
        let line = format!(
            "Monot: {whose} for this repo, for work on `{}`: {}. Follow it now and for the rest of this session, also in \
             what you changed before you saw this.{yields} ({address})",
            hit.split_once(':').map_or(hit, |(_, v)| v),
            memory.description.trim_end_matches('.'),
        );
        let line: String = line.chars().take(MAX_CHARS).collect();
        let chars = line.chars().count() + usize::from(!lines.is_empty());
        if size + chars > MAX_CHARS {
            break;
        }
        if fs::File::create_new(&claim).is_err() {
            continue;
        }
        size += chars;
        lines.push(line);
        memories.push(address.to_string());
        entries.push(hit.to_string());
    }
    if lines.is_empty() {
        return None;
    }
    // The main conversation holds these now, so no prompt and no pick gives them again.
    if agent.is_null()
        && let Ok((_lock, mut s)) = crate::load_session(sid)
    {
        memories.iter().for_each(|address| crate::see(&mut s, address));
        let _ = crate::save_session(sid, &s);
    }
    let line = json!({"event": "rule", "session": sid, "agent": !agent.is_null(), "memories": memories, "entries": entries,
                      "chars": size});
    Some((lines.join("\n"), line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glob_keeps_a_star_inside_one_folder() {
        for (glob, path, hit) in [
            ("web/**", "web/a.js", true),
            ("web/**", "web/pages/a.js", true),
            ("web/**", "trees/one/web/a.js", true),
            ("web/**", "web", false),
            ("web/**", "website/a.js", false),
            ("web/", "web/a.js", true),
            ("web/*.js", "web/a.js", true),
            ("web/*.js", "web/pages/a.js", false),
            ("web/**/*.js", "web/a.js", true),
            ("web/**/*.js", "web/pages/deep/a.js", true),
            ("*.sql", "db/schema.sql", true),
            ("*.sql", "db/schema.sqlite", false),
            ("db/schema.sql", "db/schema.sql", true),
            ("db/schema.sql", "mydb/schema.sql", false),
            ("a*b*c", "aXXbYbZc", true),
            ("a*b*c", "aXXbYbZ", false),
        ] {
            assert_eq!(file_matches(glob, path), hit, "{glob} {path}");
        }
        let started = std::time::Instant::now();
        assert!(!file_matches(&format!("{}x", "**/a/".repeat(8)), &format!("{}b", "a/".repeat(48))));
        assert!(started.elapsed().as_secs() < 1, "the time grows with the glob times the path, not as their power");
    }

    #[test]
    fn a_comment_is_not_part_of_a_command() {
        let cut = |line: &str| commands(line).iter().map(|c| c.join(" ")).collect::<Vec<_>>();
        assert_eq!(cut("# Let's format the code\ncargo fmt"), ["cargo fmt"]);
        assert_eq!(cut("cargo test # don't stop\ncargo fmt"), ["cargo test", "cargo fmt"]);
        assert_eq!(cut("ls;# don't\n(# don't\npwd)&&# don't\n\t# don't\nmake"), ["ls", "(", "pwd", ")", "make"]);
        assert_eq!(cut("cargo build && \\\n# don't\nmake"), ["cargo build", "make"]);
        assert_eq!(cut("cat <<EOF # don't\ncargo fmt\nEOF\npwd"), ["cat", "pwd"]);
        assert_eq!(cut("cat <<EOF\n# don't\nEOF\ncargo fmt"), ["cat", "cargo fmt"]);
        assert_eq!(cut("echo a#b $# ${#name}; ls"), ["echo a#b $# ${#name}", "ls"]);
        assert_eq!(cut(r#"echo "fix #12" \#x; ls"#), ["echo fix #12 #x", "ls"]);
        assert_eq!(cut(r"echo a\ #b; echo ''#c; ls"), ["echo a #b", "echo #c", "ls"]);
        assert_eq!(cut("echo a\r#; ls"), ["echo a #", "ls"], "a carriage return ends no word in a shell");
    }

    #[test]
    fn a_shell_line_is_cut_into_commands() {
        let cut = |line: &str| commands(line).iter().map(|c| c.join(" ")).collect::<Vec<_>>();
        assert_eq!(cut("cd web && A=1 B='x y' npm test || echo no; ls|wc -l &\nmake"), ["cd web", "npm test", "echo no", "ls", "wc -l", "make"]);
        assert_eq!(cut("cat >web/a.js <<-'EOF' 2>&1\ncargo fmt\n\tEOF\necho \"a; b\" (c)"), ["cat web/a.js 2 1", "echo a; b", "(", "c", ")"]);
        assert_eq!(cut("grep x <<< web/a.js"), ["grep x web/a.js"]);
        assert_eq!(cut(r#"grep "a\.b \"c\" \$d""#), [r#"grep a\.b "c" $d"#], "in double quotes a backslash stays before a plain character");
    }

    #[test]
    fn entries_are_tidied_and_derived_from_a_rules_text() {
        assert_eq!(entry(" file:./web/** ").unwrap(), "file:web/**");
        assert_eq!(entry("run: cargo   fmt").unwrap(), "run:cargo fmt");
        for bad in ["web/**", "file:", "file:**", "file:**/**", "file:*", "file:**/*", "file:*/**", "file:***", "file:/etc/x", "file:~/x", "file:a/../b", "run: ", "read:x", "run:a,b"] {
            assert_eq!(entry(bad), None, "{bad}");
        }
        let text = "Edit src/web/routes.rs:12, not ~/notes/a.md. Run `make routes --all`, `by: you`, `src/x.sh -v` and `pnpm`.";
        assert_eq!(derived(text), ["file:src/web/routes.rs", "file:src/x.sh", "run:make routes"]);
        for (code, run) in [
            ("gh workflow run pages.yml --ref main", "gh workflow run pages.yml"),
            ("gh pr view <n> --json state", "gh pr view"),
            ("make -C web test", "make -C web test"),
            ("make lint && make test", "make lint"),
            ("cargo test -p web", "cargo test"),
            ("npm test --silent", "npm test"),
            ("app db copy users nightly --dry-run", "app db copy users nightly"),
        ] {
            assert_eq!(derived(&format!("Run `{code}`.")), [format!("run:{run}")], "{code}");
        }
    }
}

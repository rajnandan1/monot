//! A grep of past transcripts by the assistant brings the memories that hold the words it looks for.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Value, json};

use crate::{codex, extract, git, index, pick, rules};

/// Where the coding agents keep their transcripts.
const STORES: [&str; 4] = [
    "opencode/opencode.db",
    ".claude/projects",
    ".codex/sessions",
    ".codex/archived_sessions",
];
/// Long options that do so in rg only.
const RG_VALUED: [&str; 5] = ["color", "colors", "encoding", "ignore-file", "max-filesize"];
const MAX_WORDS: usize = 8;
const PROGRAMS: [&str; 6] = ["grep", "egrep", "fgrep", "zgrep", "zstdgrep", "rg"];
/// Long options of grep and rg that take the next word as their value.
const VALUED: [&str; 16] = [
    "after-context",
    "before-context",
    "context",
    "max-count",
    "max-columns",
    "max-depth",
    "threads",
    "glob",
    "iglob",
    "type",
    "type-not",
    "include",
    "exclude",
    "exclude-dir",
    "replace",
    "sort",
];

/// The regex signs that stand for text a memory cannot hold as it is, or one escaped character.
static SIGNS: LazyLock<Regex> = LazyLock::new(|| {
    let count = r"(?:\\?[*+?]|\\?\{[\d,]+\\?\})";
    let class = r"\\[bBsSwWdDn<>]|\[[^\]]+\]";
    let signs = format!(
        r"\(\?(?:[a-zA-Z]+\)|[a-zA-Z]*:|P?<\w+>)|(?:{class}){count}*|\.{count}+|\\?\{{[\d,]+\\?\}}|\\(.)"
    );
    Regex::new(&signs).unwrap()
});

/// The memories for this tool call and its log line. A grep that finds none is logged here.
pub fn due(input: &Value, sid: &str, started: u128) -> crate::Result<Option<(String, Value)>> {
    if !input["agent_id"].is_null()
        || input["is_interrupt"] == true
        || input["tool_name"] == "apply_patch"
    {
        return Ok(None);
    }
    let words = words(input, sid);
    if words.is_empty() {
        return Ok(None);
    }
    let query = words
        .iter()
        .map(|w| format!("`{w}`"))
        .collect::<Vec<_>>()
        .join(" ");
    let (_lock, mut s) = crate::load_session(sid)?;
    let mut sorted = words.clone();
    sorted.sort();
    let asked = json!(crate::fnv(&sorted.join("\n")));
    let mut earlier = s["grepped"].as_array().cloned().unwrap_or_default();
    if earlier.contains(&asked) {
        return Ok(None);
    }
    earlier.push(asked);
    s["grepped"] = json!(earlier);

    let repo = git::Repo::find(input["cwd"].as_str().unwrap_or(""));
    let demote = extract::demote_on(&extract::settings_text(&crate::home()));
    let holds = |c: &index::Candidate| index::holds(c, &words);
    let (addresses, lines, mut line) = crate::level2(&query, repo.as_ref(), sid, &s, demote, Some(&holds))?;
    // The turn's tool input holds what the search held, so the used signal would take the search itself for a use. The
    // count reads the other identifiers only, under a key that a line of an older version does not have.
    let searched = format!("{}\n{}", input["tool_input"], words.join("\n")).to_lowercase();
    let held = |text: &str| searched.contains(&text.trim_matches(['`', '.']).to_lowercase());
    let mut unsearched = line.as_object_mut().and_then(|l| l.remove("identifiers")).unwrap_or_default();
    for (address, list) in unsearched.as_object_mut().into_iter().flatten() {
        // The turn names the file in the search itself, so nothing can judge this match.
        let named = held(address.rsplit('/').next().unwrap_or(""));
        if let Some(list) = list.as_array_mut() {
            list.retain(|id| !named && id.as_str().is_some_and(|id| !held(id)));
        }
    }
    line["unsearched"] = unsearched;
    addresses.iter().for_each(|a| crate::see(&mut s, a));
    crate::save_session(sid, &s)?;

    let text = format!("{}\n{}", crate::said(index::FRAME), lines);
    line["event"] = json!("grep_match");
    line["session"] = json!(sid);
    line["prompt_id"] = json!(pick::prompt_id(input));
    line["memories"] = json!(addresses);
    line["words"] = json!(words.len());
    if lines.is_empty() {
        line["chars"] = json!(0);
        line["ms"] = json!(crate::now_ms() - started);
        crate::log(line);
        return Ok(None);
    }
    line["chars"] = json!(text.chars().count());
    Ok(Some((text, line)))
}

/// The plain words that the call looks for in transcripts other than the session's own, each once.
fn words(input: &Value, sid: &str) -> Vec<String> {
    let text = |key: &str| input["tool_input"][key].as_str().unwrap_or("");
    let home = crate::user_home();
    let codex_home = codex::home(&home).to_string_lossy().into_owned();
    let short_home = codex_home.replacen(&*home.to_string_lossy(), "~", 1);
    // Claude Code's built-in memory lies beside its transcripts.
    let past = |path: &str| {
        let path = ["${CODEX_HOME}", "$CODEX_HOME", &codex_home, &short_home]
            .iter()
            .fold(path.to_string(), |p, home| p.replace(home, ".codex"));
        STORES.iter().any(|s| path.contains(s)) && !path.contains(sid) && !path.contains("/memory")
    };
    let mut found = vec![];
    if input["tool_name"] == "Grep" {
        if past(text("path")) && !only(text("glob"), sid) {
            found = plain(text("pattern"), false);
        }
    } else if text("command")
        .split(|c: char| c.is_whitespace() || "|;&()<>".contains(c))
        .any(past)
    {
        let (mut inside, mut listed) = (false, false);
        for command in rules::commands(text("command")) {
            let first = program(&command[0]);
            if command.iter().any(|w| past(w)) {
                listed = ["ls", "find"].contains(&first);
            } else if first == "xargs"
                || !PROGRAMS.contains(&first) && command.iter().any(|w| w.contains('$'))
            {
                listed = false;
            }
            if first == "cd" {
                inside = command.get(1).is_some_and(|to| past(to));
            } else if let Some(search) = search(&command, sid) {
                // The line names a past transcript, so a search of a pipe or a variable reads that.
                let reads = |f: &String| {
                    past(f)
                        || f.contains(['$', '{'])
                        || inside && !f.starts_with(['/', '~']) && !f.contains(sid)
                };
                // A list of files piped into grep itself is a search of their names.
                let names = listed && PROGRAMS.contains(&first);
                if search.files.is_empty() && !names || search.files.iter().any(reads) {
                    let literal = search.literal;
                    found.extend(search.patterns.iter().flat_map(|p| plain(p, literal)));
                }
            }
        }
    }
    let mut out: Vec<String> = vec![];
    for word in found {
        if !out.contains(&word) {
            out.push(word);
        }
    }
    out.truncate(MAX_WORDS);
    out
}

/// Whether a file filter lets only the session's own transcript through.
fn only(glob: &str, sid: &str) -> bool {
    glob.contains(sid) && !glob.starts_with('!')
}

/// The name of a program that may come with its path.
fn program(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// What one grep or rg command looks for, and the files it names.
struct Search {
    patterns: Vec<String>,
    literal: bool,
    files: Vec<String>,
}

/// None for a command that runs neither, leaves out the lines with its pattern, or reads only the session's own transcript.
fn search(command: &[String], sid: &str) -> Option<Search> {
    let at = command
        .iter()
        .position(|w| PROGRAMS.contains(&program(w)))?;
    if ["echo", "printf"].contains(&command[0].as_str()) {
        return None;
    }
    let name = program(&command[at]);
    let rg = name == "rg";
    let valued = if rg { "ABCmgtTjMr" } else { "ABCm" };
    let (mut patterns, mut rest, mut given) = (vec![], vec![], false);
    let mut literal = name == "fgrep";
    let mut args = command[at + 1..].iter().cloned();
    while let Some(arg) = args.next() {
        if arg == "--" {
            rest.extend(args.by_ref());
        } else if let Some(long) = arg.strip_prefix("--") {
            let (option, value) = match long.split_once('=') {
                Some((option, value)) => (option, Some(value.to_string())),
                None => (long, None),
            };
            match option {
                "invert-match" | "files" => return None,
                "fixed-strings" => literal = true,
                "regexp" => {
                    given = true;
                    patterns.extend(value.or_else(|| args.next()));
                }
                "file" => {
                    given = true;
                    value.or_else(|| args.next());
                }
                _ if VALUED.contains(&option) || rg && RG_VALUED.contains(&option) => {
                    let value = value.or_else(|| args.next()).unwrap_or_default();
                    if ["glob", "iglob", "include"].contains(&option) && only(&value, sid) {
                        return None;
                    }
                }
                _ => {}
            }
        } else if let Some(flags) = arg.strip_prefix('-') {
            for (i, flag) in flags.char_indices() {
                match flag {
                    'v' => return None,
                    'F' => literal = true,
                    _ if flag == 'e' || flag == 'f' || valued.contains(flag) => {
                        let after = &flags[i + 1..];
                        let value = if after.is_empty() {
                            args.next()
                        } else {
                            Some(after.to_string())
                        };
                        given |= flag == 'e' || flag == 'f';
                        if flag == 'e' {
                            patterns.extend(value);
                        } else if flag == 'g' && value.is_some_and(|v| only(&v, sid)) {
                            return None;
                        }
                        break;
                    }
                    _ => {}
                }
            }
        } else {
            rest.push(arg);
        }
    }
    if !given && !rest.is_empty() {
        patterns.push(rest.remove(0));
    }
    // `2>/dev/null` leaves these two words.
    rest.retain(|f| f != "/dev/null" && !f.chars().all(|c| c.is_ascii_digit()));
    Some(Search {
        patterns,
        literal,
        files: rest,
    })
}

/// A pattern cut at its regex signs, without the pieces that only match a transcript's JSON.
fn plain(pattern: &str, literal: bool) -> Vec<String> {
    let text = SIGNS.replace_all(pattern, |c: &Captures| {
        c.get(1).map_or("|", |escaped| escaped.as_str()).to_string()
    });
    let pieces: Vec<&str> = if literal {
        vec![pattern]
    } else {
        text.split(['|', '(', ')', '^', '$', '*', '+', '?'])
            .collect()
    };
    pieces
        .iter()
        .map(|piece| {
            piece
                .trim()
                .trim_matches(['"', '\''])
                .trim()
                .replace('`', "")
        })
        .filter(|w| {
            w.chars().count() > 2
                && !w.contains("\":")
                && !w.contains(":\"")
                && w.contains(|c: char| c.is_alphabetic())
        })
        .collect()
}

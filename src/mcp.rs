use crate::{git, history, index, record, scan, stats};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{ServiceExt, schemars, tool, tool_router, transport::stdio};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

const DEFAULT_K: usize = 5;
const MAX_K: usize = 20;
const DESCRIPTION_CHARS: usize = 150;
const TAIL_BYTES: u64 = 64 * 1024;
const NOTE_CHARS: usize = 300;

#[derive(Deserialize, schemars::JsonSchema)]
struct RecallParams {
    /// Words to search for, or a memory's address to read that whole memory.
    query: String,
    /// How many memories to return, 1 to 20; 5 when left out.
    k: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct RememberParams {
    /// The fact, in plain Markdown: what, why, when, and the identifiers it needs.
    text: String,
    /// At most 150 characters: the fact itself, with its main identifier.
    description: String,
    /// decision, preference, pointer, state or gotcha.
    #[serde(rename = "type")]
    kind: String,
    /// `repo` for this repository, `global` for every repository.
    scope: String,
    /// A kebab-case file name, which becomes the memory's address; made from the text when left out.
    name: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ForgetParams {
    /// The memory's address, as a recalled line shows it.
    id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct FlagParams {
    /// The memory's address, as a recalled line shows it.
    address: String,
    /// At most 300 characters: what is wrong and what is true now, such as "X is now Y".
    note: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct HistoryParams {
    /// Words to search for in the turns of past sessions. Leave it out to read one session or to list sessions.
    query: Option<String>,
    /// A session id, as a search hit, the list or a memory's `source` line shows it.
    session: Option<String>,
    /// The first turn to read; 0 when left out.
    from: Option<usize>,
    /// The last turn to read; the session's last turn when left out.
    to: Option<usize>,
    /// How many characters of the turn `from` to pass over, as a search hit or a cut read gives it.
    skip: Option<usize>,
    /// A time such as 2026-01-10T08:00:01Z, as a memory's `source` line shows it: the read ends at the turn of that time.
    at: Option<String>,
    /// True to search or list the sessions of every repository, not only this one.
    all: Option<bool>,
    /// How many hits or sessions to return, 1 to 20; 5 hits or 10 sessions when left out.
    k: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct StatsParams {
    /// The first local day, YYYY-MM-DD; 6 days before `to` when left out.
    from: Option<String>,
    /// The last local day, YYYY-MM-DD; today when left out.
    to: Option<String>,
    /// True adds the memories used most and those delivered 5 or more times and never used, over every logged day.
    memories: Option<bool>,
}

/// Monot's six tools, served over stdio (ticket 18: `monot mcp`).
#[derive(Clone)]
pub struct Server {
    home: PathBuf,
    user_home: PathBuf,
    cwd: String,
    session: String,
}

pub(crate) enum Kind {
    Fact,
    Builtin,
    Handoff,
}

#[tool_router(server_handler)]
impl Server {
    #[tool(
        description = "Search Monot's memories for this repository and the global ones, or read one whole memory by its address. Use it for \"what did we decide about X\" and to expand a recalled line. A whole memory has a `source` line with the session id and the time that it came from; `history` reads the turns of that session."
    )]
    fn recall(&self, Parameters(p): Parameters<RecallParams>) -> Result<String, String> {
        let query = p.query.trim();
        if let Some((path, _)) = file_of(query, &self.home, &self.user_home)
            && path.is_file()
        {
            let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
            self.log("recall", json!({"address": query}));
            return Ok(format!("{}\n\n{text}", path.display()));
        }
        let repo = self.repo();
        let (ix, scopes) =
            index::open_for(&self.home, &self.user_home, repo.as_ref()).map_err(|e| e.to_string())?;
        let k = p.k.unwrap_or(DEFAULT_K).clamp(1, MAX_K);
        let found = ix
            .search(&index::terms(query), &scopes, k)
            .map_err(|e| e.to_string())?;
        let addresses: Vec<&str> = found.iter().map(|c| c.address.as_str()).collect();
        self.log(
            "recall",
            json!({"query_hash": crate::fnv(query), "addresses": addresses}),
        );
        if found.is_empty() {
            return Ok("No memory matches.".into());
        }
        Ok(found.iter().map(|c| index::line(c, 0)).collect::<Vec<_>>().join("\n"))
    }

    #[tool(
        description = "Store one fact for later sessions, as a Markdown memory file. Use it when the user says \"remember this\". A description or text that holds a secret is refused."
    )]
    fn remember(&self, Parameters(p): Parameters<RememberParams>) -> Result<String, String> {
        if !index::KINDS.contains(&p.kind.as_str()) {
            return Err(format!("type must be one of {}", index::KINDS.join(", ")));
        }
        let text = p.text.trim();
        if text.is_empty() {
            return Err("text is empty".into());
        }
        let description = index::squash(&p.description);
        let n = description.chars().count();
        if n == 0 {
            return Err("description is empty".into());
        }
        if n > DESCRIPTION_CHARS {
            return Err(format!("description is {n} characters; the limit is {DESCRIPTION_CHARS}"));
        }
        let (dir, scope) = match p.scope.as_str() {
            "global" => (self.home.join("global"), "global".to_string()),
            "repo" => {
                let repo = self.repo().ok_or("no git repository here; use scope global")?;
                (self.home.join("repos").join(&repo.identity), repo.identity)
            }
            _ => return Err("scope must be repo or global".into()),
        };
        let (_, rules) = scan::Scanner::new().redact(&format!("{description}\n{text}"));
        if let Some(rule) = rules.first() {
            self.log("remember", json!({"dropped": rule}));
            return Err(format!(
                "not stored: the description or text holds a secret (secret scan rule {rule}); rotate it"
            ));
        }
        let stem = index::free_stem(
            &dir,
            &index::name_of(
                p.name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(text),
            ),
        );
        let now = crate::now_ms();
        let file = index::render(&index::Memory {
            name: stem.clone(),
            description,
            expires: if p.kind == "state" {
                index::expires_from((now / 1000) as u64)
            } else {
                String::new()
            },
            kind: p.kind,
            scope: scope.clone(),
            source: format!("{} {}", self.session, record::iso_ms(now)),
            updated: String::new(),
            body: text.to_string(),
        });
        let path = dir.join(format!("{stem}.md"));
        crate::write_atomic(&path, &file).map_err(|e| e.to_string())?;
        let address = format!("{scope}/{stem}");
        self.log("remember", json!({"address": address}));
        Ok(format!("Stored as {address} ({})", path.display()))
    }

    #[tool(
        description = "Delete one of Monot's own memories by its address. Claude Code's memory files and handoff records are not deleted here."
    )]
    fn forget(&self, Parameters(p): Parameters<ForgetParams>) -> Result<String, String> {
        let address = p.id.trim();
        let (path, kind) = file_of(address, &self.home, &self.user_home)
            .ok_or_else(|| format!("{address} is not a memory address"))?;
        match kind {
            Kind::Builtin => {
                return Err(format!(
                    "{address} is a Claude Code memory file, not Monot's: edit or delete {} yourself",
                    path.display()
                ));
            }
            Kind::Handoff => {
                return Err(format!(
                    "{address} is a handoff record: it retires by itself after 7 idle days, or delete {} yourself",
                    path.display()
                ));
            }
            Kind::Fact => {}
        }
        if !path.is_file() {
            return Err(format!("no memory at {address}"));
        }
        fs::remove_file(&path).map_err(|e| e.to_string())?;
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let copies = replaced_copies(&path, &stem)
            .into_iter()
            .filter(|c| fs::remove_file(c).is_ok())
            .count();
        self.log("forget", json!({"address": address, "replaced": copies}));
        Ok(match copies {
            0 => format!("Forgot {address} ({})", path.display()),
            n => format!(
                "Forgot {address} ({}) and {n} replaced copies",
                path.display()
            ),
        })
    }

    #[tool(
        description = "Report that a memory Monot injected or picked is wrong or out of date, by its address, with a short note on what is true now. Monot stops injecting and picking it, and the next extraction run rewrites it from the note. Use forget when the whole memory should go."
    )]
    fn flag(&self, Parameters(p): Parameters<FlagParams>) -> Result<String, String> {
        let address = p.address.trim();
        let (path, kind) = file_of(address, &self.home, &self.user_home)
            .ok_or_else(|| format!("{address} is not a memory address"))?;
        if matches!(kind, Kind::Handoff) {
            return Err(format!(
                "{address} is a handoff record: the next turn on its branch rewrites it, or edit {} yourself",
                path.display()
            ));
        }
        if !path.is_file() {
            return Err(format!("no memory at {address}"));
        }
        let note = index::squash(&p.note);
        let n = note.chars().count();
        if n == 0 {
            return Err("note is empty".into());
        }
        if n > NOTE_CHARS {
            return Err(format!("note is {n} characters; the limit is {NOTE_CHARS}"));
        }
        let (note, rules) = scan::Scanner::new().redact(&note);
        for rule in &rules {
            crate::log(json!({"event": "redacted", "session": self.session, "rule": rule, "section": "flag"}));
        }
        let at = crate::now_ms() as i64;
        let line = json!({"address": address, "note": note, "session": self.session, "at": at});
        fs::create_dir_all(&self.home)
            .and_then(|()| fs::OpenOptions::new().create(true).append(true).open(self.home.join("flags.jsonl")))
            .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
            .map_err(|e| e.to_string())?;
        index::Index::open(&self.home)
            .and_then(|ix| ix.flag(address, at, &note))
            .map_err(|e| e.to_string())?;
        self.log("flag", json!({"address": address}));
        Ok(match kind {
            Kind::Fact if !address.starts_with("global/") => format!(
                "Flagged {address}: Monot stops injecting and picking it until extraction rewrites it from the note, or for 14 days."
            ),
            _ => format!(
                "Flagged {address}: Monot stops injecting and picking it for 14 days or until its file changes. Extraction never rewrites it, so fix {} yourself if the note should last.",
                path.display()
            ),
        })
    }

    #[tool(
        description = "How Monot performed, as counts per day: prompts, injections, picks, pushes, facts, cost and hook time, then cost per used memory, added tokens and a split by model. With memories, also the memories used most and those never used. Use when the user asks how Monot did, helped or cost on a day or over a range of days."
    )]
    fn stats(&self, Parameters(p): Parameters<StatsParams>) -> Result<String, String> {
        let text = stats::show(p.from.as_deref(), p.to.as_deref(), p.memories.unwrap_or(false))?;
        self.log("stats", json!({}));
        Ok(text)
    }

    #[tool(
        description = "Search and read the turns of past Claude Code sessions, for when a memory is too short to answer. With `query`: the best turns of this repository's sessions, or of one `session`, each with its session id, turn number, time, branch and a snippet. With `session` and no `query`: that session's turns from `from` to `to`, or the turns that end at the time `at`. A memory's `source` line holds the session id and the time that the memory came from. With neither: this repository's latest sessions, each with its id, start time, branch and first prompt. A read returns at most 8,000 characters and says where to read on; a hit in a long turn gives the `skip` that reaches it. A turn is the prompt and Claude's text in full, and one line of at most 200 characters per tool call; tool output is left out. Secrets are redacted. Only the transcripts that Claude Code still keeps are searched: Claude Code deletes a transcript after `cleanupPeriodDays`, 30 days by default. The running session is left out unless `session` names it."
    )]
    fn history(&self, Parameters(p): Parameters<HistoryParams>) -> Result<String, String> {
        let given = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let (query, session) = (given(&p.query), given(&p.session));
        let identity = match session.is_some() || p.all == Some(true) {
            true => None,
            false => Some(self.repo().ok_or("no git repository here; pass all = true for the sessions of every repository")?.identity),
        };
        let fail = |e: rusqlite::Error| e.to_string();
        let mut cache = history::Cache::open(&self.home).map_err(fail)?;
        let all = history::transcripts(&self.user_home);
        let running = self.running(&all);
        let mut sessions = cache.scoped(&self.home, all, identity.as_deref()).map_err(fail)?;
        let not = match &session {
            Some(id) => {
                sessions.retain(|s| s.id == *id);
                if sessions.is_empty() {
                    return Err(format!("no transcript for session {id}: Claude Code deleted it or never wrote one"));
                }
                None
            }
            None => {
                sessions.retain(|s| s.id != running);
                Some(running.as_str())
            }
        };
        if query.is_none() && session.is_none() {
            let found = history::list(sessions.iter(), p.k.unwrap_or(2 * DEFAULT_K).clamp(1, MAX_K));
            self.log("history", json!({"mode": "list", "sessions": found.len()}));
            return Ok(match found.is_empty() {
                true => "No session has a transcript.".into(),
                false => found.join("\n"),
            });
        }
        cache.index(&sessions).map_err(fail)?;
        let Some(query) = query else {
            let at = match given(&p.at) {
                Some(at) => Some(crate::turn::ms_of(&at).ok_or("at must be a time such as 2026-01-10T08:00:01Z")?),
                None => None,
            };
            let text = cache.read(&sessions[0], p.from, p.to, p.skip, at)?;
            self.log("history", json!({"mode": "read", "of": sessions[0].id}));
            return Ok(text);
        };
        let k = p.k.unwrap_or(DEFAULT_K).clamp(1, MAX_K);
        let found = cache.search(&query, identity.as_deref(), session.as_deref(), not, k).map_err(fail)?;
        self.log(
            "history",
            json!({"mode": "search", "query_hash": crate::fnv(&query), "hits": found.len(), "sessions": sessions.len()}),
        );
        Ok(match found.is_empty() {
            true => format!("No turn matches in {} sessions.", sessions.len()),
            false => found.join("\n"),
        })
    }

    /// Claude Code writes a tool call to the transcript before it runs the call, so the running session is the newest
    /// transcript in the server's project folder; the session ID read at start names the cleared session after `/clear`.
    fn running(&self, all: &[history::Session]) -> String {
        let at_slug = self.user_home.join(".claude/projects").join(index::slug(Path::new(&self.cwd)));
        let folder = match at_slug.is_dir() {
            true => Some(at_slug),
            false => all.iter().find(|s| s.id == self.session).and_then(|s| s.path.parent()).map(Path::to_path_buf),
        };
        folder
            .and_then(|f| all.iter().find(|s| s.path.parent() == Some(f.as_path())))
            .map_or_else(|| self.session.clone(), |s| s.id.clone())
    }

    // ken: the session ID is read once, so a server that outlives `/clear` reads the older transcript; re-read it when a stale ID is measured.
    fn repo(&self) -> Option<git::Repo> {
        git::Repo::find(&self.cwd).or_else(|| {
            let projects = self.user_home.join(".claude/projects");
            let name = format!("{}.jsonl", self.session);
            let at_slug = projects.join(index::slug(Path::new(&self.cwd))).join(&name);
            // Claude Code caps a long slug with a hash suffix, so the session ID finds the folder then.
            let transcript = match at_slug.is_file() {
                true => at_slug,
                false => fs::read_dir(&projects).ok()?.flatten().map(|e| e.path().join(&name)).find(|p| p.is_file())?,
            };
            git::Repo::find(&last_cwd(&transcript)?)
        })
    }

    fn log(&self, tool: &str, detail: Value) {
        let mut event = json!({"event": "mcp", "tool": tool, "session": self.session});
        if let (Some(e), Some(d)) = (event.as_object_mut(), detail.as_object()) {
            e.extend(d.clone());
        }
        crate::log(event);
    }
}

/// Runs until stdin closes (ticket 06), so the server dies with its session.
pub fn serve() -> crate::Result<()> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let server = Server {
        home: crate::home(),
        user_home: crate::user_home(),
        cwd: var("CLAUDE_PROJECT_DIR")
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|d| d.display().to_string())
            })
            .unwrap_or_default(),
        session: var("CLAUDE_CODE_SESSION_ID").unwrap_or_else(|| "mcp".into()),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            server.serve(stdio()).await?.waiting().await?;
            Ok(())
        })
}

pub(crate) fn last_cwd(transcript: &Path) -> Option<String> {
    let mut f = fs::File::open(transcript).ok()?;
    let from = f.metadata().ok()?.len().saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut tail = vec![];
    f.read_to_end(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);
    tail.lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l).ok()?.get("cwd")?.as_str().map(str::to_string))
}

/// Ticket 19: an address is a path under its root, so the file is found by joining strings. `None` for anything
/// that is not a plain relative path of the known shapes.
pub(crate) fn file_of(address: &str, home: &Path, user_home: &Path) -> Option<(PathBuf, Kind)> {
    let rel = Path::new(address);
    let plain = !address.is_empty()
        && !address.ends_with('/')
        && rel.components().all(|c| matches!(c, Component::Normal(_)));
    if !plain {
        return None;
    }
    let parts: Vec<&str> = address.split('/').collect();
    match parts.as_slice() {
        ["builtin", slug, stem] => Some((
            user_home
                .join(".claude/projects")
                .join(slug)
                .join("memory")
                .join(format!("{stem}.md")),
            Kind::Builtin,
        )),
        ["global", stem] => Some((home.join("global").join(format!("{stem}.md")), Kind::Fact)),
        [first, _, ..] if *first != "builtin" && *first != "global" => {
            let kind = if parts.contains(&"handoffs") {
                Kind::Handoff
            } else {
                Kind::Fact
            };
            Some((home.join("repos").join(format!("{address}.md")), kind))
        }
        _ => None,
    }
}

/// Ticket 26: a replaced fact's old texts sit beside it as `replaced/<stem>.<timestamp>.md`.
pub(crate) fn replaced_copies(path: &Path, stem: &str) -> Vec<PathBuf> {
    let dir = path.parent().map(|d| d.join("replaced"));
    fs::read_dir(dir.unwrap_or_default())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            name.strip_prefix(stem)
                .and_then(|r| r.strip_prefix('.'))
                .and_then(|r| r.strip_suffix(".md"))
                .is_some_and(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        })
        .collect()
}

/// The file name of a copy in `replaced/`: the stem and the UTC second, without colons.
pub(crate) fn copy_name(stem: &str, secs: u64) -> String {
    format!("{stem}.{}.md", record::iso(secs).replace(':', ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(name: &str) -> (PathBuf, Server) {
        let tmp = std::env::temp_dir().join(format!("monot-mcp-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("code")).unwrap();
        let server = Server {
            home: tmp.join("home"),
            user_home: tmp.join("user"),
            cwd: tmp.join("code").display().to_string(),
            session: "s1".into(),
        };
        (tmp, server)
    }

    fn repo(tmp: &Path, name: &str) -> PathBuf {
        let dir = tmp.join("code").join(name);
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git/config"),
            format!("[remote \"origin\"]\n\turl = git@github.com:someone/{name}.git\n"),
        )
        .unwrap();
        dir
    }

    fn transcript(server: &Server, text: &str) {
        let dir = server
            .user_home
            .join(".claude/projects")
            .join(index::slug(Path::new(&server.cwd)));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s1.jsonl"), text).unwrap();
    }

    fn line(cwd: &Path) -> String {
        format!("{}\n", json!({"type": "user", "cwd": cwd}))
    }

    fn identity(server: &Server) -> Option<String> {
        server.repo().map(|r| r.identity)
    }

    #[test]
    fn a_transcript_names_the_repo_and_its_last_cwd_wins() {
        let (tmp, server) = world("last");
        let (app, api) = (repo(&tmp, "app"), repo(&tmp, "api"));
        transcript(&server, &line(&app));
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/app"));
        transcript(&server, &format!("{}{}", line(&app), line(&api)));
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/api"));
        transcript(&server, &format!("{}{}", line(&api), line(&app.join("src/deep"))));
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/app"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn anything_but_a_whole_cwd_in_a_repo_gives_no_repo() {
        let (tmp, server) = world("none");
        assert!(identity(&server).is_none());
        transcript(&server, "{\"type\":\"user\"}\n");
        assert!(identity(&server).is_none());
        transcript(&server, &line(&tmp.join("code/loose")));
        assert!(identity(&server).is_none());
        let app = repo(&tmp, "app");
        transcript(&server, &format!("{}{{\"cwd\":\"{}", line(&tmp), app.display()));
        assert!(identity(&server).is_none());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_cwd_with_a_quote_and_a_backslash_is_decoded() {
        let (tmp, server) = world("escaped");
        repo(&tmp, "outer");
        let app = repo(&tmp, "outer/we\"ird\\dir/app");
        transcript(&server, &line(&app));
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/outer/we\"ird\\dir/app"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_cwd_inside_a_tool_input_does_not_count() {
        let (tmp, server) = world("nested");
        let (app, api) = (repo(&tmp, "app"), repo(&tmp, "api"));
        let entry = json!({"cwd": app, "message": {"content": [{"type": "tool_use", "input": {"cwd": api}}]}});
        transcript(&server, &format!("{entry}\n"));
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/app"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_transcript_under_another_project_folder_is_found_by_its_session() {
        let (tmp, server) = world("capped");
        let app = repo(&tmp, "app");
        let dir = server.user_home.join(".claude/projects/-capped-slug-1a2b3c");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s1.jsonl"), line(&app)).unwrap();
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/app"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_start_directory_in_a_repo_keeps_that_repo() {
        let (tmp, mut server) = world("start");
        let (app, api) = (repo(&tmp, "app"), repo(&tmp, "api"));
        server.cwd = app.display().to_string();
        transcript(&server, &line(&api));
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/app"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn only_the_last_64_kb_counts() {
        let (tmp, server) = world("tail");
        let app = repo(&tmp, "app");
        let filler = "{\"type\":\"progress\"}\n".repeat(4000);
        transcript(&server, &format!("{filler}{}", line(&app)));
        assert_eq!(identity(&server).as_deref(), Some("github.com/someone/app"));
        transcript(&server, &format!("{}{filler}", line(&app)));
        assert!(identity(&server).is_none());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn addresses_map_to_files() {
        let (home, user) = (Path::new("/h"), Path::new("/u"));
        let at = |a: &str| {
            file_of(a, home, user)
                .map(|(p, k)| (p, matches!(k, Kind::Fact), matches!(k, Kind::Handoff)))
        };
        assert_eq!(
            at("global/x"),
            Some((PathBuf::from("/h/global/x.md"), true, false))
        );
        assert_eq!(
            at("github.com/a/b/x"),
            Some((PathBuf::from("/h/repos/github.com/a/b/x.md"), true, false))
        );
        assert_eq!(
            at("local/Users/me/app/x"),
            Some((
                PathBuf::from("/h/repos/local/Users/me/app/x.md"),
                true,
                false
            ))
        );
        assert_eq!(
            at("github.com/a/b/handoffs/feat--x"),
            Some((
                PathBuf::from("/h/repos/github.com/a/b/handoffs/feat--x.md"),
                false,
                true
            ))
        );
        assert_eq!(
            at("github.com/a/b/handoffs/retired/feat--x").map(|t| t.2),
            Some(true)
        );
        assert_eq!(
            at("builtin/-Users-me-app/x").map(|t| (t.0, t.1)),
            Some((
                PathBuf::from("/u/.claude/projects/-Users-me-app/memory/x.md"),
                false
            ))
        );
        for bad in [
            "",
            "x",
            "global/",
            "global/a/b",
            "builtin/s",
            "builtin/s/a/b",
            "../x",
            "/etc/passwd",
            "a/../b",
            "global/../x",
            "what did we decide",
        ] {
            assert!(file_of(bad, home, user).is_none(), "{bad}");
        }
    }
}

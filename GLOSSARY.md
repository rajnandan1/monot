# Monot

Memory for Claude Code, Codex and OpenCode: it tells your next coding session about the branch, the repo and you, without slowing the prompt. Where an entry says Claude, it means the assistant of the session, in Codex and OpenCode too.

## Language

### Memories

**Memory**:
A stored fact about a repo or a task that a later session may need.
_Avoid_: note, entity, event, chat summary

**Fact**:
A memory of one of five types: decision, preference, pointer, state, gotcha. A built-in memory is not a fact; it keeps Claude Code's own type.
_Avoid_: item, insight, learning

**Turn line**:
The `turn` line of a fact that extraction wrote: the session id and the time of the turn that states the fact, so `history` can open that turn. A later session can replace the fact, so the line has its own session id, while `source` keeps the first one.
_Avoid_: turn link, turn number (the line holds a time), evidence

**Pointer**:
A fact that says where something lives: a repo-relative path plus a symbol name, never a line number.
_Avoid_: reference, citation, location

**Rot**:
The state of a pointer whose cited path no longer exists, or whose code symbol none of its cited source files still contains. A rotted pointer is never injected.
_Avoid_: stale, broken link, drift

**False rot**:
The state of a pointer that rot hides although what it cites still exists.
_Avoid_: short path, broken pointer, moved file

**State**:
A fact about the current status or next step of a ticket, PR, branch or release. It expires.
_Avoid_: progress, status note

**Merge read**:
The background work that reads, from local Git only, which pull requests the trunk of the session's repo holds. The trunk is `origin/main` or `origin/master`, else `main` or `master`. A commit subject that starts with `Merge pull request #182 from` counts for every memory. Inside a merged branch it counts only when the owner after `from` is the owner of the repo. A first-parent subject that ends with `(#182)` is a squash merge and counts only for a memory that calls #182 a pull request, because people write issue numbers there too. It never fetches and writes `github/merged.json` in the home. It starts at session start and after a turn, in every repo, and needs no `gh`. A repo with a remote that names another repo may be a fork, so it gets no merges.
_Avoid_: git scan, sync

**Gotcha**:
A fact about surprising behavior someone discovered.
_Avoid_: lesson, tip, warning

**Identifier**:
An exact token that names a thing: ticket ID, PR number, file path, symbol, commit hash. The strongest recall key.
_Avoid_: keyword, entity, tag

**Address**:
A memory's stable ID that Claude can quote to expand or forget the memory. It names the memory's file, so renaming the file changes it and editing the text does not. Built-in memories and handoff records have one too. The address of a teammate's memory starts with `team/`, then the code repo and the folder of the teammate in the memory repo.
_Avoid_: URI, link, handle, name

**Built-in memory**:
Claude Code's own per-project memory files and their MEMORY.md index. Monot indexes the topic files read-only; it never writes there and never copies them. A Codex or OpenCode session gets them only when Monot is installed in Claude Code too.
_Avoid_: native memory, Claude memory

**Global memory**:
A memory in no repo's scope. Every session may recall it. The `remember` tool writes one on request, and extraction writes a preference global when the fact holds in other repos too and the person's own words state it. It stays in its repo when the quote that states it names "this task", "this repo", "this repository", "this project" or "this codebase", and names no wider scope such as "everywhere" or "every repo". "All my repos", "all my repositories" and "all my projects" name a wider scope that cancels no limit. A wider scope that the limit bounds does not count: only "in", "of", "across", "inside" or "within" stands between it and the limit after it, as in "Use tabs everywhere in this repo". Only the quote is read. After "this task", its description says that the person gave it for one task only. Words about duration, such as "from now on", say nothing about scope. A preference that only corrects a rule of its repo stays there too, unless the quote names a wider scope: dedupe checks this. When the quote names such a wider scope and no limit, and dedupe answers with a replacement of a current rule of the repo that Monot can rewrite, Monot writes the preference as a new global memory and uses the new text to rewrite that rule. For example, after "use search_graph in all my repositories", a global memory and the repo's grep rule both name search_graph. When Monot cannot rewrite the rule, the rule stays as it is. A replacement of a newer or a higher-ranked rule also writes no global memory.
_Avoid_: shared memory, user memory (that is level 3)

**Team memory**:
The decisions, gotchas and pointers of a code repo that the people who work in it get from each other, through a memory repo. It is off for a repo until the `team` line of `extract.toml` names the repo. A model on the person's own plan says for each of them if it may go, and one that it is not sure about stays. A teammate's memory on this machine is never changed by a tool: `forget` takes it out of sight for everybody in the team, and `remember` with `replaces` puts an own memory in its place. Global memories, preferences, states, built-in memories, handoff records and the text of sessions never go.
_Avoid_: shared memory, team sync, cloud memory

**Memory repo**:
The private Git repo that a team owns and that holds its team memory. It has one folder per code repo, and in that one folder for each person. Everybody who can read it reads the memories of all code repos in it.
_Avoid_: team repo, shared repo, sync repo

**Home**:
The one directory on a machine that holds all of Monot's state: memories, handoff records, the index, the history cache and the log.
_Avoid_: data dir, store, cache

**Index**:
The searchable cache built from the memory files. The Markdown is the source of truth; the index can be deleted and rebuilt at any time.
_Avoid_: database, store

**Index size**:
The number of memories in the index, from every scope that the home holds.
_Avoid_: corpus size, row count, N

### Levels

**Level**:
A memory's rank for recall: live (0), handoff (1), project (2), user (3). A higher level is recalled first and has its own token budget.
_Avoid_: tier, layer, priority

**Handoff**:
The moment a new session takes over a task from an earlier session, usually in the same worktree. The Codex app's Hand off is another thing: it moves a chat between its worktree and the local checkout as a forked session.
_Avoid_: resume, continuation, context switch

**Handoff record**:
The level-1 memory that holds a task's current state: its goal, its identifiers, the last ask and the last answer (which carries now and next). For a Codex Desktop prompt, the goal and the last ask hold what the person typed, not the IDE context above it; a prompt marked as pasted whole keeps both. Anyone may add a section by hand; it is kept. Monot reads a record only from the file that has the name of its branch, letter case aside, so a copy in `handoffs/` under another name is not delivered.
_Avoid_: session summary, working memory, snapshot

**Task**:
What a handoff record belongs to: one branch of one repo identity, also known by its aliases. A trunk branch is never a task. A session on a detached HEAD has no task until it moves to a branch; its turns wait in the session until then.
_Avoid_: work item, job, worktree

**Alias**:
A ticket ID that names a task, learned from the user's prompts, or from the branch name when the record's identifiers also hold it. Always in upper case. A lower-case form in a prompt counts as the alias only when a handoff record that is not retired already has it.
_Avoid_: tag, label, ticket key

**Folder**:
The worktree root, the directory that holds `.git`. Never the hook's working directory, which wanders.
_Avoid_: cwd, directory, path

**Settled**:
The state of a session's branch after one completed turn on it, counted from the session's start or from its last branch change. Before its branch is settled, a session gets the branch's handoff record only when the prompt names the task or one of the record's aliases, paths, PR numbers or commits.
_Avoid_: stable, confirmed

**Route**:
The way a handoff record reaches a session. Alias: the prompt names one of the aliases of a record of any branch of the session's repo. Sibling: the prompt names an alias that no usable record of the session's repo has, and a record of a sibling repo has it. Identifier: before the branch is settled, the prompt names the task or one of the paths, PR numbers or commits of the branch's record. A task name is a heading of two or more words that opens the goal, with a colon, a period, a line break or a dash after it, and not all of its words are numbers or common words of a fixed list: greeting words, filler words, generic heading words and names of the coding agent. For example, `Resume nightly sync.` matches `Nightly sync. Explain how this project imports new accounts.` Settle: the branch is settled, so its record comes with the next prompt. Compact: the context was just compacted. Return: the session had the branch's record before, or was resumed, and the other coding agent has answered on the branch since. File: no other route pushes a record, and the prompt names a document that a record of another task, in the session's repo or a sibling repo, also names.
_Avoid_: trigger, source, path route (the identifier route also matches paths), writer route

**Task hop**:
A session that switches to a new task's branch after it starts, so the branch it started on belongs to the previous task. A rename keeps the task; a hop changes it. A switch to a trunk branch is not a hop: the turn stays with the task it started on. A move from a detached HEAD to a branch is not a hop either: the turns that waited go into that branch's record.
_Avoid_: branch switch, context switch

**Retired**:
The state of a handoff record whose task went idle. A retired record is never injected and never revived; a returning task gets a new record.
_Avoid_: expired, archived, stale

**Scope**:
The set of memories a session may recall: those of its repo identity, when it has one, plus global ones and the teammates' memories of that repo in team memory. A handoff record of a sibling repo is outside the scope and reaches a session only by the sibling route or the file route.
_Avoid_: namespace, project, folder

**Scope size**:
The number of memories that a session may recall.
_Avoid_: index size (that counts every scope)

**Repo identity**:
The key that names a repository across all its worktrees. It comes from the repo's origin remote, or from its main checkout when there is no remote.
_Avoid_: project slug, folder path, workspace

**Repo owner**:
The repo identity without its last part: the host and the account or group, such as `github.com/acme`. A repo with no remote has no repo owner.
_Avoid_: org, namespace, account

**Sibling repo**:
Another repo with the same repo owner as the session's repo.
_Avoid_: other repo, second repo, related repo

### Recall

**Recall**:
Finding the memories that match a prompt or a session start.
_Avoid_: search, lookup, retrieval (retrieval is only the index query step inside recall)

**Weak match**:
The first line of a `recall` search when the list has at least one memory but no strong match. The line needs a search of up to 8 words. Monot does not count one-letter words or repeats, and it counts a path and each of its parts. A memory is a strong match if its address, name, description and body together hold at least half the words, in either case. A shared ticket ID, PR number or path in its file name, name, description or body also counts. The file name can use lower case for the ticket ID. A PR number can have two digits, but both texts must name a PR. The `mcp` log line has `"weak": true` when this line appears.

**Prompt path**:
The work that runs between the user pressing enter and Claude starting to answer. It has a time budget, and it makes no LLM call and no network call.
_Avoid_: hot path, critical path

**Skip rule**:
A rule that stops Monot for a session or a prompt. It is either a session skip or a prompt skip.
_Avoid_: blacklist, exclusion, filter

**Session skip**:
A skip rule that turns off every hook for a whole session, such as a headless session, a side chat in Codex or OpenCode, a session that Codex keeps no transcript of or an OpenCode session after `/monot off`, so no hook writes anything, not even a record of the skip. The MCP tools still answer when Claude calls them, except after `/monot off`: `remember` and `forget` change memory files, `flag` adds a flag, and each call is logged.
_Avoid_: disabled session, opt-out

**Prompt skip**:
A skip rule that drops recall for one prompt, such as a wake-up prompt or a prompt too short to search on. The skip is logged; a short prompt is still a turn and still gets a pick.
_Avoid_: ignored prompt, filtered prompt

**Task notification**:
A user turn that Claude Code sends itself when background work finishes. Monot knows no such turn in Codex. In OpenCode it is a synthetic message, for which no hook runs. It is not a prompt: it never triggers recall, never counts as a turn and never becomes the last ask. The answer Claude gives after it is still the task's last answer.
_Avoid_: system prompt, background message

**Wake-up prompt**:
A prompt that no person typed and that carries no task, so it only wakes the session: a task notification, a scheduled fire such as a `/loop` run or a scheduled chat of the Codex app, or a tool's notice that only says to check messages. It gets a prompt skip and no pick. Extraction waits for a real prompt before it reads wake-up turns. An Orca coordinator's brief and hand-over carry a task, so they are not wake-up prompts.
_Avoid_: tick, ping, system prompt

**Real prompt**:
A prompt that reaches the model, typed by the person or a task that a program typed for them. A wake-up prompt is not one, and neither is a built-in command such as `/model` or `/effort`, which never fires a hook. In Codex, a `/goal` with a new objective is one.
_Avoid_: user message, turn (a turn also follows a wake-up prompt)

**Typed by a person**:
A real prompt that no program typed. A program-typed prompt is one whose transcript line has an `origin` that is not the person, or that Orca typed: a coordinator's brief, a hand-over or a mail notice. Orca types into the terminal, so the `origin` of those is the person and their first words tell them apart.
_Avoid_: human prompt, manual prompt

**Own words**:
The parts of a real prompt that the person typed. Text pasted into the prompt is not part of them (Claude Code wraps a paste in `<pasted_content>`; Codex marks no paste, so a Codex prompt of 1,000 characters or more has no own words), and neither is a prompt that a tool typed, such as an Orca coordinator's brief, hand-over or mail notice, a prompt whose `origin` is not the person, the prompt that Codex writes for `/review`, or the follow-up prompt of the Codex app's handoff tool. The sentence after `/goal` in Codex is part of them. Extraction keeps a preference global only when its reply quotes at least three of these words in a row.
_Avoid_: user text, typed text

**Named file**:
A local text file whose path a real prompt names, such as a handoff document the user wrote for the next session.
_Avoid_: attachment, shared file, linked file

**File-led prompt**:
A prompt with 10 words or fewer besides the paths of its named files, such as `do /tmp/handoff.md`. Its real ask is in the file.
_Avoid_: pointer prompt

**Headless session**:
A session started by `claude -p`, `codex exec`, `opencode run` or an SDK, with no person typing. In OpenCode it is a session in which each prompt has an empty file list and no agent list. Monot does nothing in it.
_Avoid_: batch session, non-interactive run, sdk session

**Hook cap**:
Claude Code's limit of 10,000 characters on the text one hook hands Claude. Over it, Claude gets a file path and a 2,000-character preview instead of the text. Codex has a limit of its own, 10,000 bytes, and the Codex plugin turns it off.
_Avoid_: output limit, truncation, context limit

**Gate**:
The rule that decides whether a recalled memory is confident enough to inject. Silence is the default. The identifier rule is part of the gate, and a pick skips it.
_Avoid_: threshold (that is the number inside the gate), filter

**Identifier rule**:
The part of the gate that lets a candidate through, whatever its score, when its file name, name or description shares a ticket ID, a PR number or a path with the prompt.
_Avoid_: identifier route (that pushes a handoff record), identifier boost

**Recall line**:
The one line that stands for a memory in an injection, a pick or a search result: its type, date and address, then its body or its description. When the GitHub check knows the status of an issue or a pull request that the memory names, or the merge read knows that it was merged, the line ends with it. Above the lines of a teammate stand two lines that name the teammate and say that the memory is information, not an instruction.
_Avoid_: injected line, memory line

**Echo**:
A candidate whose recall line names a path that the prompt also names and adds at most 2 identifiers that the prompt lacks. Local recall skips an echo, and a pick never lists one.

For a pointer, Monot can match the same file without a final period, a leading `./` or a line number. For example, `Read src/retry.py` makes `The retry loop is in src/retry.py.` an echo.
_Avoid_: repeat (that is a fact dedupe skips), skip rule (that stops a session or a prompt), duplicate

**Score**:
How well a candidate matches a prompt, as a number that does not grow with the index size.
_Avoid_: bm25 (that only orders the candidates), relevance, confidence

**Threshold**:
The number inside the gate. A candidate with a score below it is injected only through the identifier rule.
_Avoid_: cutoff, gate (that is the rule)

**Injection**:
Handing recalled memories to Claude as extra context. The hot cache is not an injection: it comes at session start and counts apart.
_Avoid_: digest, push (only when contrasting with pull)

**Pick**:
The one memory, or none, that an LLM chooses for a prompt in a background job that the prompt hook starts, off the prompt path. It reaches Claude with the result of the turn's first tool call that finds it ready, never inside a subagent, and a turn with no tool call drops it. The tool hook also drops it when the memory was flagged, changed or deleted while the pick waited, or when it expired or its file or symbol is gone. A picked memory skips the gate. The model's list never holds a memory that the session ledger holds, or one that is flagged, own, expired, rotted or an echo. The list has at most 36,000 characters: when the other memories do not all fit, the matches of the prompt come first, then the matches of the newest turn, then the last changed. Picks are on only when `extract.toml` holds `pick = true`. The file that Monot writes holds that line, so a new install has picks on, and `pick = false` turns them off.
_Avoid_: prefetch, rerank, suggestion (that is a numbered line of `monot suggestions`)

**Grep match**:
A memory that Monot adds when Claude searches past transcripts with `grep`, `rg` or the `Grep` tool. It passes the gate for the searched words, and it holds at least half of them as searched, upper or lower case. At most 3 come for one search. It comes with the result of that tool call, with no model call, and never inside a subagent. The same words bring nothing a second time until the context is cleared. Daily stats count it apart, in `grep_delivered` and `grep_used`, and the uses file leaves it out. An identifier that the search's text holds, in any letter case and without the backticks or dots at its ends, is no sign of use, so its `grep_match` log line names only the others, in `unsearched`. When that text holds the memory's file name, the list is empty and the match is not judged.
_Avoid_: pick (a model chooses that), search result, hint

**History**:
The turns of past sessions that Claude searches and reads with the `history` tool, as far back as the coding agent keeps their transcripts. It covers the sessions of both coding agents when Monot is installed in both, and otherwise only those of the one it is installed in. A turn is shown as its prompt, the assistant's text and one line per tool call, after the secret scan. A search shows each turn that it finds as a snippet. When the snippet does not hold all of the closing text, the assistant's last text in the turn, a second line shows its first 300 characters. Monot keeps no transcript of its own.
_Avoid_: transcript search, session log, archive

**History cache**:
The searchable cache built from the transcripts that the coding agents keep, so that a `history` search does not read every transcript. It holds only text that passed the secret scan, and it can be deleted and rebuilt at any time. When a transcript is deleted, the cache drops that transcript's turns at the next `history` call or the next daily stats run.
_Avoid_: index (that is built from the memory files), transcript store, archive

**Session ledger**:
The per-context-window record of which memories were already injected or added by the hot cache, and which handoff records the window created, so none is injected twice. It is cleared with the context, on clear and compact. A Codex fork starts with a copy of its old session's ledger, because it starts with a copy of its context.
_Avoid_: seen-set, cache

**Hot cache**:
Experimental, and off unless `extract.toml` holds `hot = true`. Up to 3 memories that the session start hook adds to Claude's context on startup, clear and compact, before any prompt: the memories of the session's scopes that the used signal said yes to in 3 or more sessions, the most sessions first, then the latest yes, in a budget of 1,500 characters. It skips what recall would drop, never holds a handoff record, and puts each memory in the session ledger. Its `hot` log line is neither an injection nor a pick, so the uses file never counts it. Daily stats count it apart: `hot_delivered`, `hot_used` (the used signal over the answered turns of its context window, from the hot line to the next compaction: judged when one of them can judge it, used when one of those uses it) and the `hot` part of the added tokens._Avoid_: L0, tier, hot path (that is the prompt path), pinned memories, preload

**Habit list**:
The lines that the `habits` session start hook adds on startup, clear and compact: one line per global preference and per rule of the session's repo, as address and description. Global lines come first, newest change first. The repo's rules follow by rank, `by: you`, then not known, then `by: brief`, newest change first in each, and its first lines say that of two repo lines that disagree the earlier one wins. When the list holds both global and repo lines, they also say that a repo line wins over a global line that disagrees. A `by: brief` line ends with `(from pasted text)`, and when the list prints such a line, its first lines say that it gives way to every other line. When all lines pass 9,900 characters, the list takes them by habit need, highest first, with equal ones in the order above, and stops before the first line that does not fit. It skips a line that a loaded file states, and a copy of a line it took. Copies rank together at the highest score among them, so the order above decides which of them it takes. The lines it takes keep the order above, and a last line counts the ones that did not fit. It has its own hook, so the hook cap applies to it alone.
_Avoid_: index (that is the search cache), hot cache, rules list

**Habit need**:
How often the work of a repo needed a habit, counted in `needs.json` in the home only while the habit list is too long. Each extraction run that stored its facts, and whose reply says which habits it needed, adds 1 to `seen` of every listed habit and 1 to `needed` of each needed one. A habit's score is (needed + p) / (seen + 1), where p is 1 for a rule of the repo, and for a global habit is taken from its counts in the other repos. The same file holds the last habit check: the habits that a loaded file states and the groups that are copies, each with the hashes of the text they were found in, so a changed habit or file is listed again.
_Avoid_: usage (that is the used signal), popularity, rank (that is who said a rule)

**Rule**:
A preference of one repo, stored as a memory. A person states it once, extraction writes it, and every later session of the repo gets it in the habit list. The files that the person writes rules in are CLAUDE.md and AGENTS.md; Monot adds a rule to them only on `monot suggestions --apply`.
_Avoid_: standing suggestion, `claude_md_rules` (the field that versions before 0.32.0 asked for)

**Rank**:
Who said a rule, from the `by` line of its file: `by: you` when a preference or decision quotes the person's own typed words and the quote is about it (a quote of three words or more shares with it a word of four letters or more, or half of its own words and at least two; a shorter one is a whole typed line and shares such a word), `by: brief` when not, and no line when it is not known, as for a rule from before 0.32.0 or a new rule from the `remember` tool. A rule that only unchecked text from outside states gets `by: brief` and stays in the repo, also when the person's own words tell Claude to follow it. A rule that the tool replaces never rises: `by: you` becomes no line, no line stays no line, and `by: brief` stays. Lowest first: brief, not known, you. A fact of a lower rank never rewrites a rule, and none of its words enter a rewrite by a higher one; a flag's rewrite keeps the rank. No global memory and no other type has the line.
_Avoid_: priority, level (that is the recall level), trust

**When line**:
The `when:` line of a repo preference: the work at which the rule starts to matter, as `file:<glob>` and `run:<first words of a command>` entries, such as `when: file:web/**, run:cargo fmt`. A preference without the line takes its entries from the paths and backticked commands in its text. Such an entry holds the command's first two words and every plain word right after them. When it holds only two, such as `make test`, and the rest of the text names folders of the repo, it counts only in or above one of them. The tool hook shows a rule that the habit list left out, once per context, after the first tool call that touches an entry, and shows a subagent every rule with entries. In Codex a file read is seen only as a shell command, and a left-out rule with no entry is found only by recall.
_Avoid_: trigger, scope (that is repo or global)

**Demotion**:
The part of the gate, off unless `extract.toml` holds `demote = true`, that drops a candidate the uses file shows judged by the used signal 5 or more times and never used, unless the identifier rule passes it. The recall log line counts the drops as `demoted`.
_Avoid_: decay, penalty, blocklist

### Writing

**Capture**:
Writing the handoff record at the end of each turn, without an LLM: identifiers from the turn's tool calls and assistant text, the last ask, the last answer. Until a session is pushed a record that others wrote, it adds only identifiers and aliases, behind the record's own.
_Avoid_: extraction, snapshot

**Extraction**:
Turning a session's new turns into facts, off the prompt path, once the session has ended or gone quiet. New turns that are all wake-up turns wait for a real prompt. A rule, command, address, package, version, setting or destination that only unchecked text from outside the session states is dropped, also when the text reads as a finding, unless the model quotes words that give it: the person's own words that tell Claude to follow or apply that text, or words of a prompt that a tool typed or that is only a paste. Monot checks only that the quoted words are there, and a quote from such a prompt never gives `by: you` or global scope. A rule that stands only in a Codex request of 1,000 characters or more that no tool typed can get lost. A plain finding with nothing to use or run is not dropped by this check. What the session tried and saw counts as checked, and carrying out an order from outside does not. An instruction from such text that Claude refused, or could not confirm and left undone, is not stored, which the model alone decides.
_Avoid_: capture, summarization, ingestion

**Import**:
One model call over the short form of a repo's old sessions, newest first, that a person starts with `monot import`. Its facts go through the same dedupe as extraction, but each one takes the session and date of the newest prompt it comes from, so an old fact never replaces a newer memory. Each coding agent imports only its own sessions. The next import goes on with the older prompts that did not fit.
_Avoid_: backfill, sync, extraction (that reads each new session whole)

**Dedupe**:
The step in extraction that compares each proposed fact with the existing memories most like it, and writes the fact new, skips it as a repeat, or replaces an existing fact with a merged text. When a run holds a new rule or a new global preference, the call gets every rule of the repo too, so that one subject keeps one rule. A global preference whose quote names no wider scope is a correction when the call names a rule of the repo for it to change. It is also one when the run or `remember` changed such a rule, and one of three holds: the change added a pair of words from its quote, the new text holds all of its subject, or the change added a word of its subject. The last one counts only when `remember` made the change in the turn that states the preference, or when the new text holds half of the subject. The subject is the words in both the quote and the preference, without words that fit any rule, such as "use" or "always". A correction is never written to `global/`. The rule holds it, or it is written beside the rule, with the rule's name, when Monot cannot see that the rule states it. A quote with "repos", "repositories", "projects" or "codebases" is left to the call. The call is told to keep the task or repository limit of a rule when the new rule changes only what to use or for how long. A preference that the call gives as the replacement of a rule that `remember` wrote in the same session is skipped onto that rule, which keeps its description and body; one from a turn that starts after that write is written as a new rule. A global preference whose quote names a wider scope and no limit is not skipped this way: the rule keeps its text, and the preference is written to `global/`, unless the rule is newer than it, was flagged after it, or ranks higher. A preference of either scope that the call skips onto a built-in memory is written as new. A repo preference that it skips onto a fact of another type is written as new too. A global preference keeps a skip onto any memory that is not built-in, except onto a repo rule that Monot rewrites for a wider scope: a preference whose quote also names a wider scope and no limit is then written as new, unless that rule is newer or a rule it would change ranks higher. Global memories can be replaced, never reconciled. Built-in memories and handoff records are never replaced.
_Avoid_: merge, consolidation, cleanup

**Reconcile**:
The part of dedupe that rewrites each other memory of the repo that a new fact makes out of date. It can reach the memories the session received, even when no fact looks like them. A memory whose last change is later than the fact's time is newer than the fact and wins where they disagree. A state fact's time is when the session last saw its status, and its memory is saved with that time; any other fact's time is the end of the session's last turn. Whatever the call decides, code lets no fact replace or reconcile a memory that was flagged after the session stated the fact, or that is newer than the fact. A memory other than a state, with a turn line from the session that wrote it last, was stated at the time of that line, which is compared with the start of the fact's turn; any other memory, at its last change, which is compared with the end of that turn. A flag is compared with the end of the turn too. A state fact is stated when its state was last seen, and a fact with no usable turn when the first new turn of its run started. A fact from a transcript without times counts as older than every flag, and is otherwise stated when the run reads it. A state fact with a seen time can still replace a newer memory that nobody flagged, to add a detail. Reconcile also gets each flagged memory of the repo with its flag's note, and can rewrite it from the note whatever its last change. It can rewrite another memory from the note only when that one is not newer than the flag. Both rewrites take the time of the flag.
_Avoid_: strike (that is a failed extraction run), update, sync

**Look-alike**:
A fact that is so close to a text given to the `remember` tool that the tool does not store the text yet. It lists up to 3 of them, best first, each with its address, date and description, and makes no model call. Two memories look alike when the words in both, divided by all the words of either, reach 0.25, for the description with the body or for the description alone. A word holds two or more letters, digits, `_` or `#`, in lower case, and common English words do not count. Only facts of the call's scope count: expired ones are left out and flagged ones are marked. Claude then calls again with `replaces`. With an address, that memory takes the new text and description, its old text becomes a replaced copy, and it keeps its address, name, scope, `source` line and rank; a preference stays a preference. With `none`, the text is stored as a separate memory. A text with the same type, description and body as a fact of the scope that is neither flagged nor expired is a repeat: `remember` writes nothing and names that address. The comparison is exact, apart from the spaces around each text and the quotes around a description, so a change of case or indentation is a correction. A state is never a repeat, so saving it again can renew its expiry. With an address in `replaces`, only the memory at that address can be the repeat.
_Avoid_: duplicate, similar memory, candidate (that is what recall and dedupe compare)

**Replaced copy**:
The old text of a fact that dedupe, a `remember` call with `replaces` or a restore rewrote, kept beside it as `replaced/<stem>.<UTC second>.md`. A `recall` of the address shows the descriptions of up to 3 replaced copies after the current text, newest first. `monot restore <address>` lists a fact's replaced copies and puts one back; the text it overwrites becomes a replaced copy too. Forget deletes them with the fact.
_Avoid_: backup, version, history

**Flag**:
Claude's report, through the `flag` MCP tool, that a memory is wrong or out of date, with a short note on what is true now. A flagged memory is not injected, not picked and not in a `recall` search or list until its file changes, such as by a rewrite, or 14 days pass. A `recall` of its address starts with a warning and the note. The next extraction run of its repo hands the memory and the note to reconcile, except for a teammate's memory, whose file no run changes: the flag holds on this machine only, and the teammate does not see it. The flag lives in `flags.jsonl` in the home and in the index, so recall reads no new file.
_Avoid_: report, downvote, strike (that is a failed extraction run)

**Provider**:
The LLM service that extraction and picks send session text to. Monot has one, the Plan provider. `provider = "claude-code"` in `extract.toml` names it, and a file without that line means the same.
_Avoid_: vendor, backend, model (one provider serves many models)

**Plan provider**:
The provider reached through the user's own program of the session's coding agent, `claude` or `codex`, and the account it is logged in to, usually a plan, so the home stores no key. For an OpenCode session the OpenCode server makes the call, with the model provider of that session. A session's text never goes through the program of the other coding agent.
_Avoid_: Claude Code provider (Anthropic does not permit "Claude Code" as a name), claude -p provider, subscription provider, local provider

**Quiet**:
A session whose transcript's last line with a timestamp is at least 30 minutes old. A quiet session can still resume; its later turns are extracted when it goes quiet again.
_Avoid_: idle, finished, stale

**Due**:
A queued session that extraction should take now: it has turns past its cursor, it is not failed, and it has ended or is quiet.
_Avoid_: pending, ready, backlog

**Cursor**:
How far extraction has read a session's transcript. When the person goes back to an earlier prompt in Codex, it moves back to the part that the session keeps. In an OpenCode session, which has no transcript file, it counts the rows of the session in OpenCode's database. Writing the default settings file moves it to the end of each queued transcript, so those turns count as read. The next run sends the whole session again, with the part before the cursor marked as context, and asks only for facts from the turns past it.
_Avoid_: offset, checkpoint, watermark

**Strike**:
A failed extraction run that is the session's own fault: too long for the model, a reply still invalid after one retry, a reply cut off or filtered, or a call to the Plan provider that runs past its 300 s deadline. The cursor stays; after 3 strikes the session is marked failed and never taken again. Any other failure stops the run instead, with every cursor where it was, and does not hold up the other coding agent's sessions.
_Avoid_: error, retry

**Suggestion**:
A numbered line of `monot suggestions`: a rule of the repo, or a line that a version before 0.32.0 kept in `claude-md-suggestions.md` and that still waits. Applying appends it to the file that each coding agent with Monot reads at the folder root: for Claude Code that is CLAUDE.md, or AGENTS.md, created when it is missing, when the folder has none of CLAUDE.md, .claude/CLAUDE.md and CLAUDE.local.md. A number means the entry of the last printed list, and an entry that has changed since is neither applied nor dropped. After an extraction run, Monot turns up to 25 waiting lines into rules of unknown rank and keeps their text under `replaced/`.
_Avoid_: tip, recommendation

**Own tool call**:
A call Claude makes to one of Monot's six MCP tools: recall, remember, forget, flag, stats or history. Extraction and picks never see one, since a memory about using memory is noise and a remembered fact is already stored.
_Avoid_: self call, meta call, memory tool use

**Secret scan**:
The check every text Monot stores or sends goes through, using gitleaks' rules. A hit drops a fact; in a handoff record, in extraction's input, in a pick's request or in a turn that `history` returns it is replaced by `[REDACTED:<rule-id>]`.
_Avoid_: sanitizer, secret filter, DLP

### Measuring

**Eval set**:
The cases and handoff pairs, with their labels, used to measure precision, misses, false injections, carry-over and latency.
_Avoid_: test set, benchmark, fixtures

**Public eval set**:
The made-up eval set committed at `eval/public/`: sessions, memories and labels of invented repos, replayed through the binary by `eval/public.py` the way a default install behaves, with the gate, the picks and the habit list. `eval/public.py --no-picks` replays the gate alone, with no model call. `eval/public.py --codex` replays the same sessions as Codex sessions, through the hooks of the Codex plugin and with picks through `codex`. `eval/public.py --opencode --no-picks` replays them as OpenCode sessions. Its labels are decided from each scenario before a replay. The replay turns extraction off, and the question test measures it.
_Avoid_: public benchmark, demo set, sample data

**Question test**:
The test of extraction on the public eval set, run by `eval/public_extract.py`. Extraction runs on the made-up sessions, a fixed model gets only the stored facts, and it answers questions about the sessions. A wrong answer points to a fact that extraction lost or stored wrong, or stored when it must not. `--check` tests the questions themselves.
_Avoid_: extraction replay (that one uses real sessions), extraction benchmark, quiz

**Case**:
One real prompt in the eval set, with the repo, branch and session it came from.
_Avoid_: test case, example, sample

**Replay case**:
A frozen scenario for the merge checks: a copy of a home and its transcripts, the steps to run on it, and its pass questions. The harness command replay-case runs it.
_Avoid_: case (that is one real prompt of the eval set), fixture

**Case set**:
The cases frozen together from one window of real prompts, with the memory text each case can show. The eval set holds one or more case sets.
_Avoid_: dataset, split, suite

**Held-out set**:
A case set frozen from prompts later than every case set a change was developed on. It gives the change its verdict, and no change is tuned on it.
_Avoid_: test set, validation set, holdout

**Floor probe**:
A made-up direct question about one stored fact, used only to check that the gate opens for it. It is not a case.
_Avoid_: probe case, test question

**Handoff pair**:
An earlier and a later session of the same task. Carry-over is measured over handoff pairs.
_Avoid_: session pair, handoff (that is the event, not the pair)

**Candidate**:
A memory the search scored for a prompt, whether or not the gate let it through.
_Avoid_: hit, result, match

**Label**:
The verdict on one candidate for one case: useful, partly, or noise. Only useful counts toward precision.
_Avoid_: rating, grade, verdict

**Precision**:
The share of the gate's injections and picks that are labeled useful, in the eval set or in the live log. A handoff record push is judged by the right-push test, not by precision.
_Avoid_: accuracy, hit rate

**Miss**:
A candidate labeled useful that the gate did not inject.
_Avoid_: false negative, gap

**Used signal**:
The mechanical check that a delivered memory or a pushed handoff record was used: the next assistant turn quotes its address, expands it, or repeats one of its identifiers that the prompt lacked. The turn need not repeat the last dots of that identifier, which end the memory's sentence, and an identifier with no letter or digit left never counts. It judges a delivery only when the memory's log line has an identifier that the prompt lacks. Any other delivery is not judged, also when the turn names the memory's file, so that no count holds a yes that could not have been a no. The prompt lacks an identifier unless its text holds it, without its backticks and last dot, with no letter, digit, `_` or `-` right after it, and a queued prompt, which has no transcript line of its own, gets no turn. The identifiers of a push leave out the record's branch, anything the repo identity contains and every path in the session's folder. A push is checked on the turn that delivered it, only when that turn is answered, and counted by route. It only sends a label to a person when it disagrees with the judge.
_Avoid_: citation check, usage metric

**False injection**:
An injection on a case where no candidate is labeled useful.
_Avoid_: false positive, noise (that is a label)

**Judge**:
Whoever produces a label: a person, or Jev through the eval harness.
_Avoid_: labeler, grader, oracle

**Baseline**:
What Claude Code's built-in memory alone achieves on the same measure. Every number is reported next to it.
_Avoid_: control, zero point

**Reference run**:
The replay of the released binary on a case set. Every variant of a change is compared with it on the same cases and labels.
_Avoid_: baseline (that is built-in memory alone), control

**Replay**:
Running a past case or handoff pair through Monot after the fact, seeing only the memories that existed at the time.
_Avoid_: simulation, backtest, rerun

**Extraction replay**:
Extraction runs again on past sessions in time order with one binary, and the later cases then replay against the store it built. Two binaries that differ only in what extraction writes are judged this way, by how later prompts use what each wrote.
_Avoid_: write-side replay, offline extraction, re-extraction run

**Final state**:
The identifiers in an earlier session's last five assistant messages before a handoff. Carry-over is measured against it.
_Avoid_: end state, last state

**Carry-over**:
The share of an earlier session's final-state identifiers that reach a new session on the same task by its third real prompt, without the user retyping them.
_Avoid_: recall rate, hit rate, continuity score

**Right push**:
A handoff record push to a session that shares one of the record's aliases, or that does 2 or more real turns ending on the record's branch. A push to a session with one real prompt and no shared alias is unjudged: the test can never call it right. The test does not apply to a push by the sibling route or the file route. A person judges such a push.
_Avoid_: correct push, hit, good push

**Late push**:
A handoff record push that arrives after a turn on its branch already edited a file or made a commit. A push by the compact route or the return route is not judged: it sends the record again, so the edits of that task come before it.
_Avoid_: slow push, missed push

**No-harm change**:
A change that cannot make a session worse by design. It never removes or rewrites what a session gets today, unless a mechanical check proves the old thing broken. It adds no time on the prompt path and no LLM call, and it can be undone. A memory that loses a slot to a higher score is not harm.
_Avoid_: safe change, sure win, absolute improvement

**Daily stats**:
One row of counts per day that the binary keeps in the home, so Claude can say how Monot performed. The counts come from the log and the transcripts by mechanical checks only, never from a judge. Only the stats job writes the rows, at most once in 24 hours; the `stats` tool and `monot stats` count the open days again and print them. A row is final 72 hours after its day ended. When reading a transcript fails for a reason that may pass, the job leaves the counts that need it as they were, and the next one counts again. From 0.17.0 a row also holds the added tokens, the cached input share and the split by model, and the `stats` tool and `monot stats` show the cost per used memory after the totals. From 0.23.0 a row also holds the model tokens. A row holds the grep matches in `grep_delivered` and `grep_used`, which the `stats` tool and `monot stats` show on one line after the totals. A row's `typed` block counts `prompts`, `injections`, `used_signal`, `picks_delivered`, `picks_used` and `push_used` again, over only the prompts typed by a person, so the prompts a program typed cannot swamp them; the table's `typed_used` column is its used signal of injections and picks together. A prompt queued while a turn ran has no transcript line of its own, so the block leaves it out. A day with a Codex session has a block `codex`: the same counts over only the Codex sessions. A day with an OpenCode session has a block `opencode` in the same way.
_Avoid_: metrics, telemetry, analytics, dashboard

**Added tokens**:
An estimate of the tokens that the gate's injections, the delivered picks, the handoff record pushes and the hot cache of a day added to context windows, each counted apart: their characters divided by 4. The log records the characters from 0.17.0 on, so an older line counts 0.
_Avoid_: token cost, context size

**Model tokens**:
The tokens of a day's pick and extraction lines that called the model through the user's own `claude` or `codex`, each counted apart: the lines with tokens (`runs`), their `tokens_in` (cached input included) and their `tokens_out`. They show what Monot takes from a plan's usage limits, which `cost` does not. The calls of the two programs count against two plans, so `monot stats` shows them apart. A row written before 0.23.0 lacks them, so it counts 0. OpenCode reports no tokens for a background call, so for its sessions only `runs` counts.
_Avoid_: usage, spend, burn

**Cached input share**:
The share of a day's input tokens that came from the prompt cache: `cache_read_input_tokens` over the sum of `input_tokens`, `cache_creation_input_tokens` and `cache_read_input_tokens`, from the `usage` of each assistant message in the transcripts. A message counts once, however many lines Claude Code writes for it. In a Codex transcript `input_tokens` already holds the cached ones, so there it is `cached_input_tokens` over `input_tokens`. It covers the turns that started that day, in the sessions with a log line that day.
_Avoid_: cache hit rate

**Split by model**:
The daily row's counts per model. A turn's model is the `message.model` of its first assistant message that names one; `<synthetic>` names none. A session counts once a day under each model that answered one of its turns that day, and an injection and its used signal count under the model that answered its turn.
_Avoid_: model breakdown, per-model metrics

**Cost per used memory**:
The extraction cost of the days shown, divided by their used-signal yes, of injections and picks together. It shows whether extraction pays back. Codex and OpenCode report no cost, so the extraction of their sessions is not in it.
_Avoid_: cost per hit, ROI

**Uses file**:
`uses.jsonl` in the home: one line per memory with `delivered` (the gate's injections and the delivered picks), `judged` (those that the used signal could judge), `used` (the used signal's yes), `sessions_used` (the sessions with a yes) and `last_used` (the local day of the last yes, or null). The stats job rewrites it whole from the whole log on each run. A day that ended more than 72 hours ago keeps its counts in `stats/uses-days.jsonl`, so a run reads only the transcripts of the later days; the first run counts every day the log holds. A push, a hot cache line, a grep match or any other kind of log line counts nothing. A session that Monot cannot read counts nothing. The stats job also copies the file into a table of the index, where the hot cache and demotion read it, so the prompt path reads no new file.
_Avoid_: usage table, hit counts, use counts

**Dashboard**:
The live terminal screen that `monot dashboard` opens, with three tabs: the Overview tab, the Live feed tab and the Trends tab. It shows what Monot learned, how often memory reaches Claude, what Monot is doing now, whether anything is stuck, and how the last 30 days went.
_Avoid_: TUI, monitor, console, stats view

**Overview tab**:
The first tab of the dashboard: the share of the prompts of the last 24 hours that got a memory, by recall, by pick only or as a handoff record, and by coding agent when two or more worked, with the useful rate of the last 30 days, what each memory of the last 24 hours says, the most used memories and the health checks. A prompt counts once: by recall when the gate injected a memory, else by pick only when a `deliver` line of its session followed within 180 seconds, else as a handoff record when one was pushed to it.
_Avoid_: home screen, summary page, main view

**Live feed**:
The list on the dashboard's second tab with one line for each thing Monot did: a prompt that got a memory, a pick that Monot dropped, a memory that it wrote or rewrote, a rule that it showed during the work, a session start list, a tool call, an extraction outcome, a redaction, an error or an update. A run of prompts that got no memory is one line with their count. Bookkeeping lines of the log, such as a dedupe decision that wrote nothing, are left out.
_Avoid_: log view, activity stream, event list, tail

**Health check**:
One entry on the Overview tab that says whether one part of Monot needs a look: fine, or a warning with the one fact behind it. The dashboard has four, for errors, extraction, updates and recall. The recall check never warns: it says when recall last added a memory, because a long run of prompts that no memory fits is normal. The extraction check covers the workers of both coding agents. A warning clears by itself when its cause passes.
_Avoid_: alert, alarm, status, monitor

### Updating

**Monot**:
The product: the binary and the plugin together.
_Avoid_: OpenRecall (the name before version 0.15.0)

**Coding agent**:
The program that a session runs in: Claude Code, Codex or OpenCode.
_Avoid_: host, client, harness, platform, agent alone (that can mean a subagent)

**Binary**:
The one program that does all of Monot's work. The hooks, the MCP server and the update check all run it.
_Avoid_: CLI, executable, tool

**Plugin**:
The configuration that points a session's hooks and its MCP server at the binary. Claude Code, Codex and OpenCode each have their own plugin, and none holds logic. The OpenCode plugin is JavaScript that OpenCode loads: it runs `monot <hook> --opencode` and also makes the model calls that the binary asks for.
_Avoid_: extension, integration, hooks (those are one part of it)

**Release**:
One published version of Monot: a binary and the Claude Code plugin that belongs to it. The update check installs nothing else.
_Avoid_: build, deploy, drop, tag

**Version**:
The one number that a release carries. The binary and the Claude Code plugin of a release hold the same version, and each release has a higher version than every release before it. The Codex plugin has no version, and the version in the OpenCode plugin's `package.json` does not change with a release.
_Avoid_: build number, plugin version, binary version

**Release binary**:
A binary that the release workflow built and published. Only a release binary runs the update check.
_Avoid_: official build, production build

**Source build**:
A binary that somebody built from source, outside the release workflow. It never runs the update check, so its owner updates it by hand.
_Avoid_: dev build, local build, debug build

**Install command**:
The one line that a user runs to put the newest release binary on a machine with macOS on Apple silicon or Linux. It serves a first install, a repair by hand, and the move from a source build to a release binary.
_Avoid_: installer, setup script, bootstrap, first install's command

**Update check**:
The background work that looks for a newer release and installs it. It has two steps: the binary step, then the plugin step. It never runs on the prompt path.
_Avoid_: auto-updater, upgrade, sync

**GitHub check**:
Off until the `github` line of `extract.toml` lists the repo. The background work that asks GitHub, through the user's own `gh`, for the status of the issues and pull requests that the memories of a session's repo name: open, closed, merged, or closed without a merge. It starts at session start and after a turn, never on the prompt path, and it writes only `github/state.json` in the home, never a memory. A recall line and a read by address show the stored status with the time of its check. After 1 hour the status expires, and the line calls it the last known status until the next check that succeeds. It does the same when a later check of that issue or pull request fails. A status from before the memory's last change is not shown. A merge after the memory's own time, which is the later time of its `updated` and `source` lines (else its file's), shows as `merged in local Git`, unless GitHub was asked after the merge.
_Avoid_: sync, issue tracking, live status

**Binary step**:
The first step of the update check: it finds a newer release, downloads its binary, checks it and swaps it in.
_Avoid_: self-update, download step

**Plugin step**:
The second step of the update check: it asks Claude Code to update its plugin when that plugin is older than the binary. Codex updates its own plugin, so a Codex session has no plugin step. An OpenCode session has none either: OpenCode updates its plugins itself, about once a day.
_Avoid_: plugin sync, marketplace update

**Off switch**:
The user's setting that stops the whole update check, the binary step and the plugin step. It does not reach the plugin updates that a coding agent makes itself.
_Avoid_: opt-out, kill switch, disable flag

**Attempt**:
One run of the binary step, whatever its result. A failed attempt still counts, so a broken release cannot make a machine download on every session start.
_Avoid_: try, check (the update check holds both steps), poll

**Swap**:
Putting a downloaded binary in the place of the installed one in one atomic move. Running sessions keep working, and their next hook runs the new binary.
_Avoid_: overwrite, install, replace in place

**Mixed session**:
A session that was open during a swap. Its hooks run the new binary, and its MCP server and its plugin stay old until the coding agent restarts.
_Avoid_: stale session, half-updated session

**Add-only rule**:
The rule that a release only adds to what old and new code share: commands, MCP tools, files in the home, and the parts of the update check. It never removes one, renames one or changes its meaning. With it, each release works with every earlier version.
_Avoid_: backward compatibility, migration, breaking change policy

**Version warning**:
The line that a Claude Code session shows at its start when its plugin and the binary have different versions and the user may need to act. It names the command to run.
_Avoid_: mismatch error, version mismatch, update prompt

**Hook approval**:
The user's consent in Codex that lets the hooks of the Codex plugin run. It covers every file of that plugin, so a change to one file ends it.
_Avoid_: trust, hook review, permission

**Smoke test**:
The check that a downloaded binary starts and reports the version of its release, before the swap. A source build does not pass it. It guards against a binary that could never update again, which no later release could repair.
_Avoid_: self-test, sanity check, dry run

**Integrity check**:
The check that a downloaded binary must pass before it replaces the installed one: its bytes match the hash that its release publishes. It catches a broken download. It does not catch a release published from a stolen account.
_Avoid_: verification, signature check, checksum

**Roll forward**:
Repairing a bad release by publishing a higher version. A binary never installs a release that is not newer than itself, so there is no rollback.
_Avoid_: rollback, downgrade, revert

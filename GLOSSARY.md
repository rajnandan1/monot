# Monot

A recall layer for Claude Code: it hands a session the right past context at the right moment, without slowing the prompt.

## Language

### Memories

**Memory**:
A stored fact about a repo or a task that a later session may need.
_Avoid_: note, entity, event, chat summary

**Fact**:
A memory of one of five types: decision, preference, pointer, state, gotcha. A built-in memory is not a fact; it keeps Claude Code's own type.
_Avoid_: item, insight, learning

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

**Gotcha**:
A fact about surprising behavior someone discovered.
_Avoid_: lesson, tip, warning

**Identifier**:
An exact token that names a thing: ticket ID, PR number, file path, symbol, commit hash. The strongest recall key.
_Avoid_: keyword, entity, tag

**Address**:
A memory's stable ID that Claude can quote to expand or forget the memory. It names the memory's file, so renaming the file changes it and editing the text does not. Built-in memories and handoff records have one too.
_Avoid_: URI, link, handle, name

**Built-in memory**:
Claude Code's own per-project memory files and their MEMORY.md index. Monot indexes the topic files read-only; it never writes there and never copies them.
_Avoid_: native memory, Claude memory

**Global memory**:
A memory in no repo's scope. Every session may recall it. The `remember` tool writes one on request, and extraction writes a preference global when the fact holds in other repos too and the person's own words state it.
_Avoid_: shared memory, user memory (that is level 3)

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
The moment a new session takes over a task from an earlier session, usually in the same worktree.
_Avoid_: resume, continuation, context switch

**Handoff record**:
The level-1 memory that holds a task's current state: its goal, its identifiers, the last ask and the last answer (which carries now and next). Anyone may add a section by hand; it is kept.
_Avoid_: session summary, working memory, snapshot

**Task**:
What a handoff record belongs to: one branch of one repo identity, also known by its aliases. A trunk branch is never a task.
_Avoid_: work item, job, worktree

**Alias**:
A ticket ID that names a task, learned from the user's prompts. Always in upper case. A lower-case form in a prompt counts as the alias only when a handoff record that is not retired already has it.
_Avoid_: tag, label, ticket key

**Folder**:
The worktree root, the directory that holds `.git`. Never the hook's working directory, which wanders.
_Avoid_: cwd, directory, path

**Settled**:
The state of a session's branch after one completed turn on it, counted from the session's start or from its last branch change. Before its branch is settled, a session gets the branch's handoff record only when the prompt names one of the record's aliases, paths, PR numbers or commits.
_Avoid_: stable, confirmed

**Route**:
The way a handoff record reaches a session. Alias: the prompt names one of the aliases of a record of any branch of the session's repo. Sibling: the prompt names an alias that no usable record of the session's repo has, and a record of a sibling repo has it. Identifier: before the branch is settled, the prompt names one of the paths, PR numbers or commits of the branch's record. Settle: the branch is settled, so its record comes with the next prompt. Compact: the context was just compacted. File: no other route pushes a record, and the prompt names a document that a record of another task, in the session's repo or a sibling repo, also names.
_Avoid_: trigger, source, path route (the identifier route also matches paths), writer route

**Task hop**:
A session that switches to a new task's branch after it starts, so the branch it started on belongs to the previous task. A rename keeps the task; a hop changes it. A switch to a trunk branch is not a hop: the turn stays with the task it started on.
_Avoid_: branch switch, context switch

**Retired**:
The state of a handoff record whose task went idle. A retired record is never injected and never revived; a returning task gets a new record.
_Avoid_: expired, archived, stale

**Scope**:
The set of memories a session may recall: those of its repo identity, when it has one, plus global ones. A handoff record of a sibling repo is outside the scope and reaches a session only by the sibling route or the file route.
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

**Prompt path**:
The work that runs between the user pressing enter and Claude starting to answer. It has a time budget, and it makes no LLM call and no network call.
_Avoid_: hot path, critical path

**Skip rule**:
A rule that stops Monot for a session or a prompt. It is either a session skip or a prompt skip.
_Avoid_: blacklist, exclusion, filter

**Session skip**:
A skip rule that turns off every hook for a whole session, such as a headless session, so no hook writes anything, not even a record of the skip. The MCP tools still answer when Claude calls them: `remember` and `forget` change memory files, `flag` adds a flag, and each call is logged.
_Avoid_: disabled session, opt-out

**Prompt skip**:
A skip rule that drops recall for one prompt, such as a task notification or a prompt too short to search on. The skip is logged; a short prompt is still a turn and still gets a pick.
_Avoid_: ignored prompt, filtered prompt

**Task notification**:
A user turn that Claude Code sends itself when background work finishes. It is not a prompt: it never triggers recall, never counts as a turn and never becomes the last ask. The answer Claude gives after it is still the task's last answer.
_Avoid_: system prompt, background message

**Real prompt**:
A prompt the user typed that reaches the model. A task notification is not one, and neither is a built-in command such as `/model` or `/effort`, which never fires a hook.
_Avoid_: user message, turn (a turn also follows a task notification)

**Own words**:
The parts of a real prompt that the person typed. Text pasted into the prompt is not part of them (Claude Code wraps a paste in `<pasted_content>`), and neither is a prompt that a tool typed, such as an Orca coordinator's brief, hand-over or mail notice, or a prompt whose `origin` is not the person. Extraction keeps a preference global only when its reply quotes at least three of these words in a row.
_Avoid_: user text, typed text

**Named file**:
A local text file whose path a real prompt names, such as a handoff document the user wrote for the next session.
_Avoid_: attachment, shared file, linked file

**File-led prompt**:
A prompt with 10 words or fewer besides the paths of its named files, such as `do /tmp/handoff.md`. Its real ask is in the file.
_Avoid_: pointer prompt

**Headless session**:
A session started by `claude -p` or the SDK, with no person typing. Monot does nothing in it.
_Avoid_: batch session, non-interactive run, sdk session

**Hook cap**:
Claude Code's limit of 10,000 characters on the text one hook hands Claude. Over it, Claude gets a file path and a 2,000-character preview instead of the text.
_Avoid_: output limit, truncation, context limit

**Gate**:
The rule that decides whether a recalled memory is confident enough to inject. Silence is the default. The identifier rule is part of the gate, and a pick skips it.
_Avoid_: threshold (that is the number inside the gate), filter

**Identifier rule**:
The part of the gate that lets a candidate through, whatever its score, when its file name, name or description shares a ticket ID, a PR number or a path with the prompt.
_Avoid_: identifier route (that pushes a handoff record), identifier boost

**Recall line**:
The one line that stands for a memory in an injection, a pick or a search result: its type, date and address, then its body or its description.
_Avoid_: injected line, memory line

**Echo**:
A candidate whose recall line names a path that the prompt also names, and adds at most 2 identifiers that the prompt lacks. An echo is never injected, and a pick can be one too.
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
The one memory, or none, that an LLM chooses for a prompt in a background job that the prompt hook starts, off the prompt path. It reaches Claude with the result of the turn's first tool call that finds it ready, never inside a subagent, and a turn with no tool call drops it. A picked memory skips the gate. Picks are on only when `extract.toml` holds `pick = true`. The file that Monot writes holds that line, so a new install has picks on, and `pick = false` turns them off.
_Avoid_: prefetch, rerank, suggestion (that is a line for CLAUDE.md)

**History**:
The turns of past sessions that Claude searches and reads with the `history` tool, as far back as Claude Code keeps their transcripts. A turn is shown as its prompt, Claude's text and one line per tool call, after the secret scan. Monot keeps no transcript of its own.
_Avoid_: transcript search, session log, archive

**History cache**:
The searchable cache built from the transcripts that Claude Code keeps, so that a `history` search does not read every transcript. It holds only text that passed the secret scan, and it can be deleted and rebuilt at any time. When Claude Code deletes a transcript, the cache drops that transcript's turns at the next `history` call or the next daily stats run.
_Avoid_: index (that is built from the memory files), transcript store, archive

**Session ledger**:
The per-context-window record of which memories were already injected or added by the hot cache, and which handoff records the window created, so none is injected twice. It is cleared with the context, on clear and compact.
_Avoid_: seen-set, cache

**Hot cache**:
Experimental, and off unless `extract.toml` holds `hot = true`. Up to 3 memories that the session start hook adds to Claude's context on startup, clear and compact, before any prompt: the memories of the session's scopes that the used signal said yes to in 3 or more sessions, the most sessions first, then the latest yes, in a budget of 1,500 characters. It skips what recall would drop, never holds a handoff record, and puts each memory in the session ledger. Its `hot` log line is neither an injection nor a pick, so the uses file never counts it. Daily stats count it apart: `hot_delivered`, `hot_used` (the used signal over the answered turns of its context window, from the hot line to the next compaction) and the `hot` part of the added tokens._Avoid_: L0, tier, hot path (that is the prompt path), pinned memories, preload

**Habit list**:
The lines that the `habits` session start hook adds on startup, clear and compact: one line per global preference and per preference of the session's repo, as address and description. It has its own hook, so the hook cap applies to it alone.
_Avoid_: index (that is the search cache), hot cache, rules list

**Demotion**:
The part of the gate, off unless `extract.toml` holds `demote = true`, that drops a candidate the uses file shows delivered 5 or more times and never used, unless the identifier rule passes it. The recall log line counts the drops as `demoted`.
_Avoid_: decay, penalty, blocklist

### Writing

**Capture**:
Writing the handoff record at the end of each turn, without an LLM: identifiers from the turn's tool calls and assistant text, the last ask, the last answer. Until a session is pushed a record that others wrote, it adds only identifiers and aliases, behind the record's own.
_Avoid_: extraction, snapshot

**Extraction**:
Turning a session's new turns into facts, off the prompt path, once the session has ended or gone quiet.
_Avoid_: capture, summarization, ingestion

**Dedupe**:
The step in extraction that compares each proposed fact with the existing memories most like it, and writes the fact new, skips it as a repeat, or replaces an existing fact with a merged text. Global memories can be replaced, never reconciled. Built-in memories and handoff records are never replaced.
_Avoid_: merge, consolidation, cleanup

**Reconcile**:
The part of dedupe that rewrites each other memory of the repo that a new fact makes out of date. It can reach the memories the session received, even when no fact looks like them. A memory whose last change is later than the end of the session's last turn is newer than the fact and wins where they disagree. Reconcile also gets each flagged memory of the repo with its flag's note, and can rewrite it from the note whatever its last change.
_Avoid_: strike (that is a failed extraction run), update, sync

**Replaced copy**:
The old text of a fact that dedupe or a restore rewrote, kept beside it as `replaced/<stem>.<UTC second>.md`. `monot restore <address>` lists a fact's replaced copies and puts one back; the text it overwrites becomes a replaced copy too. Forget deletes them with the fact.
_Avoid_: backup, version, history

**Flag**:
Claude's report, through the `flag` MCP tool, that a memory is wrong or out of date, with a short note on what is true now. A flagged memory is not injected and not picked until its file changes, such as by a rewrite, or 14 days pass. The next extraction run of its repo hands the memory and the note to reconcile. The flag lives in `flags.jsonl` in the home and in the index, so recall reads no new file.
_Avoid_: report, downvote, strike (that is a failed extraction run)

**Provider**:
The LLM service that extraction and picks send session text to. Monot has one, the Plan provider: SessionStart writes `provider = "claude-code"` to `extract.toml` when the file is missing, and never replaces a file that exists.
_Avoid_: vendor, backend, model (one provider serves many models)

**Plan provider**:
The provider reached through the user's own `claude` program and the account it is logged in to, usually a Claude plan, so the home stores no key.
_Avoid_: Claude Code provider (Anthropic does not permit "Claude Code" as a name), claude -p provider, subscription provider, local provider

**Quiet**:
A session whose transcript's last line with a timestamp is at least 30 minutes old. A quiet session can still resume; its later turns are extracted when it goes quiet again.
_Avoid_: idle, finished, stale

**Due**:
A queued session that extraction should take now: it has turns past its cursor, it is not failed, and it has ended or is quiet.
_Avoid_: pending, ready, backlog

**Cursor**:
How far extraction has read a session's transcript. Writing the default settings file moves it to the end of each queued transcript, so those turns count as read. The next run sends the whole session again, with the part before the cursor marked as context, and asks only for facts from the turns past it.
_Avoid_: offset, checkpoint, watermark

**Strike**:
A failed extraction run that is the session's own fault: too long for the model, a reply still invalid after one retry, a reply cut off or filtered, or a call to the Plan provider that runs past its 300 s deadline. The cursor stays; after 3 strikes the session is marked failed and never taken again. Any other failure stops the whole run instead, with every cursor where it was.
_Avoid_: error, retry

**Suggestion**:
A line that extraction proposes for a repo's CLAUDE.md, kept in a per-repo file until the user applies or drops it with `monot suggestions`. Applying appends the line to CLAUDE.md at the folder root. It is never a fact and never recalled.
_Avoid_: rule (a rule lives in CLAUDE.md), tip, recommendation

**Own tool call**:
A call Claude makes to one of Monot's six MCP tools: recall, remember, forget, flag, stats or history. Extraction and picks never see one, since a memory about using memory is noise and a remembered fact is already stored.
_Avoid_: self call, meta call, memory tool use

**Secret scan**:
The check every text Monot stores or sends goes through, using gitleaks' rules. A hit drops a fact; in a handoff record, in extraction's input or in a turn that `history` returns it is replaced by `[REDACTED:<rule-id>]`.
_Avoid_: sanitizer, secret filter, DLP

### Measuring

**Eval set**:
The cases and handoff pairs, with their labels, used to measure precision, misses, false injections, carry-over and latency.
_Avoid_: test set, benchmark, fixtures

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
The mechanical check that an injected memory was used: the next assistant turn quotes its address, expands it, or repeats one of its identifiers that the prompt lacked. The prompt lacks an identifier unless its text holds it with no letter, digit, `_` or `-` right after it, and a queued prompt, which has no transcript line of its own, gets no turn. It only sends a label to a person when it disagrees with the judge.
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
A handoff record push that arrives after a turn on its branch already edited a file or made a commit.
_Avoid_: slow push, missed push

**No-harm change**:
A change that cannot make a session worse by design. It never removes or rewrites what a session gets today, unless a mechanical check proves the old thing broken. It adds no time on the prompt path and no LLM call, and it can be undone. A memory that loses a slot to a higher score is not harm.
_Avoid_: safe change, sure win, absolute improvement

**Daily stats**:
One row of counts per day that the binary keeps in the home, so Claude can say how Monot performed. The counts come from the log and the transcripts by mechanical checks only, never from a judge. From 0.17.0 a row also holds the added tokens, the cached input share and the split by model, and the `stats` tool and `monot stats` show the cost per used memory after the totals.
_Avoid_: metrics, telemetry, analytics, dashboard

**Added tokens**:
An estimate of the tokens that the gate's injections, the delivered picks, the handoff record pushes and the hot cache of a day added to context windows, each counted apart: their characters divided by 4. The log records the characters from 0.17.0 on, so an older line counts 0.
_Avoid_: token cost, context size

**Cached input share**:
The share of a day's input tokens that came from the prompt cache: `cache_read_input_tokens` over the sum of `input_tokens`, `cache_creation_input_tokens` and `cache_read_input_tokens`, from the `usage` of each assistant message in the transcripts. A message counts once, however many lines Claude Code writes for it. It covers the turns that started that day, in the sessions with a log line that day.
_Avoid_: cache hit rate

**Split by model**:
The daily row's counts per model. A turn's model is the `message.model` of its first assistant message that names one; `<synthetic>` names none. A session counts once a day under each model that answered one of its turns that day, and an injection and its used signal count under the model that answered its turn.
_Avoid_: model breakdown, per-model metrics

**Cost per used memory**:
The extraction cost of the days shown, divided by their used-signal yes, of injections and picks together. It shows whether extraction pays back.
_Avoid_: cost per hit, ROI

**Uses file**:
`uses.jsonl` in the home: one line per memory with `delivered` (the gate's injections and the delivered picks), `used` (the used signal's yes), `sessions_used` (the sessions with a yes) and `last_used` (the local day of the last yes, or null). The stats job rewrites it whole from the whole log on each run. A day that ended more than 72 hours ago keeps its counts in `stats/uses-days.jsonl`, so a run reads only the transcripts of the later days; the first run counts every day the log holds. A push, a hot cache line or any other kind of log line counts nothing. The stats job also copies the file into a table of the index, where the hot cache and demotion read it, so the prompt path reads no new file.
_Avoid_: usage table, hit counts, use counts

**Dashboard**:
The live terminal screen that `monot dashboard` opens, with three tabs: the Overview tab, the Live feed tab and the Trends tab. It shows how often memory reaches Claude, what Monot is doing now, whether anything is stuck, and how the last 30 days went.
_Avoid_: TUI, monitor, console, stats view

**Overview tab**:
The first tab of the dashboard: the share of the prompts of the last 24 hours that got a memory, by recall or by pick only, with prompts per hour, hook time, the most used memories and the health checks. A prompt got a memory by recall when its `recall` log line injected one, and by pick only when it did not and a `deliver` line of its session followed within 180 seconds. A pushed handoff record is in the `injected` list of its recall line, so its prompt counts by recall; the count of pushes also shows on its own.
_Avoid_: home screen, summary page, main view

**Live feed**:
The list on the dashboard's second tab with one line for each thing Monot did: a prompt that got a memory, a pick that Monot dropped, a session start list, a tool call, an extraction outcome, a redaction, an error or an update. A run of prompts that got no memory is one line with their count. Bookkeeping lines of the log, such as each dedupe decision, are left out.
_Avoid_: log view, activity stream, event list, tail

**Health check**:
One entry on the Overview tab that says whether one part of Monot needs a look: fine, or a warning with the one fact behind it. The dashboard has three, for errors, extraction and updates. A warning clears by itself when its cause passes.
_Avoid_: alert, alarm, status, monitor

### Updating

**Monot**:
The product: the binary and the plugin together.
_Avoid_: OpenRecall (the name before version 0.15.0)

**Binary**:
The one program that does all of Monot's work. The hooks, the MCP server and the update check all run it.
_Avoid_: CLI, executable, tool

**Plugin**:
The Claude Code configuration that points a session's hooks and its MCP server at the binary. It holds no logic.
_Avoid_: extension, integration, hooks (those are one part of it)

**Release**:
One published version of Monot: a binary and the plugin that belongs to it. The update check installs nothing else.
_Avoid_: build, deploy, drop, tag

**Version**:
The one number that a release carries. The binary and the plugin of a release hold the same version, and each release has a higher version than every release before it.
_Avoid_: build number, plugin version, binary version

**Release binary**:
A binary that the release workflow built and published. Only a release binary runs the update check.
_Avoid_: official build, production build

**Source build**:
A binary that somebody built from source, outside the release workflow. It never runs the update check, so its owner updates it by hand.
_Avoid_: dev build, local build, debug build

**Install command**:
The one line that a user runs to put the newest release binary on a Mac. It serves a first install, a repair by hand, and the move from a source build to a release binary.
_Avoid_: installer, setup script, bootstrap, first install's command

**Update check**:
The background work that looks for a newer release and installs it. It has two steps: the binary step, then the plugin step. It never runs on the prompt path.
_Avoid_: auto-updater, upgrade, sync

**Binary step**:
The first step of the update check: it finds a newer release, downloads its binary, checks it and swaps it in.
_Avoid_: self-update, download step

**Plugin step**:
The second step of the update check: it asks Claude Code to update the plugin when the plugin is older than the binary.
_Avoid_: plugin sync, marketplace update

**Off switch**:
The user's setting that stops the whole update check, the binary step and the plugin step. It does not reach Claude Code's own plugin auto-update.
_Avoid_: opt-out, kill switch, disable flag

**Attempt**:
One run of the binary step, whatever its result. A failed attempt still counts, so a broken release cannot make a machine download on every session start.
_Avoid_: try, check (the update check holds both steps), poll

**Swap**:
Putting a downloaded binary in the place of the installed one in one atomic move. Running sessions keep working, and their next hook runs the new binary.
_Avoid_: overwrite, install, replace in place

**Mixed session**:
A session that was open during a swap. Its hooks run the new binary, and its MCP server and its plugin stay old until Claude Code restarts.
_Avoid_: stale session, half-updated session

**Add-only rule**:
The rule that a release only adds to what old and new code share: commands, MCP tools, files in the home, and the parts of the update check. It never removes one, renames one or changes its meaning. With it, each release works with every earlier version.
_Avoid_: backward compatibility, migration, breaking change policy

**Version warning**:
The line that a session shows at its start when its plugin and the binary have different versions and the user may need to act. It names the command to run.
_Avoid_: mismatch error, version mismatch, update prompt

**Smoke test**:
The check that a downloaded binary starts and reports the version of its release, before the swap. A source build does not pass it. It guards against a binary that could never update again, which no later release could repair.
_Avoid_: self-test, sanity check, dry run

**Integrity check**:
The check that a downloaded binary must pass before it replaces the installed one: its bytes match the hash that its release publishes. It catches a broken download. It does not catch a release published from a stolen account.
_Avoid_: verification, signature check, checksum

**Roll forward**:
Repairing a bad release by publishing a higher version. A binary never installs a release that is not newer than itself, so there is no rollback.
_Avoid_: rollback, downgrade, revert

<p align="center">
  <img src="assets/logo/monot-symbol.svg" alt="The Monot symbol" width="120">
</p>

# Monot

About the name: monot is Assamese for 'remember'.

Monot gives a new Claude Code session the state that the last session on the same task left. A task is one branch of one repo.

Without Monot, a new session starts blank. It does not know the ticket, the pull request (PR), the commands that worked, or what you asked last. So you type it all again in your first few prompts.

Monot keeps a handoff record for each task. A handoff record holds the goal, the identifiers, the last ask and the last answer. Identifiers are exact names, such as tickets, PRs, commits, paths and commands. When a new session continues a task, Monot gives it the handoff record. On each prompt, Monot also finds the few stored memories that match the prompt.

Monot is a Claude Code plugin and one small Rust binary, `monot`. The plugin holds hooks and an MCP server. A hook is a command that Claude Code runs at a fixed moment, for example when you send a prompt. An MCP server gives Claude tools that it can call. MCP stands for Model Context Protocol. Every hook and the MCP server run the `monot` binary.

Claude's answer never waits for a model call from Monot. Monot keeps your memories and handoff records as plain Markdown files under `~/.monot/`. Two features send text to Anthropic through your own `claude` program, the command that runs Claude Code. [Extraction](#extraction) is on by default. It sends the short form of each finished session: your prompts, Claude's text and one line per tool call. It also sends the stored memories that are most like the new facts, so that Monot does not store one fact twice. [Picks](#picks) are on by default too. A pick sends the short form of the session so far, your prompt, and the name and description of each memory that it can choose from, so that an LLM can choose one more memory for the prompt. When your prompt has 10 words or fewer besides file paths and names a document, such as a `.md` file, the pick also sends the text of that document. One more part of Monot goes online: the [update check](#update) of a release build (the binary that the install command downloads) asks github.com for the latest release when a session starts and at most once in 24 hours. It runs `claude plugin update` to update the Monot plugin. While the plugin is older than the binary, a later session start can run that command again within the 24 hours. The update check sends no prompt, memory or session text. The `extract = false` and `pick = false` lines in `~/.monot/extract.toml` do not stop it, but `MONOT_UPDATE=0` does. Nothing else leaves your machine.

## What Claude sees

This example is made up. Yesterday a session worked on ticket ABC-12, on the branch `abc-12-empty-rows`. Today you open a new session in the same repo. You type `pick up ABC-12, the Windows job still times out`. Before Claude reads your prompt, Monot adds this text to its context:

```
Handoff record for branch abc-12-empty-rows, last written 2026-09-30T17:42:08Z by an earlier session on this task (github.com/acme/exporter/handoffs/abc-12-empty-rows). It reflects what was true then; check the working tree before acting on it.

## Goal
Fix ABC-12 so exports stop failing on empty rows
## Identifiers
tickets: ABC-12
prs: #48
paths: src/export.rs, tests/export.rs
commands:
- cargo test export
## Last ask
open the PR and wait for CI
## Last answer
Opened #48. CI passes except the Windows job, which times out in `cargo test export`. Next: find out why Windows is slow.

Recalled memories from earlier sessions (Monot). They reflect what was true when written. Full text: mcp__plugin_monot_monot__recall with the address.
- gotcha 2026-09-28 github.com/acme/exporter/windows-runner-timeout: The Windows CI runner kills any single test that runs longer than 60 s.
```

The first part is the handoff record for the branch. The last line is one recalled memory. Claude now starts with the PR number, the failing command and a likely cause. You did not type any of it again.

## Install

You need macOS on Apple silicon.

```sh
# Download the latest release of the monot binary into ~/.local/bin.
curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh

# Add this repo as a plugin marketplace, so Claude Code can find the plugin.
claude plugin marketplace add rajnandan1/monot

# Install the plugin: the hooks and the MCP server. They all run the binary.
claude plugin install monot@monot
```

The first command is the install command. It downloads the latest release, checks its SHA-256 hash, and puts the binary at `~/.local/bin/monot`. It needs no Rust.

The plugin holds only configuration. Every hook and the MCP server run `monot`, so `~/.local/bin` must be on your `PATH`. If a session cannot find `monot`, the session tells you when it starts.

Claude Code can also do the install for you. Copy this prompt into a Claude Code session. Claude Code then shows each command before it runs it:

```text
Install Monot, the memory plugin for Claude Code, on this machine. Show me each command before you run it.

1. Run `uname -sm`. Monot supports only macOS on Apple silicon, which prints `Darwin arm64`. If it prints anything else, stop and tell me.
2. Run the install command: `curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh`
3. Check that `~/.local/bin` is on my PATH. If it is not, ask me before you edit any shell profile.
4. Run `monot version`. It must print a version number.
5. Run `claude plugin marketplace add rajnandan1/monot`.
6. Run `claude plugin install monot@monot`.
7. Tell me to restart Claude Code or start a new session, because the hooks load when a session starts.
8. Tell me how to check the install: open a session in a git repo, on a branch other than main or master. Send one prompt and wait for the answer. Then run `find ~/.monot/repos -path '*/handoffs/*.md'`. It must list a handoff record for that branch.
```

To check that Monot works:

1. Open a Claude Code session in a git repo, on any branch except `main` or `master`.
2. Send one prompt.
3. Wait for Claude to finish its answer.
4. Run the command below. It lists the handoff records. One of them must be for your branch.

```sh
find ~/.monot/repos -path '*/handoffs/*.md'
```

### Update

Monot updates itself in the background. It looks for a new release at most once in 24 hours. It replaces the binary first, then it updates the plugin. While the plugin is older than the binary, a later session start tries the plugin update again, with no 24-hour limit. Sessions that were open before an update get the new MCP server and plugin after a restart of Claude Code.

To turn off the update check for every session, set `MONOT_UPDATE` to `0` in the `env` key of `~/.claude/settings.json`:

```json
{
  "env": {
    "MONOT_UPDATE": "0"
  }
}
```

If you turned on Claude Code's own auto-update for the `monot` marketplace, turn it off there too. `MONOT_UPDATE` does not reach it.

A source build never updates itself.

To update by hand, run the install command again. For the plugin, run `claude plugin update monot@monot`.

When the plugin and the binary have different versions and you must act, the next session tells you when it starts. It also gives you the command to run.

### Build from source

To build the binary from source, you need Rust. This command builds it from this repo into `~/.local/bin`. `--locked` builds with the exact dependency versions in `Cargo.lock`.

```sh
cargo install --locked --git https://github.com/rajnandan1/monot --root ~/.local
```

A source build never updates itself. To move from a source build to a release binary, run the install command.

## How it works

### Handoff records

A task is one branch of one repo. `main` and `master` are never tasks.

At the end of each turn, Monot updates the handoff record of the task in the background. A turn is one prompt and Claude's full answer to it. The record is the file `~/.monot/repos/<host>/<owner>/<repo>/handoffs/<branch>.md`. In the example above, `<host>/<owner>/<repo>` is `github.com/acme/exporter`. A `/` in the branch name becomes `--` in the file name.

Before Monot writes a record, it replaces each secret with `[REDACTED:<rule-id>]`. It finds secrets with the rules of gitleaks, a secret scanner.

Monot injects a handoff record only when the new session shows which task it is on. To inject means to add text to Claude's context before Claude reads your prompt. The session shows its task in one of five ways:

- A prompt names one of the tickets in the record. Monot injects the record with that prompt. The ticket can be in upper case, such as `ABC-12`. It can also be in lower case inside a path or a file name, such as `docs/handoff-abc-12.md`, but only when a record already has the ticket.
- Before the session finishes a turn on the branch, a prompt names one of the paths, PR numbers or commits in the record of the branch. Monot injects the record with that prompt. A path must include its folder, such as `src/export.py` or `@src/export.py`. A prompt of 2,000 characters or more does not count, because it is usually pasted text.
- The session finishes one turn on the branch of the record, without a switch to another branch. Monot injects the record with the next prompt. The second and third ways have one exception. If a prompt names a ticket that the record of the branch does not have, Monot does not inject that record with the prompt.
- A prompt names a ticket that no eligible record of this repo has, and an eligible record of another repo with the same owner has it. A record is eligible when this context window did not get it yet, it is not retired, and it is not a record that only this session wrote. For example, a session in `github.com/acme/web` gets a record of `github.com/acme/api`. Monot injects that record with the prompt. Its header names the other repo and its folder, because the paths in the record are paths of that repo.
- None of the first four ways injects a record, and a prompt of under 2,000 characters names a document (`.md`, `.txt`, `.rst`, `.org` or `.adoc`) that the record of another branch also names. That record can be in this repo or in another repo with the same owner. Monot injects the newest such record with the prompt. Its header says that the record belongs to another task.

The fourth and fifth ways have a risk. When one owner has a public repo and a private repo, a record of the private repo can reach a session of the public repo. Claude could then repeat private text in a commit, a PR or an issue of the public repo. Monot cannot see which repo is public.

The rest of the rules for handoff records:

- Monot injects each record at most once per context window. The context window is all the text that Claude sees at one time: the conversation so far and the text that hooks add.
- Claude gets at most about 800 tokens of the record. If the record is longer, Monot cuts it and ends it with `[...]`.
- The record is plain Markdown. You can add your own section to it by hand. Monot keeps your section when it updates the record.
- If no session updates a record for 7 days, Monot retires the record. It moves the record to `handoffs/retired/`.

### Branches and worktrees

Monot follows the branch that a worktree is on. So you can use one worktree for many tasks, one after the other:

- When you switch to a new branch, Monot starts a new record for it at the end of the next turn. The record of the old branch does not change.
- When you come back to an old branch, Monot injects its record again. The first three ways above apply: a prompt that names one of its tickets, a prompt that names one of its paths, PR numbers or commits, or one finished turn on the branch.
- A session does not get a record that only it wrote, because its context already holds that work. After `/clear` or a compaction, the session gets the record again. In a compaction, Claude Code replaces the earlier part of the conversation with a summary, so that the context window has room again.
- If the record of a branch retired before you come back, Monot starts a new record for the branch.
- Facts and Claude Code's built-in memory belong to the repo, not to a branch. Every branch and every worktree of the repo can recall them.
- A worktree is on one branch at a time. All sessions that are open in the worktree follow that branch. When one session switches the branch, the other sessions move to the new task too.

A rename keeps the record. If the old branch does not exist when Monot sees the switch, Monot treats the switch as a rename, such as `git branch -m`. It then moves the old record to the new branch name. Monot sees a switch at the end of the next turn. So delete an old branch only after one turn finishes on the new branch.

### Recalled memories

On each prompt, Monot also looks for stored memories that match the prompt. This step is recall. Recall looks in three places:

- The facts that Monot wrote for the repo, under `~/.monot/repos/<host>/<owner>/<repo>/`.
- Claude Code's built-in memory for the repo, in `~/.claude/projects/<slug>/memory/`. Here `<slug>` is the folder name that Claude Code gives the project. Monot only reads these files, and it skips `MEMORY.md`.
- Global memories, under `~/.monot/global/`. A global memory belongs to no repo, so every repo may recall it.

A fact is a memory that Monot writes itself. Each fact has one of five types:

- `decision` records what someone decided, and why.
- `preference` records how you want the work done.
- `pointer` records where something lives in the repo, as a path and a symbol name.
- `state` records the status or the next step of a ticket, PR or branch. A state fact expires 14 days after Monot writes or replaces it.
- `gotcha` records surprising behavior that someone found.

Recall searches all three places through the index, `~/.monot/index.db`. The index is a cache of the Markdown files. Monot updates the index from the files on every prompt. You can delete the index at any time.

Recall reads a PR URL in the prompt as its PR number, such as 345 for `https://github.com/acme/web-app/pull/345`, when the number has 3 to 6 digits.

Recall gives each memory it finds a score. The score tells how well the memory matches the prompt. Then a rule, the gate, decides which memories Monot injects:

- The gate allows at most 3 memories, about 400 tokens in all.
- The gate allows a memory with a score of 1.50 or more. This number is the threshold.
- The gate also allows a memory with a lower score when its file name, name or description shares a ticket ID, a PR number or a path with the prompt. This is the identifier rule.
- The gate allows nothing while the index holds fewer than 10 memories. This count covers all repos together.

If no memory passes the gate, Monot injects nothing. Monot also does not inject a memory whose line only points at a path that the prompt already names. Such a memory is an echo.

The score does not grow when the index grows. So one threshold works at every index size.

Each injected memory is one line: `- <type> <date> <address>: <text>`. The address is a stable ID for the memory, such as `github.com/acme/exporter/windows-runner-timeout`. Claude can use the address to read the full memory. For a fact that Monot wrote, Claude can also use the address to forget it. An address that starts with `builtin/` is a file of Claude Code's built-in memory, and `forget` refuses it: you edit or delete that file yourself. The text is the whole memory if it fits in the space that the other lines leave in the 400 tokens. If not, the text is the memory's description, cut to at most 200 characters. When those 200 characters leave room, the line ends with `(also names: …)`: the paths, ticket IDs and other identifiers of the memory that the description lacks. This line is the recall line. A pick and a `recall` search show a memory in the same form.

These limits are not settings. They are constants in `src/index.rs`:

- `MAX_LINES` is 3. It is the most memories that Monot injects on one prompt.
- `MAX_CHARS` is 1040 characters, about 400 tokens.
- `GATE` is 1.50, the threshold. The eval picked this number. The eval is the set of Python scripts in `eval/` that measure how well recall works.
- `MIN_ROWS` is 10. Below this index size, Monot injects nothing.

To change a limit, edit its constant in a clone of this repo. Then reinstall from the clone:

```sh
cargo install --locked --force --path . --root ~/.local
```

Monot does not inject a memory in these cases:

- Monot already injected the memory in this context window. The context window is all the text that Claude sees at one time.
- The same session wrote the memory.
- The memory is a state fact, and its `expires` date is in the past.
- The memory is a pointer, and the path that it cites no longer exists.
- The memory is a pointer, and none of the source files that it cites still contains its code symbol. A code symbol is a name in backticks, such as `snake_case`, `camelCase`, `Type::item` or `call()`.

Monot does no recall for these prompts:

- A prompt of fewer than 4 words that holds no identifier.
- A slash command with no arguments.
- A task notification. Claude Code sends this message to itself when background work finishes.
- A prompt inside a subagent. A subagent is a helper agent that Claude starts for one part of the work, with its own context window.

### MCP tools

The hooks inject very little: one handoff record, and at most 3 one-line memories per prompt. With [picks](#picks) on, a pick adds at most one more memory per prompt. This keeps prompts fast and Claude's context small. But sometimes Claude needs more:

- Claude needs the full text of a memory.
- Claude needs a memory that the gate blocked.
- You want to save a fact now.

A hook cannot help here, because Claude cannot call a hook. Claude can call an MCP tool.

The plugin also starts an MCP server, `monot mcp`. The server is the same binary, and it reads the same `~/.monot/`. The plugin install configures the server, so you do nothing extra. The server gives Claude four tools:

- `recall` takes an address or some words. With an address, it returns the whole memory. A recall line that Monot cut to 200 characters still carries its address. So Claude calls `recall` to read the rest. With other words, `recall` finds the memories that match and skips the gate. It returns 5 memories, or up to 20 if Claude asks for more.
- `remember` stores a new fact. Claude gives the fact a type, a scope and a description. The type is `decision`, `preference`, `pointer`, `state` or `gotcha`. The scope is `repo` or `global`. The description states the fact with its main identifier in at most 150 characters. A longer description gets an error that gives its length, and Claude writes a shorter one. `remember` refuses a description or text that holds a secret. `remember` stores the fact at once. [Extraction](#extraction) also writes facts, after a session ends.
- `forget` deletes one fact that Monot wrote. Claude gives the address of the fact.
- `stats` shows one row of counts per day. Ask Claude how Monot did today or this week, and Claude answers from counts that stay on your machine.

The tools run only when Claude calls them. You do not call them yourself. Instead, you tell Claude, for example, "remember that the Windows runner kills tests after 60 s". Claude then calls `remember`.

Claude sees the tools as `mcp__plugin_monot_monot__recall`, `__remember`, `__forget` and `__stats`. Claude Code has a "don't ask" permission mode. In that mode, Claude Code denies these tools until you allow them. For example, you can allow them in `~/.claude/settings.json`:

```json
{
  "permissions": {
    "allow": [
      "mcp__plugin_monot_monot__recall",
      "mcp__plugin_monot_monot__remember",
      "mcp__plugin_monot_monot__forget",
      "mcp__plugin_monot_monot__stats"
    ]
  }
}
```

### Extraction and picks

Extraction is a background worker that reads a session after it ends, or after 30 minutes without a new line in its transcript, and writes the facts that a later session would still need. A pick is one extra memory that an LLM (a large language model, such as Claude) chooses for your prompt in the background. Both are on by default for a new install. Both send text to Anthropic through your own `claude` program: extraction sends your session and some stored memories, and a pick sends your prompt, the session so far, the names and descriptions of stored memories, and sometimes a document that your prompt names. [Configuration](#configuration) has the keys that turn them off, and all the details.

## Configuration

Monot reads its settings from `~/.monot/extract.toml`. The settings control [extraction](#extraction), the background worker that writes facts after a session ends, and [picks](#picks), one extra memory that an LLM chooses for each prompt. The provider is the program that Monot sends its model calls through. The only provider is `claude-code`: your own `claude` program. When a session starts and `~/.monot/extract.toml` does not exist, Monot writes the file with the three lines below. With this file, extraction and picks are both on. No line in it turns extraction on: extraction is on because the file has no `extract = false` line.

```toml
provider = "claude-code"
pick = true
pick_cap = 10
```

Monot never replaces a file that exists, so you can edit it. The file below sets every key that Monot reads, each with an example value:

```toml
# The provider is your own claude program. It is the only provider.
provider = "claude-code"
# A model ID that claude --model accepts. Without this line, Monot uses claude-sonnet-5-5.
model = "claude-opus-5-5"
# Extraction is on with or without this line. Change true to false to turn extraction off.
extract = true
# Turns picks on. The file that Monot writes has this line. In a file with no pick line, picks are off.
pick = true
# The most pick calls in one context window. Without this line, the limit is 10.
pick_cap = 10
```

A context window, which the `pick_cap` comment names, is all the text that Claude sees at one time. Put each comment on a line of its own, with `#` as the first character. Monot does not read a comment at the end of a line as a comment. For example, Monot reads `pick = true  # on` as a value other than `true`, so picks stay off. It reads `extract = false  # off` as a value other than `false`, so extraction stays on.

You can turn off each feature that calls a model, or Monot's hooks:

- To turn extraction off for good, add the line `extract = false` to `~/.monot/extract.toml`. Picks keep their own setting. Do not delete the file: Monot writes it again, with extraction on, when the next session starts, and it then skips the sessions that wait for extraction. While extraction is off, Monot still adds each session to the list of sessions that wait for extraction. To turn extraction on again, remove that line or change it to `extract = true`. The worker then also extracts the sessions that joined the list while extraction was off, if Claude Code still has their transcripts. Each of them costs the same `claude -p` calls as any other session.
- To turn picks off, set `pick = false` in the same file. Extraction keeps its own setting.
- To turn Monot's hooks off for one session, start Claude with `MONOT=0 claude`. [Disable or remove Monot](#disable-or-remove-monot) says what still works.

### Extraction

Extraction writes the facts that a later session would still need. A background worker reads each finished session and sends it to Claude through your own `claude` program. So Anthropic sees your session text. Extraction needs no API key. It needs the `claude` program on your `PATH`, logged in. If your `claude` program is logged in with a Claude plan, the calls count against the usage limits of your plan and cost nothing extra. If it is logged in with an Anthropic Console account, the calls are billed as API usage. Claude's answer never waits for the worker.

Extraction is on by default and needs no setup. Monot writes `extract.toml` when it is missing, and extraction runs unless the file holds the line `extract = false`. To turn extraction off, add that line. To use another model, add a line such as `model = "claude-opus-5-5"`, with a model ID that `claude --model` accepts. Without a `model` line, Monot uses `claude-sonnet-5-5`. The [Picks](#picks) section says how to turn picks off.

If your `extract.toml` has a `base_url` line and no `provider` line, it is a file from before version 0.16.0, when `base_url` named a model API. Monot keeps the file but ignores `base_url`: extraction and picks send your text through your `claude` program to Anthropic, not to that API. Monot also ignores the file's `model` line, because that model ID is the API's, and uses `claude-sonnet-5-5`. To choose a model there, add the line `provider = "claude-code"`, or delete the `base_url` line.

When Monot writes `extract.toml`, it marks the sessions that already wait for extraction as read, so a session that ended before then is not sent. If such a session continues later, the worker sends its earlier turns as context and asks for facts only from the new turns. If Monot cannot mark every waiting session, it does not write the file, and the next session start tries again. The sessions that it already marked stay marked.

Monot marks sessions as read only when it writes a missing `extract.toml`. While your file holds `extract = false`, Monot still adds each session in a git repo to the list of sessions that wait for extraction, one file per session in `~/.monot/extract/`. When you delete that line, the worker sends those sessions too.

Each time the worker reads a session, it makes up to two calls to the model. The first call writes the facts. The second call compares them with your stored memories, so that one fact is not stored twice. Monot skips the second call when there is nothing to compare: there is no new fact, or no stored memory to compare a fact with. When the reply to a call is not in the form that Monot asked for, Monot sends that call once more. So one read makes at most 4 calls in all. For each call:

- Each call runs `claude -p` with no tools and no settings files, and Claude Code saves no transcript of the call.
- Monot removes `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` and the cloud provider variables, such as `CLAUDE_CODE_USE_BEDROCK`, from each call. If one of them were set, it would win over the login of your `claude` program.
- Monot stops a call that runs longer than 5 minutes. The session then gets a strike, a failed try that Monot counts, and the worker logs a line whose `strike` field is `deadline`. A later run of the worker tries the session again. A second reply in the wrong form also gives the session a strike. After 3 strikes in a row, Monot marks the session as failed and does not read it again.

A successful run that calls the model logs its tokens to `~/.monot/log/monot.jsonl`. The `cost` field is 0 for every call, because Monot gets no price for these calls. It is 0 also when your login is an Anthropic Console account, which is billed. So the log does not show what your account is billed.

The worker reads a session only once the session ends, or once its transcript has had no new line for 30 minutes. These steps show one run:

1. Start a new Claude Code session in a git repo.
2. Send one prompt and wait for the answer.
3. End the session.
4. In `~/.monot/log/monot.jsonl`, find the newest line whose `event` field is `extract`. It appears when the run ends, and it is about your session when no other session waits for extraction. A successful run has a `to` field on this line: how many bytes of the session's transcript the worker has read. A line with a `strike` or `stop` field says why a run failed, for example because `claude` is not logged in. A line with an `off` field says why extraction is off, and it names no session.

The worker starts each time a session starts or ends, and after each turn. It takes each session that ended, or that is quiet. Quiet means that the last line of the session's transcript is 30 minutes old or older, by the line's `timestamp`. While a session has turns that the worker did not read, the worker checks again each minute. When no such turns are left, the worker stops. The worker reads only the turns that it did not read before. It sends the earlier turns too, but only as context. Only one worker runs at a time.

The worker sends a short form of the session. The short form holds your prompts, Claude's text, and one line per tool call. A tool line keeps the first 200 characters of the call. An MCP call with a text body, such as a comment, keeps the first 1,000 characters of the body. The short form also holds Claude's text and tool calls after a task notification. A task notification is the message that Claude Code sends to itself when background work finishes. The text and tool calls go under a line that holds none of the notification's own text. The short form holds no tool output, and it leaves out calls to Monot's own tools, `recall`, `remember`, `forget` and `stats`. Monot replaces each secret in it with `[REDACTED:<rule-id>]` first.

The second call to the model stops duplicate facts and fixes old ones. This step is dedupe. Dedupe compares each new fact with the 10 most similar memories. It also adds up to 10 more memories that name the same ticket ID, PR number or path as the fact. It also adds each memory that the session received, so a session can correct a memory that it used even when no fact looks like that memory. A state fact past its expiry date is never on the list. The model sees when the last new turn of the session ended, and when each memory last changed. A memory that changed later is newer than the fact, and the newer text wins. Then the model picks one of three actions for the fact:

- `new` writes the fact as a new memory.
- `skip` drops the fact as a repeat, and names the memory that already states it.
- `replace` rewrites an old fact in its own file, with a merged text.

The model can also give a fourth action, `reconcile`, for each other memory that the fact makes out of date. For example, a memory says that a ticket is open, and the new fact says that it is closed. `reconcile` rewrites only the out-of-date part of that memory, and the memory keeps its type. A fact that you stored with `remember` reconciles other memories at the next run of the session.

Monot keeps the old text of each `replace` and `reconcile` in `replaced/`. To undo a wrong rewrite, copy that file back by hand. The `dedupe` line in the log names the file. Dedupe never changes a built-in memory or a global memory.

Sometimes the model finds a standing rule: a rule for every session in the repo, such as a coding standard. Extraction writes such rules to `~/.monot/repos/<host>/<owner>/<repo>/claude-md-suggestions.md`. You copy the rules that you want into CLAUDE.md by hand. Monot never recalls that file.

### Picks

A pick is the one memory, or none, that an LLM (a large language model, such as Claude) chooses for your prompt. The LLM also reads the session so far, so a pick can find a memory that the words of the prompt do not match. Picks send your session text, and the text of a document that your prompt names, through the same `claude` program as extraction. So Anthropic sees that text. The file that Monot writes contains `pick = true`, and picks are on only when that line is there. Each pick is one more `claude -p` call per prompt, on the same plan or account as extraction. It runs in the background, and it counts against the usage limits of your Claude plan, or is billed as API usage with an Anthropic Console login. A context window makes at most `pick_cap` pick calls.

The prompt hook is the hook that Claude Code runs when you send a prompt. On each prompt that recall does not skip, and on a short prompt that recall skips, the prompt hook starts a background job. A short prompt such as `yes` or `merge it` gets a pick because the LLM reads the session. The job sends one request to the provider. The request holds four parts:

- The memories that recall searches for this repo, one line each, with its name and its description. The list leaves out each memory that this context window already got. The context window is all the text that Claude sees at one time. When there are 50 memories or fewer, the request holds all of them. When there are more, it holds the 50 that best match the words of your prompt and of the newest turn.
- The text of each document that your prompt names, when the prompt has 10 words or fewer besides the paths: a `.md`, `.txt`, `.rst`, `.org` or `.adoc` file of 256 KB or less. Monot replaces each secret in it with `[REDACTED:<rule-id>]` first. Then it cuts the texts to 8,000 characters in total.
- The short form of the session, newest turn first: your prompts, Claude's text, and one line per tool call, with no tool output. It is the short form that extraction sends, without task notifications, and every tool line keeps only the first 200 characters. Monot replaces each secret in it with `[REDACTED:<rule-id>]` first.
- Your prompt.

The request holds at most 32,000 characters. Monot cuts the oldest turns first. If the memory list and the prompt alone are too long, Monot sends nothing. The documents get only the room that the memory list and the prompt leave.

The prompt hook does not wait for the job. Claude starts its answer while the job runs. So the call to the provider never delays the start of Claude's answer.

The plugin also has a tool hook. Claude Code runs it after each tool call that Claude makes. A pick reaches Claude during the answer to your prompt, with the result of the first tool call that finds the pick ready. Monot drops the pick when the answer makes no tool call after the pick is ready, or when the answer ends before the pick is ready. Monot never gives a pick to a subagent, which is a helper agent that Claude starts for one part of the work.

A picked memory skips the gate. Monot still drops a pick in each case where it does not inject a memory, as listed in [Recalled memories](#recalled-memories). It also drops a pick that is an echo of the prompt.

Each pick makes at most one call to the model. A prompt has one pick job at a time. Claude Code counts a message that you send while Claude is still answering as part of the same prompt. So if the pick job for that prompt is still at work, Monot starts no second call, and that message gets no pick of its own. A context window makes at most 10 calls. A compaction starts a new count. In a compaction, Claude Code replaces the earlier part of the conversation with a summary. To change the limit, add a line such as `pick_cap = 20` to `~/.monot/extract.toml`.

Picks need Claude Code 2.1.196 or later. On an older version, the prompt hook starts no job, so nothing is sent and nothing is spent.

Picks use the provider and the model of extraction. To turn picks on when your `~/.monot/extract.toml` has no `pick = true` line, add that line, as in this file:

```toml
provider = "claude-code"
pick = true
```

To turn picks off, remove the line or change it to `pick = false`. To turn Monot's hooks off for one session, start Claude with `MONOT=0 claude`.

Monot logs each pick to `~/.monot/log/monot.jsonl`:

- A `pick` line holds the tokens of the call, the picked memory, and a `cost` field that is always 0, so it does not show what your account is billed. It also holds two counts: `memories` is the number of memories that recall searches for this repo, and `listed` is the number that went into the request. `named_docs`, `named_chars` and `named_sent` show how many documents the job read, and their characters before and after the cut. If Monot made no call or dropped the pick, the line also gives the reason in its `skip` field. Two of these reasons are about the job itself. The reason is `running` when another job for the same prompt was still at work. It is `unpublished` when the job chose a memory but could not hand it to the tool hook. That happens most often when the answer ended while the job was at work, and then the log also holds a `pick_drop` line with the reason `late`.
- A `deliver` line shows that a pick reached Claude.
- A `pick_drop` line shows that a pick did not reach Claude. Its `reason` field holds one of three values:
  - `no_tool_call`: the pick was ready, but the answer ended with no tool call after that.
  - `late`: the answer ended while the background job was still at work.
  - `ledger`: this context window already got the memory.

## Statusline

On each prompt, Monot writes one line, such as `recall 3 · 4 ms`, to `~/.monot/status/<session_id>`. The line has two numbers:

- The first number is the total of memories and handoff records that Monot injected in this session so far.
- The second number is the time that Monot took on the last prompt, in milliseconds.

Monot injects nothing for a task notification or for a prompt inside a subagent. A task notification is the message that Claude Code sends to itself when background work finishes. A subagent is a helper agent that Claude starts for one part of the work. For these prompts, the line shows `skipped` in place of the time, such as `recall 3 · skipped`. The total stays the same.

The total starts at 0 in each new session. `/clear` starts a new session with a new session ID, so the total starts at 0 again. A compaction or a resume keeps the session ID, so the total continues. In a compaction, Claude Code replaces the earlier part of the conversation with a summary. In a new session, the line is empty until the first prompt.

Claude Code sends the session data as JSON to your statusline script on standard input. The two lines below expect that your script already saved that JSON in the variable `input`, for example with `input=$(cat)`. To show the line, add these two lines to your own statusline script:

```sh
sid=$(printf '%s' "$input" | jq -r .session_id)
monot=$(cat "${MONOT_HOME:-$HOME/.monot}/status/$sid" 2>/dev/null)
```

Then print `$monot` where you want the text to appear.

## Disable or remove Monot

To disable Monot for one session, start Claude with `MONOT=0 claude`. This stops every Monot hook for that session. Monot adds no memory or handoff record to Claude's context, writes no handoff record, starts no pick and does not add the session to the list of sessions that wait for extraction. The MCP tools still answer when Claude calls them, so Claude can still read, store and delete memories. If you resume an earlier session this way and that session is already on that list, a worker that another session starts can still extract it, new turns included.

Monot always skips headless sessions. A headless session is one that `claude -p` starts, with no person who types. The MCP tools still work in a headless session, because they run only when Claude calls them.

To remove Monot completely, run the three commands below. The last command deletes the whole folder that `MONOT_HOME` names if you set it, else `~/.monot`. It deletes every fact, handoff record and setting that Monot wrote there, and also any other file in that folder. You cannot undo it. So look into the folder before you run the command. If the folder is a symlink, the command removes only the link, and you must also delete the folder that the link points to.

```sh
claude plugin uninstall monot@monot
rm ~/.local/bin/monot
rm -rf "${MONOT_HOME:-$HOME/.monot}"      # every fact, handoff record and setting Monot wrote
```

The `rm` command does not delete Claude Code's built-in memory. Monot never writes there.

## Where things live

Monot keeps all its files under `~/.monot/`. To use a different folder, set `MONOT_HOME`.

| Path | What it holds |
| --- | --- |
| `repos/<host>/<owner>/<repo>/` | It holds Monot's facts for that repo. |
| `repos/<host>/<owner>/<repo>/handoffs/` | It holds one handoff record per branch. Its `retired/` folder holds the retired records. |
| `repos/<host>/<owner>/<repo>/claude-md-suggestions.md` | It holds rules that you can copy into CLAUDE.md. |
| `global/` | It holds the global memories, which every repo may recall. |
| `index.db` | It is the index. You can delete it at any time. |
| `log/monot.jsonl` | It holds one line per event. Extraction runs and picks also log their tokens and cost here. |
| `status/<session_id>` | It holds the statusline text for that session. |
| `picks/<session_id>/` | It holds the pick results of that session. Monot deletes it when the session ends. |
| `extract.toml` | It holds the extraction and pick settings. Monot writes it when a session starts and the file is missing. |

## Working on Monot

```sh
cargo test                       # Runs the unit tests and the hook tests of the binary.
cargo build --release            # Builds target/release/monot, which the harness tests run.
python3 eval/test_harness.py     # Runs the tests of the eval harness itself.
```

Run `cargo build --release` before the harness tests. Without `target/release/monot`, the harness reports the tests that need the binary as skipped.

`GLOSSARY.md` defines the words that this README uses, such as handoff record, pointer, gate and extraction.

## Sponsor

You can support the work on Monot through [GitHub Sponsors](https://github.com/sponsors/rajnandan1).

## License

Monot uses the MIT license. The text is in `LICENSE`. `third_party/gitleaks/` holds the default rules of gitleaks v8.30.1. These rules also use the MIT license. Its text is in the same folder.

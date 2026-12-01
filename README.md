<p align="center">
  <img src="assets/logo/monot-symbol.svg" alt="The Monot symbol" width="120">
</p>

# Monot

About the name: monot is Assamese for 'remember'.

Monot gives a new Claude Code session the state that the last session on the same task left. A task is one branch of one repo.

Without Monot, a new session starts blank. It does not know the ticket, the pull request (PR), the commands that worked, or what you asked last. So you type it all again in your first few prompts.

Monot keeps a handoff record for each task. A handoff record holds the goal, the identifiers, the last ask and the last answer. Identifiers are exact names, such as tickets, PRs, commits, paths and commands. When a new session continues a task, Monot gives it the handoff record. On each prompt, Monot also finds the few stored memories that match the prompt.

Monot is a Claude Code plugin and one small Rust binary, `monot`. The plugin holds hooks and an MCP server. A hook is a command that Claude Code runs at a fixed moment, for example when you send a prompt. An MCP server gives Claude tools that it can call. MCP stands for Model Context Protocol. Every hook and the MCP server run the `monot` binary.

Monot calls no model between your prompt and the start of Claude's answer. The hook that runs on each prompt adds a few milliseconds. Monot keeps your memories and handoff records as plain Markdown files under `~/.monot/`. Nothing leaves your machine unless you configure [extraction](#extraction-optional) or [picks](#picks-optional).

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

To check that Monot works:

1. Open a Claude Code session in a git repo, on any branch except `main` or `master`.
2. Send one prompt.
3. Wait for Claude to finish its answer.
4. Run the command below. It lists the handoff records. One of them must be for your branch.

```sh
find ~/.monot/repos -path '*/handoffs/*.md'
```

### Update

Monot updates itself in the background, at most once in 24 hours. It replaces the binary first, then it updates the plugin. Sessions that were open before an update get the new MCP server and plugin after a restart of Claude Code.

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
- The session finishes one turn on the branch of the record, without a switch to another branch. Monot injects the record with the next prompt.
- A prompt names a ticket that no record of this repo has, and a record of another repo with the same owner has it. For example, a session in `github.com/acme/web` gets a record of `github.com/acme/api`. Monot injects that record with the prompt. Its header names the other repo and its folder, because the paths in the record are paths of that repo.
- No other way injects a record, and a prompt of under 2,000 characters names a document (`.md`, `.txt`, `.rst`, `.org` or `.adoc`) that the record of another branch also names. That record can be in this repo or in another repo with the same owner. Monot injects the newest such record with the prompt. Its header says that the record belongs to another task.

The fourth and fifth ways have a risk. When one owner has a public repo and a private repo, a record of the private repo can reach a session of the public repo. Claude could then repeat private text in a commit, a PR or an issue of the public repo. Monot cannot see which repo is public.

The rest of the rules for handoff records:

- Monot injects each record at most once per context window.
- Claude gets at most about 800 tokens of the record. If the record is longer, Monot cuts it and ends it with `[...]`.
- The record is plain Markdown. You can add your own section to it by hand. Monot keeps your section when it updates the record.
- If no session updates a record for 7 days, Monot retires the record. It moves the record to `handoffs/retired/`.

### Branches and worktrees

Monot follows the branch that a worktree is on. So you can use one worktree for many tasks, one after the other:

- When you switch to a new branch, Monot starts a new record for it at the end of the next turn. The record of the old branch does not change.
- When you come back to an old branch, Monot injects its record again. The first three ways above apply: a prompt that names one of its tickets, a prompt that names one of its paths, PR numbers or commits, or one finished turn on the branch.
- A session does not get a record that only it wrote, because its context already holds that work. After `/clear` or a compaction, the session gets the record again.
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

Recall also uses each whole URL in the prompt as one search term. It ignores the URL's query string (from `?`), its `#fragment`, trailing punctuation such as `.`, `,` or `)`, and a trailing `/`. So `https://docs.example.com/guide/?tab=2` and `https://docs.example.com/guide` count as the same URL.

Recall gives each memory it finds a score. The score tells how well the memory matches the prompt. Then a rule, the gate, decides which memories Monot injects:

- The gate allows at most 3 memories, about 400 tokens in all.
- The gate allows a memory with a score of 1.50 or more. This number is the threshold.
- The gate also allows a memory with a lower score when its file name, name or description shares a ticket ID, a PR number or a path with the prompt. This is the identifier rule. The identifier rule also counts a URL: it allows a memory whose description or body holds the same URL as the prompt, compared as the paragraph above describes.
- The gate allows nothing while the index holds fewer than 10 memories. This count covers all repos together.

If no memory passes the gate, Monot injects nothing. Monot also does not inject a memory whose line only points at a path that the prompt already names. Such a memory is an echo.

The score does not grow when the index grows. So one threshold works at every index size.

Each injected memory is one line: `- <type> <date> <address>: <text>`. The address is a stable ID for the memory, such as `github.com/acme/exporter/windows-runner-timeout`. Claude can use the address to read the full memory or to forget it. The text is the whole memory if it fits in the space that the other lines leave in the 400 tokens. If not, the text is the memory's description, cut to at most 200 characters. When those 200 characters leave room, the line ends with `(also names: …)`: the paths, ticket IDs and other identifiers of the memory that the description lacks. This line is the recall line. A pick and a `recall` search show a memory in the same form.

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

- Monot already injected the memory in this context window.
- The same session wrote the memory.
- The memory is a state fact, and its `expires` date is in the past.
- The memory is a pointer, and the path that it cites no longer exists.
- The memory is a pointer, and none of the source files that it cites still contains its code symbol. A code symbol is a name in backticks, such as `snake_case`, `camelCase`, `Type::item` or `call()`.

Monot does no recall for these prompts:

- A prompt of fewer than 4 words that holds no identifier.
- A slash command with no arguments.
- A task notification. Claude Code sends this message to itself when background work finishes.
- A prompt inside a subagent.

### MCP tools

The hooks inject very little: one handoff record, and at most 3 one-line memories per prompt. With [picks](#picks-optional) on, a pick adds at most one more memory per prompt. This keeps prompts fast and Claude's context small. But sometimes Claude needs more:

- Claude needs the full text of a memory.
- Claude needs a memory that the gate blocked.
- You want to save a fact now.

A hook cannot help here, because Claude cannot call a hook. Claude can call an MCP tool.

The plugin also starts an MCP server, `monot mcp`. The server is the same binary, and it reads the same `~/.monot/`. The plugin install configures the server, so you do nothing extra. The server gives Claude four tools:

- `recall` takes an address or some words. With an address, it returns the whole memory. A recall line that Monot cut to 200 characters still carries its address. So Claude calls `recall` to read the rest. With other words, `recall` finds the memories that match and skips the gate. It returns 5 memories, or up to 20 if Claude asks for more.
- `remember` stores a new fact. Claude gives the fact a type, a scope and a description. The type is `decision`, `preference`, `pointer`, `state` or `gotcha`. The scope is `repo` or `global`. The description states the fact with its main identifier in at most 150 characters. A longer description gets an error that gives its length, and Claude writes a shorter one. `remember` refuses a description or text that holds a secret. Without [extraction](#extraction-optional), `remember` is the only way that Monot gets new facts.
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

## Extraction (optional)

Extraction sends your session text to a large language model (LLM) provider that you choose. The provider sees that text. Each session also costs money. Extraction is off until you configure it.

With extraction on, a background worker reads each finished session. The worker writes the facts that a later session would still need. Without extraction, new facts come only from `remember`. The worker never runs between your prompt and the start of Claude's answer.

Monot has no spend cap. Each session takes two calls to the model. With Claude Sonnet 5.5 through OpenRouter, the two calls cost about $0.085 a session in total. To limit the spend, set a credit limit on your key at the provider. Every run logs its tokens and cost to `~/.monot/log/monot.jsonl`.

To configure extraction, you write two files:

- `~/.monot/api-key` holds the API key for your provider.
- `~/.monot/extract.toml` holds the endpoint of your provider and the model to use.

Warning: the `echo` command in step 2 puts your key in your shell history. After you run it, delete that entry from your history. Instead of `echo`, you can also open the file in an editor and paste the key there.

1. Create the folder `~/.monot`, if the plugin did not create it yet.
2. Write your key to `~/.monot/api-key`, alone on one line. In the command, replace `YOUR_API_KEY` with your real key.
3. Make that file readable only by you. The worker refuses a key file that your group or other users can read.
4. Write `~/.monot/extract.toml` with the endpoint and the model.

```sh
# 1. Create the folder where Monot keeps everything.
mkdir -p ~/.monot

# 2. Write the key alone. The worker removes the newline that echo adds at the end.
echo 'YOUR_API_KEY' > ~/.monot/api-key

# 3. Only you can read and write the file. Nobody else has any access.
chmod 600 ~/.monot/api-key

# 4. base_url is the root of the provider's OpenAI-style API. model is the full ID of the model.
cat > ~/.monot/extract.toml <<'EOF'
base_url = "https://openrouter.ai/api/v1"
model = "anthropic/claude-sonnet-5.5"
EOF
```

The endpoint must accept OpenAI's `POST <base_url>/chat/completions` with a JSON schema. Any endpoint that does this works. Write the model as its full ID, never as an alias.

Do not export the key in a shell profile. The worker reads the key only from `~/.monot/api-key`. An exported key only lets every program that you start read it.

To check extraction:

1. Start a new Claude Code session.
2. End the session.
3. Read `~/.monot/log/monot.jsonl`. The worker logs each run there. If extraction is off, the worker logs the reason.

The worker starts each time a session starts or ends, and after each turn. It takes each session that ended, or that is quiet. Quiet means that the last line of the session's transcript is 30 minutes old or older, by the line's `timestamp`. While a session has turns that the worker did not read, the worker checks again each minute. Then it stops. The worker reads only the turns that it did not read before. It sends the earlier turns too, but only as context. Only one worker runs at a time.

The worker sends a short form of the session through `/usr/bin/curl`. The short form holds your prompts, Claude's text, and one line per tool call. A tool line keeps the first 200 characters of the call. An MCP call with a text body, such as a comment, keeps the first 1,000 characters of the body. The short form also holds Claude's text and tool calls after a task notification, under a line that holds none of the notification's own text. It holds no tool output, and it leaves out calls to Monot's own tools, `recall`, `remember`, `forget` and `stats`. Monot replaces each secret in it with `[REDACTED:<rule-id>]` first. The worker gives the key to curl on stdin, never on a command line. If you use OpenRouter, turn on "deny data collection" in its privacy settings.

The second call to the model stops duplicate facts and fixes old ones. This step is dedupe. Dedupe compares each new fact with the 10 most similar memories. It also adds up to 10 more memories that name the same ticket ID, PR number or path as the fact. It also adds each memory that the session received, so a session can correct a memory that it used even when no fact looks like that memory. A state fact past its expiry date is never on the list. The model sees when the last new turn of the session ended, and when each memory last changed. A memory that changed later is newer than the fact, and the newer text wins. Then the model picks one of three actions for the fact:

- `new` writes the fact as a new memory.
- `skip` drops the fact as a repeat, and names the memory that already states it.
- `replace` rewrites an old fact in its own file, with a merged text.

The model can also give a fourth action, `reconcile`, for each other memory that the fact makes out of date. For example, a memory says that a ticket is open, and the new fact says that it is closed. `reconcile` rewrites only the out-of-date part of that memory, and the memory keeps its type. A fact that you stored with `remember` reconciles other memories at the next run of the session.

Monot keeps the old text of each `replace` and `reconcile` in `replaced/`. To undo a wrong rewrite, copy that file back by hand. The `dedupe` line in the log names the file. Dedupe never changes a built-in memory or a global memory.

Sometimes the model finds a standing rule: a rule for every session in the repo, such as a coding standard. Extraction writes such rules to `~/.monot/repos/<host>/<owner>/<repo>/claude-md-suggestions.md`. You copy the rules that you want into CLAUDE.md by hand. Monot never recalls that file.

## Picks (optional)

A pick is the one memory, or none, that an LLM chooses for your prompt. The LLM also reads the session so far, so a pick can find a memory that the words of the prompt do not match. Picks send your session text, and the text of a document that your prompt names, to the provider of extraction. The provider sees that text. Each pick also costs money. Picks are off until you turn them on.

The prompt hook is the hook that Claude Code runs when you send a prompt. On each prompt that recall does not skip, and on a short prompt that recall skips, the prompt hook starts a background job. A short prompt such as `yes` or `merge it` gets a pick because the LLM reads the session. The job sends one request to the provider. The request holds four parts:

- The memories that recall searches for this repo, one line each, with its name and its description. The list leaves out each memory that this context window already got. When there are 50 memories or fewer, the request holds all of them. When there are more, it holds the 50 that best match the words of your prompt and of the newest turn.
- The text of each document that your prompt names, when the prompt has 10 words or fewer besides the paths: a `.md`, `.txt`, `.rst`, `.org` or `.adoc` file of 256 KB or less. Monot replaces each secret in it with `[REDACTED:<rule-id>]` first. Then it cuts the texts to 8,000 characters in total.
- The short form of the session, newest turn first: your prompts, Claude's text, and one line per tool call, with no tool output. It is the short form that extraction sends, without task notifications, and every tool line keeps only the first 200 characters. Monot replaces each secret in it with `[REDACTED:<rule-id>]` first.
- Your prompt.

The request holds at most 32,000 characters. Monot cuts the oldest turns first. If the memory list and the prompt alone are too long, Monot sends nothing. The documents get only the room that the memory list and the prompt leave.

The prompt hook does not wait for the job. Claude starts its answer while the job runs. So the call to the provider never delays the start of Claude's answer.

The plugin also has a tool hook. Claude Code runs it after each tool call that Claude makes. A pick reaches Claude with the result of the turn's first tool call that finds it ready, never inside a subagent, and a turn with no tool call drops it.

A picked memory skips the gate. Monot still drops a pick in each case where it does not inject a memory, as listed in [Recalled memories](#recalled-memories). It also drops a pick that is an echo of the prompt.

Each pick makes at most one call to the model. With Claude Sonnet 5.5 through OpenRouter, a call costs about $0.02. The largest call that we measured cost $0.034. A context window makes at most 10 calls, and a compaction starts a new count. To change the limit, add a line such as `pick_cap = 20` to `~/.monot/extract.toml`. A day of 57 to 72 prompts costs about $1.50 to $1.90. This cost comes on top of the cost of extraction.

Picks need Claude Code 2.1.196 or later. On an older version, the prompt hook starts no job, so nothing is sent and nothing is spent.

Picks use the provider, the model and the key of extraction. To turn picks on:

1. Configure [extraction](#extraction-optional).
2. Add the line `pick = true` to `~/.monot/extract.toml`.

```toml
base_url = "https://openrouter.ai/api/v1"
model = "anthropic/claude-sonnet-5.5"
pick = true
```

To turn picks off, remove the line or change it to `pick = false`. Without a configured provider, picks are off too.

Monot logs each pick to `~/.monot/log/monot.jsonl`:

- A `pick` line holds the tokens and the cost of the call, and the picked memory. It also holds two counts: `memories` is the number of memories that recall searches for this repo, and `listed` is the number that went into the request. `named_docs`, `named_chars` and `named_sent` show how many documents the job read, and their characters before and after the cut. If Monot made no call or dropped the pick, the line also gives the reason.
- A `deliver` line shows that a pick reached Claude.
- A `pick_drop` line shows that a pick did not reach Claude, and why.

## Statusline

On each prompt, Monot writes one line, such as `recall 3 · 4 ms`, to `~/.monot/status/<session_id>`. The line has two numbers:

- The first number is the total of memories and handoff records that Monot injected in this session so far.
- The second number is the time that Monot took on the last prompt, in milliseconds.

Monot injects nothing for a task notification or for a prompt inside a subagent. For these prompts, the line shows `skipped` in place of the time, such as `recall 3 · skipped`. The total stays the same.

The total starts at 0 in each new session. `/clear` starts a new session with a new session ID, so the total starts at 0 again. A compaction or a resume keeps the session ID, so the total continues. In a new session, the line is empty until the first prompt.

To show the line, add these two lines to your own statusline script:

```sh
sid=$(printf '%s' "$input" | jq -r .session_id)
monot=$(cat "${MONOT_HOME:-$HOME/.monot}/status/$sid" 2>/dev/null)
```

Then print `$monot` where you want the text to appear.

## Disable or remove Monot

To disable Monot for one session, start Claude with `MONOT=0 claude`.

Monot always skips headless sessions. A headless session is one that `claude -p` starts, with no person who types. The MCP tools still work in a headless session, because they run only when Claude calls them.

To remove Monot completely, run the three commands below. The last command deletes every fact, handoff record and setting that Monot wrote. You cannot undo it.

```sh
claude plugin uninstall monot@monot
rm ~/.local/bin/monot
rm -rf ~/.monot      # every fact, handoff record and setting Monot wrote
```

The `rm` command does not delete Claude Code's built-in memory. Monot never writes there.

## Move from OpenRecall

Skip this section if you never installed OpenRecall.

Monot was called OpenRecall before version 0.15.0. The rename changed every name: the binary, the plugin, the home folder, the log file and the variables. An OpenRecall install never updates itself to Monot, because its update job looks for the release at the old name and does not find it. So you move it by hand. Do not open a Claude Code session until step 7. The `claude plugin` commands in step 4 run without a session.

1. Quit every Claude Code session. Then run `pgrep -x openrecall`. If it lists a process, such as the extraction worker, wait and run it again until it prints nothing, because that process can still write to the old folder.
2. Run only the install command, the first command in [Install](#install), from a plain terminal. It installs `monot` at `~/.local/bin/monot`, beside the old binary `~/.local/bin/openrecall`. Step 4 installs the plugin.

   ```sh
   curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh
   ```

3. Move the home folder `~/.openrecall`, with every fact, handoff record and setting in it, to `~/.monot`, and rename its log file. If `~/.monot` already exists, the `test` stops the commands before anything moves, so that `mv` does not put the old folder inside the new one. Then find out what created `~/.monot` before you go on.

   ```sh
   test ! -e ~/.monot &&
     mv ~/.openrecall ~/.monot &&
     mv ~/.monot/log/openrecall.jsonl ~/.monot/log/monot.jsonl
   ```

4. Replace the plugin:

   ```sh
   claude plugin uninstall openrecall@openrecall
   claude plugin marketplace remove openrecall
   claude plugin marketplace add rajnandan1/monot
   claude plugin install monot@monot
   ```

5. If you set any of these by hand, rename them. They can be in the `env` key and `permissions.allow` of `~/.claude/settings.json`, in your shell profile and in your statusline script. `grep -n -i openrecall ~/.claude/settings.json ~/.zshrc ~/.zprofile` checks `settings.json` and a zsh profile. Check another shell profile and your statusline script by hand:
   - Each `OPENRECALL` variable becomes its `MONOT` name, such as `OPENRECALL=0` to `MONOT=0` and `OPENRECALL_UPDATE` to `MONOT_UPDATE`.
   - The tool names `mcp__plugin_openrecall_openrecall__*` become `mcp__plugin_monot_monot__*`.
   - A statusline script that reads `~/.openrecall/status/` must read `~/.monot/status/`.
6. Remove the old binary: `rm ~/.local/bin/openrecall`.
7. Start Claude Code, and check that Monot works as [Install](#install) describes.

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
| `api-key`, `extract.toml` | They hold the extraction and pick settings. |

## Working on Monot

```sh
cargo test                       # Runs the unit tests and the hook tests of the binary.
python3 eval/test_harness.py     # Runs the tests of the eval harness itself.
```

`GLOSSARY.md` defines the words that this README uses, such as handoff record, pointer, gate and extraction.

## License

Monot uses the MIT license. The text is in `LICENSE`. `third_party/gitleaks/` holds the default rules of gitleaks v8.30.1. These rules also use the MIT license. Its text is in the same folder.

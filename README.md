<p align="center">
  <img src="assets/logo/monot-symbol.svg" alt="The Monot symbol" width="120">
</p>

# Monot

**New session. Same train of thought.**

Remembers the branch, the repo and you.

Monot is a memory plugin for Claude Code, Codex and OpenCode. A new session can read your code. It does not know that PR #48 is open, that you turned down the Redis lock because you run in two regions, or that you like small commits. So you type all of it again.

Monot keeps that for the next session, in three places.

- **The branch.** Each active feature branch has one handoff record: the goal, the ticket, the PR, the commands and the assistant's last answer. Monot updates it after every turn, without a model call.
- **The repo.** Decisions with their reasons, approaches you rejected, and surprises in the code. Every branch shares them.
- **You.** How you like to work, such as "keep commits small". Each new session gets that list at the start.

On a prompt, Monot adds the few memories that match, and often none. When a memory is too short, the assistant can search your past sessions. A note about the status of work expires after 14 days, and a pointer to a deleted file is dropped.

Claude Code, Codex and OpenCode share these memories, so a branch that you start in one can continue in another. Each memory is a Markdown file on your disk that you can read, edit or delete. To write and choose memories, Monot sends condensed session text to the model company that your session already uses, and [you can turn that off](#what-leaves-your-machine).

Sometimes a memory that would help does not reach the session. [The public benchmark](https://monot.dev/#evals) shows each such case.

Unlike `claude --resume`, which continues an old conversation, Monot gives a fresh session what it needs from the earlier ones.

**Example (made up):** A fresh session on abc-12-empty-rows sees ticket ABC-12, PR #48 and the cargo test export command from an earlier handoff.

**Try it:** Install the binary and your agent's plugin. For Codex, approve the plugin's hooks before you start. On a new feature branch, try a read-only request such as `Nightly sync. Explain how this project imports new accounts.` Wait for the answer. In a fresh session on the same branch, ask `Resume nightly sync.` Monot uses the two words before the first period as the [task name](website/docs/handoff-records.html#when-monot-injects-a-record) in this example. It supplies the earlier answer with your prompt. You can also name a ticket, PR, path or commit from that work (for example, pick up ABC-12). Prebuilt binaries support macOS Apple silicon and Linux. Windows users can use WSL.

**[42-second video and transcript](https://monot.dev/) · [Interactive demo](https://monot.dev/#demo) · [See a handoff example](#what-your-assistant-sees) · [Quick start](#install) · [Documentation](https://monot.dev/docs/)**

[![rajnandan1/monot MCP server](https://glama.ai/mcp/servers/rajnandan1/monot/badges/score.svg)](https://glama.ai/mcp/servers/rajnandan1/monot)

About the name: from Assamese *mon* (মন, mind) + locative *-ot* — *monot* (মনত) means "in mind", the root of everyday phrases for remembering (*monot rakha*).

Monot supports Claude Code, Codex and OpenCode and ships as one Rust binary (`monot`). Codex here means the CLI and the desktop app on your own machine, not Codex cloud. A task is one feature branch of one repo; `main` and `master` are never tasks.

`claude --resume` helps when you want to continue an old conversation: it restores that session's history, or its compacted summary and the messages after it. In Codex, `codex resume` continues one. Monot helps when you want a fresh one. It works alongside `CLAUDE.md`, `AGENTS.md` and Claude Code's built-in auto memory (indexing built-in topic files read-only). It does not read Codex's own memories.

Everything Monot writes lives as plain Markdown files under `~/.monot/`, or under the folder named by `MONOT_HOME`. The paths below assume `~/.monot/`.

- **Per-branch handoff records**: At the end of each turn, the `Stop` hook (a command that your coding agent runs at that moment) updates the handoff record of the active branch with the goal, identifiers (tickets, PRs, commits, paths, commands), last ask, and last answer. No LLM (large language model) runs. When a new session continues the task, Monot supplies that handoff record.
- **Post-session extraction**: After a session ends (or goes quiet for 30 minutes), a background worker extracts lasting facts (`decision`, `preference`, `pointer`, `state`, `gotcha`), deduplicates repeats, and reconciles outdated memories.
- **Selective prompt recall**: On each prompt (`UserPromptSubmit`), Monot searches its local SQLite cache in milliseconds and adds up to 3 matching memories (~400 tokens) — plus up to 1 optional background model pick on the assistant's next tool call. Outdated `state` facts expire after 14 days, and `pointer` facts drop automatically when their cited file or symbol disappears.

Full documentation and guides live at https://monot.dev/docs/ (including [Auto memory vs Monot](https://monot.dev/docs/claude-code-memory-comparison.html), [Branches & fresh sessions](https://monot.dev/docs/branch-memory.html), [Privacy & tokens](https://monot.dev/docs/privacy-and-tokens.html), and [FAQ](https://monot.dev/docs/faq.html)).

## What your assistant sees

This example is made up and comes from Claude Code. Codex shows the same text, with the tool name `mcp__monot__recall`. Yesterday a session worked on ticket ABC-12, on the branch `abc-12-empty-rows`. Today you open a new session in the same repo. You type `pick up ABC-12, the Windows job still times out`. Before the assistant reads your prompt, Monot adds this text to its context:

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

Recalled memories from earlier sessions (Monot). They reflect what was true when written. Full text: mcp__plugin_monot_monot__recall with `query` set to the address.
- gotcha 2026-09-28 github.com/acme/exporter/windows-runner-timeout: The Windows CI runner kills any single test after 60 s, so the export test can time out on large files.
```

The first part is the handoff record for the branch. The last line is one recalled memory. The assistant now starts with the PR number, the failing command and a likely cause. You did not type any of it again.

## Team memory

Asha and Ben work in `acme/web`. With team memory, a decision, a gotcha or a pointer that a session of Asha finds reaches the sessions of Ben too. It is off until you run this in your copy of the code repo, with the name of a private Git repo that your team owns:

```sh
monot team acme/monot-memory
```

Each person of the team runs the same command. Monot then also checks the memories that you already have in the repo. Nobody is asked about single memories: a model on your own plan decides for each one, and one that it is not sure about stays on your machine. So some useful memories stay at home, and a private one can still get through. Habits, rules, global memories, handoff records, state facts, built-in memories and the text of sessions never go. Everybody who can read the memory repo reads the memories of all code repos in it. [The team memory docs](https://monot.dev/docs/team-memory.html) show how to see what you sent, correct or remove a memory and turn it off.

## Install

Prebuilt release binaries support **macOS on Apple silicon** (`Darwin arm64`) and **Linux on x86_64 or arm64** (native Windows is not supported; Linux/WSL works). Monot ships as one Rust binary, `monot`, plus a plugin for each coding agent. Install the binary first:

```sh
# Download the latest release of the monot binary into ~/.local/bin.
curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh
```

The script verifies the release's SHA-256 hash and needs no Rust. Claude Code and your terminal need `~/.local/bin` on your `PATH` (in fish, run `fish_add_path ~/.local/bin` once); Codex and OpenCode find `monot` anyway, because their plugins put `~/.local/bin` on `PATH` themselves. Then add the plugin to the coding agent that you use. If you use more than one, run the block of each.

### Claude Code

```sh
# Add this repo as a plugin marketplace, so Claude Code can find the plugin.
claude plugin marketplace add rajnandan1/monot

# Install the plugin: the hooks and the MCP server. They all run the binary.
claude plugin install monot@monot
```

Start a new Claude Code session so the hooks load.

### Codex

```sh
codex plugin marketplace add rajnandan1/monot
codex plugin add monot@monot
```

Then start `codex` and choose **Trust all and continue**, or **Review hooks** to read them first. In the Codex desktop app, open **Settings > Coding > Hooks** and choose **Trust all**. Codex runs a plugin's hooks only after this step (hook approval). **Trust all and continue** also approves waiting hooks of other tools. Monot needs Codex 0.157.0 or later.

### OpenCode

```sh
opencode plugin add github:rajnandan1/monot#main

# Load the plugin into the OpenCode server. This stops the sessions that run now.
opencode service restart
```

Monot needs OpenCode 2.7.0 or later.

### Check the install

Extraction (facts saved after a session) and picks (one more memory that a model chooses) are on by default. They call the model through your existing `claude` or `codex` login, or, for an OpenCode session, through OpenCode with the model of that session (local storage is not offline processing, and no separate API key is not zero tokens): see [What leaves your machine](#what-leaves-your-machine) for exact disclosures and off switches.

Start a new session, then run this in your own terminal, in a Git repo. Inside a coding agent's sandbox, some lines read `skip`.

```sh
monot doctor
```

It prints one line per check: `ok`, `fail`, or `skip` (the check could not run). Each `fail` line ends with the fix. To watch Monot live, run `monot dashboard` in your own terminal ([dashboard docs](https://monot.dev/docs/dashboard.html)); to inspect added context tokens and Monot's own model tokens, run `monot stats`.

Monot updates its binary and its Claude Code plugin in the background at most once every 24 hours. Codex updates its plugin itself when it starts, and OpenCode does so about once a day. The [install docs](https://monot.dev/docs/install.html) cover updates, troubleshooting, and a pasteable prompt that lets your coding agent run the install for you.

### Build from source

You need Rust. Run this command, then the plugin commands of your coding agent from above. A source build never updates itself.

```sh
cargo install --locked --git https://github.com/rajnandan1/monot --root ~/.local
```

## What leaves your machine

The assistant's answer never waits for a model call from Monot. Five parts of Monot go online, and the last two are off until you turn them on:

- Extraction is on by default. After a session ends, it sends the short form of the session through the session's own program: your prompts, the assistant's text and one line per tool call. It also sends the stored memories that are most like the new facts, so that Monot does not store one fact twice. To turn extraction off, put `extract = false` in `~/.monot/extract.toml`.
- Picks are on by default. A pick sends the short form of the session so far, your prompt, the name of your Git branch, and the name and description of each memory that it can choose from, through the session's own program. An LLM reads them and can add one more memory, one that the words of the prompt do not match. When your prompt has 10 words or fewer besides file paths and names a document, such as a `.md` file, the pick also sends the text of that document. To turn picks off, put `pick = false` in `~/.monot/extract.toml`.
- The update check asks github.com for the latest release when a session starts, at most once in 24 hours. It sends no prompt, memory or session text. To turn it off, put `update = false` in `~/.monot/extract.toml`. `MONOT_UPDATE=0` still works too.
- The GitHub check is off by default, and you turn it on for each repo. It asks GitHub, through your own `gh` login, whether the issues and pull requests of that repo that your memories name are open or closed. It sends the repo and the number, and no prompt, memory or session text. To turn it on, list the repo in `~/.monot/extract.toml`, such as `github = "github.com/acme/exporter"`. To turn it off, remove the repo from that line. The [configuration docs](https://monot.dev/docs/configuration.html#github-check) say which issue numbers it looks up.
- [Team memory](#team-memory) is off by default, and you turn it on for each repo. It sends decisions, gotchas and pointers of that repo that a model on your plan approves to a private Git repo of your team, with your name and your Git email in the commits. The model providers of your teammates then get those memories. To turn it off, run `monot team off` in the repo.

Codex sessions go to OpenAI through your own `codex` program, and Claude Code sessions go to Anthropic through your own `claude` program. An OpenCode session goes through the OpenCode server to the model provider that the session used last. Monot's background calls never send a session to another company. If you install Monot in more than one, they share what it knows. A memory from a Claude Code session can appear in a Codex session, and the reverse, and extraction compares new facts with every stored memory of the repo. The `history` tool searches the sessions of each, so when the assistant looks up earlier work, turns of a Claude Code session can reach OpenAI and turns of a Codex session can reach Anthropic, after the secret scan. In the same way, turns of each can reach the model provider of an OpenCode session. To keep them apart, install Monot in only one of them: it then never reads the sessions of the others.

For Codex sessions, with a ChatGPT plan, the calls count against your plan's limits. With an API key login, they are billed as API usage. The text of your global `AGENTS.md` goes along with each call. A Codex session that uses another model provider, such as a local model, gets no extraction and no picks.

Before each call, Monot compares the session's account with the account id in Codex's `auth.json`, and makes no call for a session of another account. If Codex keeps your login in the system keychain, Monot cannot compare the accounts, so it makes the call.

For OpenCode sessions, the login of the session's model provider pays, as for the session itself. OpenCode does not report the tokens of these calls, so `monot stats` shows only how many there were. A session whose model provider has another login now gets no extraction. The free models that OpenCode offers without a login refuse these calls, so a session on one gets no extraction and no picks.

Before Monot sends session text or a document, it replaces each secret it finds with `[REDACTED:<rule-id>]`. It finds secrets with the rules of gitleaks, a secret scanner, and with a rule of its own for passwords in URLs, and for passwords and tokens in `NAME=value`. A secret that no rule matches is sent as it is. Extraction and picks need no API key. For Claude Code sessions, if your `claude` program is logged in with a Claude plan, their calls count against the usage limits of your plan, and `monot stats` shows the tokens they used. If it is logged in with an Anthropic Console account, the calls are billed as API usage. Nothing else leaves your machine.

When one owner, such as `acme` in `github.com/acme/web`, has a public repo and a private repo, a handoff record of the private repo can reach a session of the public repo. The assistant could then repeat private text in a commit, a PR or an issue of the public repo. This can happen when a prompt names a ticket or a document that a record of the private repo also names. Monot cannot see which repo is public. The [handoff record docs](https://monot.dev/docs/handoff-records.html#when-monot-injects-a-record) list when this happens.

## Turn Monot off or remove it

To disable Monot for one session:

- **Claude Code**: start it with `MONOT=0 claude`.
- **Codex**: start it with `MONOT=0 codex --no-daemon` (without `--no-daemon`, Monot stays on when Codex's background server already runs, and otherwise turns off for every later session of that server). At your first prompt you see "Monot is off in this session, because Codex was started with MONOT=0." If you do not see that line, Monot is on. The desktop app has no switch for one chat.
- **OpenCode**: type `/monot off` in the session. Monot stays off in that session and in its forks, and you cannot turn it on again there. One OpenCode server runs all your sessions, so `MONOT=0` on that server turns Monot off for each of them.

Monot then adds no memory or handoff record to the context, writes no handoff record, starts no pick and does not queue the session for extraction. The MCP tools, which let the assistant read, store, delete and flag memories, show daily counts and search past sessions, still answer when the assistant calls them, but not after `/monot off`. After `/monot off`, other sessions also do not find that session with `history`. After `MONOT=0`, they still find it.

Removing Monot does not take back the memories that you sent to your team. To remove Monot completely, run the block for your coding agent. If you use Monot in more than one and keep one, run only the `plugin` commands of the one you remove, because they share the binary and the folder. The last command deletes the whole folder that `MONOT_HOME` names in your shell, else `~/.monot`. It deletes every memory, handoff record and setting that Monot wrote there, and also any other file in that folder. You cannot undo it. So look into the folder before you run the command. If you set `MONOT_HOME` only in the `env` key of `~/.claude/settings.json`, your shell does not see it, so run `export MONOT_HOME=<the same folder>` first.

Claude Code:

```sh
claude plugin uninstall monot@monot
rm ~/.local/bin/monot
rm -rf "${MONOT_HOME:-$HOME/.monot}"      # every fact, handoff record and setting Monot wrote
```

Codex:

```sh
codex plugin remove monot@monot
codex plugin marketplace remove monot      # without this, Codex still fetches the repo when it starts
rm ~/.local/bin/monot
rm -rf "${MONOT_HOME:-$HOME/.monot}"      # every fact, handoff record and setting Monot wrote
```

OpenCode:

```sh
opencode plugin remove github:rajnandan1/monot#main
opencode service restart
rm ~/.local/bin/monot
rm -rf "${MONOT_HOME:-$HOME/.monot}"      # every fact, handoff record and setting Monot wrote
```

## Docs

The [docs](https://monot.dev/docs/) explain when Monot gives a session a handoff record, how Monot chooses memories, the MCP tools that the assistant can call, extraction, picks, every setting in `extract.toml`, the text that Monot can add to your Claude Code status line, and where Monot keeps its files.

## Working on Monot

```sh
cargo test                         # Runs the unit tests and the hook tests of the binary.
cargo build --release              # Builds target/release/monot, which the eval tests run.
(cd eval && python3 -m unittest)   # Runs the tests of the eval scripts.
python3 tests/repo_rules.py        # Checks the rules of the repo: names, docs, site and private text.
```

The [awesome-codex-plugins](https://github.com/hashgraph-online/awesome-codex-plugins) catalog scans the repo and the Codex plugin folder, and each needs a score of 75 out of 100. CI runs both scans (`.github/workflows/hol-scanner.yml`). To run them yourself from the repo root:

```sh
pipx install "plugin-scanner==3.0.123"           # The version that the action in CI installs.
plugin-scanner scan . --format text
plugin-scanner scan codex-plugin --format text
```

`GLOSSARY.md` defines the words that the code and the docs use, such as memory, fact, handoff record, extraction and pick.

## Sponsor

You can support the work on Monot through [GitHub Sponsors](https://github.com/sponsors/rajnandan1).

## License

Monot uses the MIT license. The text is in `LICENSE`. `third_party/gitleaks/` holds the default rules of gitleaks v8.30.1. These rules also use the MIT license, and their license text is in `third_party/gitleaks/` too.

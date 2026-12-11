<p align="center">
  <img src="assets/logo/monot-symbol.svg" alt="The Monot symbol" width="120">
</p>

# Monot

About the name: monot is Assamese for 'remember'.

Monot gives a new Claude Code session the state that the last session on the same task left. A task is one branch of one repo. `main` and `master` are never tasks.

Without Monot, a new session starts blank. It does not know the ticket, the pull request (PR), the commands that worked, or what you asked last. So you type it all again in your first few prompts.

A folder of Markdown notes leaves two jobs to you: writing the notes, and telling Claude which note matters now. Monot does both jobs, and it keeps everything as plain Markdown files under `~/.monot/`, or under the folder that `MONOT_HOME` names if you set it. The paths below assume `~/.monot/`.

- At the end of each turn (one prompt and Claude's answer to it), Monot updates the handoff record of the task. A handoff record holds the goal, the identifiers, the last ask and the last answer. Identifiers are exact names, such as tickets, PRs, commits, paths and commands. When a new session continues a task, Monot gives it the handoff record.
- After a session ends, Monot writes the facts that a later session would still need, such as a decision or a surprising behavior. Each fact is a memory. This step is extraction.
- On each prompt, Monot finds the few stored memories that match the prompt and adds them to what Claude reads.

The full docs are at https://monot.dev/docs/.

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

You need macOS on Apple silicon, or Linux on x86_64 or arm64. Monot is a Claude Code plugin and one small Rust binary, `monot`.

```sh
# Download the latest release of the monot binary into ~/.local/bin.
curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh

# Add this repo as a plugin marketplace, so Claude Code can find the plugin.
claude plugin marketplace add rajnandan1/monot

# Install the plugin: the hooks and the MCP server. They all run the binary.
claude plugin install monot@monot
```

The first command checks the SHA-256 hash of the release and needs no Rust. `~/.local/bin` must be on your `PATH`. Start a new Claude Code session after the install, because the hooks load when a session starts. Extraction and picks are on by default, and they send session text to Anthropic: [What leaves your machine](#what-leaves-your-machine) says what they send and how to turn them off.

To check the install, open a session in a git repo, on any branch except `main` or `master`. Send one prompt and wait for the answer. Then run this command. It must list a handoff record for your branch.

```sh
find ~/.monot/repos -path '*/handoffs/*.md'
```

To watch Monot work, run `monot dashboard` in your own terminal. It shows how many prompts got a memory, what reaches Claude as it happens, whether anything is stuck, and the last 30 days ([dashboard docs](https://monot.dev/docs/dashboard.html)).

Monot updates its binary and its plugin in the background, at most once in 24 hours. The [install docs](https://monot.dev/docs/install.html) explain updates and give a prompt that lets Claude Code do the install for you.

### Build from source

You need Rust. Run this command, then the two `claude plugin` commands from the block above. A source build never updates itself.

```sh
cargo install --locked --git https://github.com/rajnandan1/monot --root ~/.local
```

## What leaves your machine

Claude's answer never waits for a model call from Monot. Three parts of Monot go online:

- Extraction is on by default. After a session ends, it sends the short form of the session to Anthropic through your own `claude` program: your prompts, Claude's text and one line per tool call. It also sends the stored memories that are most like the new facts, so that Monot does not store one fact twice. To turn extraction off, put `extract = false` in `~/.monot/extract.toml`.
- Picks are on by default. A pick sends the short form of the session so far, your prompt, and the name and description of each memory that it can choose from, through the same `claude` program. An LLM reads them and can add one more memory, one that the words of the prompt do not match. When your prompt has 10 words or fewer besides file paths and names a document, such as a `.md` file, the pick also sends the text of that document. To turn picks off, put `pick = false` in `~/.monot/extract.toml`.
- The update check asks github.com for the latest release when a session starts, at most once in 24 hours. It sends no prompt, memory or session text. To turn it off, set `MONOT_UPDATE` to `0` in the `env` key of `~/.claude/settings.json`.

Before Monot sends session text or a document, it replaces each secret it finds with `[REDACTED:<rule-id>]`. It finds secrets with the rules of gitleaks, a secret scanner, and with a rule of its own for passwords in URLs, and for passwords and tokens in `NAME=value`. A secret that no rule matches is sent as it is. Extraction and picks need no API key. If your `claude` program is logged in with a Claude plan, their calls count against the usage limits of your plan. If it is logged in with an Anthropic Console account, the calls are billed as API usage. Nothing else leaves your machine.

When one owner, such as `acme` in `github.com/acme/web`, has a public repo and a private repo, a handoff record of the private repo can reach a session of the public repo. Claude could then repeat private text in a commit, a PR or an issue of the public repo. This can happen when a prompt names a ticket or a document that a record of the private repo also names. Monot cannot see which repo is public. The [handoff record docs](https://monot.dev/docs/handoff-records.html#when-monot-injects-a-record) list when this happens.

## Turn Monot off or remove it

To disable Monot for one session, start Claude with `MONOT=0 claude`. Monot then adds no memory or handoff record to Claude's context, writes no handoff record, starts no pick and does not queue the session for extraction. The MCP tools, which let Claude read, store, delete and flag memories, show daily counts and search past sessions, still answer when Claude calls them.

To remove Monot completely, run the three commands below. The last command deletes the whole folder that `MONOT_HOME` names in your shell, else `~/.monot`. It deletes every memory, handoff record and setting that Monot wrote there, and also any other file in that folder. You cannot undo it. So look into the folder before you run the command. If you set `MONOT_HOME` only in the `env` key of `~/.claude/settings.json`, your shell does not see it, so run `export MONOT_HOME=<the same folder>` first.

```sh
claude plugin uninstall monot@monot
rm ~/.local/bin/monot
rm -rf "${MONOT_HOME:-$HOME/.monot}"      # every fact, handoff record and setting Monot wrote
```

## Docs

The [docs](https://monot.dev/docs/) explain when Monot gives a session a handoff record, how Monot chooses memories, the MCP tools that Claude can call, extraction, picks, every setting in `extract.toml`, the text that Monot can add to your Claude Code status line, and where Monot keeps its files.

## Working on Monot

```sh
cargo test                       # Runs the unit tests and the hook tests of the binary.
cargo build --release            # Builds target/release/monot, which the harness tests run.
python3 eval/test_harness.py     # Runs the tests of the eval harness itself.
```

`GLOSSARY.md` defines the words that the code and the docs use, such as memory, fact, handoff record, extraction and pick.

## Sponsor

You can support the work on Monot through [GitHub Sponsors](https://github.com/sponsors/rajnandan1).

## License

Monot uses the MIT license. The text is in `LICENSE`. `third_party/gitleaks/` holds the default rules of gitleaks v8.30.1. These rules also use the MIT license, and their license text is in `third_party/gitleaks/` too.

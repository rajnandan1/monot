# Monot

Monot tells your next Claude Code session about the branch, the repo and you.

- It keeps one handoff record per Git branch: the goal, the tickets and PRs, the commands that Claude ran, your last request and Claude's last answer. When you open a new session and your prompt names the ticket, the PR or a file from that record, Claude gets the record together with your prompt.
- It saves decisions, preferences and other lasting facts from past sessions as memories. With each prompt, Claude gets the few memories that match it. A model can choose one more in the background, which is called a pick.

The records and memories are plain Markdown files under `~/.monot/` on your computer. To keep them in another folder, set `MONOT_HOME` to that folder. Then read `~/.monot/` on this page as your folder.

## Install the monot program first

The plugin does nothing until you install a program called `monot`, which the plugin's hooks and MCP server run. The program supports macOS on Apple silicon and Linux. It does not support Intel Macs, and on Windows it needs WSL. In chat on claude.ai the plugin does nothing.

```sh
curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh
```

Then start a new Claude Code session, and run `monot doctor` in your terminal to check the install.

## Try it

Work on a feature branch for a session first, so that Monot has something to remember. Then type prompts like these in a new Claude Code session:

- "Continue ABC-12, the export job times out." Claude starts with the record of the branch where you worked on ABC-12.
- "What did we decide about export retries?" Claude searches the saved memories.
- "Remember that we release only from main." Claude saves it for later sessions.

## Data and network use

Monot reads the transcripts of your Claude Code sessions and Claude Code's own memory files on your computer, so that Claude can search them. If you also install Monot in Codex, it reads your Codex sessions too. For a Codex session, extraction and picks (see below) send to OpenAI through your `codex` login instead of to Anthropic. The two also share what Monot knows: Claude can search your Codex sessions, and Codex can search your Claude Code sessions.

Four parts of Monot use the network. The first three are on by default. To turn one of them off, change or add its line in `~/.monot/extract.toml`, which Monot creates in your first session:

- `extract = false` stops extraction. When a session ends, or has had no new message for 30 minutes, extraction sends Anthropic a condensed copy of that session, so that a model can write down the facts worth keeping. It also sends the saved memories that are most like those facts, which can include Claude Code's own memory files, so that Monot does not save one fact twice.
- `pick = false` stops picks. During a session, a pick sends Anthropic your prompt, a condensed copy of the session so far, the name of your Git branch, and the names and descriptions of saved memories, so that a model can choose one. If your prompt names a text document on your computer, such as a `.md` file, and has 10 words or fewer besides the path, the pick also sends the text of that document.
- `update = false` stops updates. At most once a day, Monot checks github.com for a new release of the `monot` program and installs it without asking.
- `github = "github.com/acme/exporter"` turns on the GitHub check for that repo. It is off by default. It asks GitHub, through your own `gh` login, for the status of the issues and pull requests that your memories name, and sends only the repo and the number.

Extraction and picks run through your own `claude` login, so they count against your plan's limits or your API billing. Before Monot sends session text, a prompt or a document, it replaces the secrets that it recognizes. It cannot recognize every secret, and it does not look for secrets in the saved memories and Claude Code memory files that it sends. Monot has no server of its own and collects no telemetry.

To remove Monot, uninstall the plugin. If you still use Monot in Codex, keep the program and the memories, because Codex uses the same ones. If you do not, also delete `~/.local/bin/monot` and the `~/.monot/` folder, which holds every memory, record and setting. If you set `MONOT_HOME`, look in that folder first, because it can also hold files that are not Monot's.

[Docs](https://monot.dev/docs/) · [Privacy and tokens](https://monot.dev/docs/privacy-and-tokens.html) · [Source and issues](https://github.com/rajnandan1/monot) · MIT license

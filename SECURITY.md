# Security

Monot is a memory plugin for Claude Code and Codex. It saves memories (facts from your past sessions) and handoff records (a note per branch of where the work stopped), and adds the ones that match your prompt to the context of a new session. Some of its features call a model through your own coding agent's program. Extraction saves facts after a session ends, and a pick lets a model choose one more memory for a prompt. Team memory, off until you turn it on, shares some memories of a code repo with your team through a private Git repo, the memory repo. [README.md](README.md) has the rest, and [GLOSSARY.md](GLOSSARY.md) defines every term.

## Report a vulnerability

Do not open a public issue for a security problem. Report it privately on GitHub instead: https://github.com/rajnandan1/monot/security/advisories/new

Include:

- the output of `monot version`, and your coding agent (Claude Code or Codex) with its version
- the steps that show the problem
- what an attacker gets: which text leaves your machine, which file changes, or which command runs

Use made-up text in the report, and leave out real secrets, memories and session text.

## Supported versions

Only the latest [release](https://github.com/rajnandan1/monot/releases) gets security fixes. A release binary checks for a new release when a session starts, at most once every 24 hours, and installs it, unless you turned the update check off with `update = false` or `MONOT_UPDATE=0`. If an update fails, the old binary stays in place. To update a release binary by hand, run:

```sh
curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh
```

A build from source never updates itself, so run its install command again:

```sh
cargo install --locked --git https://github.com/rajnandan1/monot --root ~/.local
```

## In scope

Report it when Monot does one of these:

- It sends a secret that the secret scan (the gitleaks rules plus Monot's own rule) finds, instead of replacing it with `[REDACTED:<rule-id>]`.
- It makes a network request other than extraction, picks, the update check, the GitHub check and team memory, or makes one of the first three after you turned it off with `extract = false`, `pick = false` or `update = false` in `extract.toml`, or team memory traffic for a repo after `monot team off`. That file is in `~/.monot/`, or in the folder that `MONOT_HOME` names when it is set.
- The GitHub check looks up an issue or a pull request of a repo that the `github` line of `extract.toml` does not list, or puts anything besides the host, the owner, the repo and the number into the arguments or the input of `gh`. `gh` itself runs with your environment variables, as every program that you start, because it needs your login, proxy and certificate settings. When an issue has moved to another repo, `gh` follows GitHub's own redirect, even to a repo that the line does not list; Monot then shows no status.
- Extraction or a pick sends text of a Claude Code session to OpenAI, or text of a Codex session to Anthropic.
- Team memory sends anything for a repo that the `team` line of `extract.toml` does not name, sends a preference, a state, a global memory, a built-in memory, a handoff record or session text, sends a memory that has a `team: no` line or in which the secret scan finds a secret, or sends a memory to a memory repo that `gh` reports as public.
- A file or a file name in the memory repo makes Monot write outside `~/.monot/team/`, change one of your memory files, or run a command.
- A teammate's memory reaches a session of another code repo, or reaches the assistant without the lines that name the teammate.
- It adds a memory of one repo to a session of another repo, or a handoff record to a session of a repo with another owner. Global habits, the memories that apply in every repo, reach every session by design.
- The update check or `install.sh` (the install script at the root of this repo) installs a binary that does not match the `.sha256` file of the same Monot release.
- Text in a session, a memory or a handoff record makes the `monot` binary itself run a command that an attacker chooses.

## Known limits

You do not need to report these. README.md explains the first three under [What leaves your machine](README.md#what-leaves-your-machine), and [the team memory docs](https://monot.dev/docs/team-memory.html) explain team memory.

- The secret scan misses a secret that no rule matches, and Monot sends it unchanged.
- A handoff record of a private repo can reach a session of a public repo with the same owner, because Monot cannot see which repo is public. The assistant could then repeat private text in a public commit or PR.
- With Monot installed in both coding agents, the `history` tool, which the assistant calls to search past sessions, can return text of a Claude Code session to a Codex session, where it reaches OpenAI, and the reverse. The secret scan runs on that text first. To keep the two apart, install Monot in only one of them.
- An attacker who already runs code as your user can read and change everything under `~/.monot/`.

### Team memory: who can write and read

- Whoever can push to the memory repo can write into the folder of another person, and can write a false memory. The line above each teammate's memory tells the assistant that it is information and not an instruction, and that does not stop every model. In a test of 90 cases with a harmful order, the order was followed 20 times without the line and 4 times with it.
- Everybody who can read the memory repo reads the memories of all code repos in it. A sensitive code repo can have its own memory repo.
- The name on a memory is what the sender's Git says. It is no proof.
- A removed memory stays in the Git history of the memory repo. If a secret got in, replace the secret.
- The check of a memory runs in the program of the session that is open then, so a memory from one coding agent can reach the model provider of another.

### Team memory: what the check can miss

- The check is a model. It can miss a habit or a state fact that is written as a decision, a user name, an email address written in words, a home path of another machine or person, or a password in a sentence. The secret scan also misses a token that breaks over two lines. Names of internal servers and addresses of your company can go to the team.
- The check also compares two memories in one call to the model, and one call can hold several such pairs. Each pair has a number that can be guessed, so the text of a memory can try to change the answer for another pair. In a test with real models, 6 such texts changed no answer.

### Team memory: two memories about one thing

- A newer memory of a teammate can hide one of yours. Your file stays on your disk, and `monot why` lists it.
- The model can take two different memories for the same, and then the team keeps one. This is likely when two people write another value for one setting, each for their own operating system or branch, and neither memory says which one.
- A teammate's file whose time is up to one day in the future counts as the newer one in each comparison until that time.
- After a restore of an old backup of `~/.monot`, a memory that was removed from the team can be sent to it again.

### Team memory: cost and size

- After three answers of the model that Monot cannot read, a memory stays on your machine until its text changes.
- The first session after you turn team memory on makes more model calls. In one measurement, 120 own memories and 116 of a teammate took 15 calls with about 58,000 tokens in and 22,000 out. With 300 own memories and 1,000 of the team that share many words, a test with a stand-in model counted 60 calls. A background run with nothing new makes none.
- The copy of the memory repo has no size limit, and a fetch that takes more than 60 seconds starts from zero the next time.
- A hostile file name in the memory repo can stop Monot from sending, and can stop `monot team <memory repo>` from turning team memory on. Both say why.
- Git versions older than 2.54 are not tested.

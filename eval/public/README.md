# Public eval set

Made-up Claude Code sessions, memories and labels that anyone can replay through the `monot` binary to get Monot's numbers. Everything here is invented: the repos (`tidepool`, `lanternfish`, `quillcart`), the people, the ticket IDs, the PR numbers, the commit hashes and the paths.

## Run it

You need Python 3, a `monot` binary that you built or installed, and a logged-in Claude Code, or a logged-in Codex for `--codex`. Run the commands from the repo root.

```
python3 eval/public.py --binary "$(command -v monot)"
```

`--binary` takes any `monot`; without it the runner uses `target/release/monot`, which `cargo build --release --locked` makes. `--json out.json` also writes the numbers as one JSON object.

This run replays the set the way a default install behaves, with picks on. A pick is the one memory, or none, that a model chooses for a prompt in a background job. So the run calls the model once per case through the `claude` on your `PATH`: 65 calls, in the published run about 2,170 input tokens and 140 output tokens each, in about 3 minutes. The run uses the model that a new install uses and prints its name. Without a logged-in `claude` the runner stops and names `--no-picks`; it never falls back by itself.

When a pick job fails, times out or is missing, the numbers are not a result. The first line of the output then says how many jobs did not end cleanly, the exit code is 1, and `--json` writes no file. The error text of each such job goes to stderr.

```
python3 eval/public.py --binary "$(command -v monot)" --no-picks
```

`--no-picks` replays the gate alone. It needs only Python 3 and the binary. It makes no model call and no network call, and it does not need `claude`.

The replay builds a scratch home and removes it at the end. The binary runs with `HOME` and `MONOT_HOME` in that scratch home and with its update check off, so your own memories stay out of the run and the run leaves nothing in them.

For a run with picks the scratch home also gets a link to the login of `claude`: the Keychain folder on macOS, and `~/.claude/.credentials.json` on Linux. Through the link `claude` uses your real login as in a normal session, so it can renew the login there.

The replay uses the first suitable folder outside your home. It tries the temp folder, `$XDG_RUNTIME_DIR`, `/dev/shm` and the checkout's `target/` in that order.
Monot ignores paths that contain `/tmp/`. On macOS the replay also tries the folder from `getconf DARWIN_USER_TEMP_DIR`.
If no folder fits, the replay stops. On Linux this can happen when the checkout is under `/tmp/` and the other folders are unavailable.

A pick request holds the names and descriptions of the set's memories, the session so far and the prompt, and in the session's tool calls the path of the scratch home. Under `target/` that path holds the path of your checkout, so the request then names whatever that path names, such as your user name.

## As Codex sessions

`--codex` replays the same sessions and labels as Codex sessions, and the picks go through your own `codex`:

```
python3 eval/public.py --binary "$(command -v monot)" --codex
```

The hooks are those of `codex-plugin/hooks/hooks.json`: the replay runs their `monot` commands with `--codex`. The scratch home has Monot in Claude Code too, so the set's Claude Code memory files count. This is a setting of the replay only: a Codex user does not need Claude Code. Without a logged-in `codex` the run stops and names `--no-picks`.

`--codex --no-picks` needs only Python 3 and the binary. The published Codex numbers are in [RESULTS-codex.md](RESULTS-codex.md) and [result-codex.json](result-codex.json).

## Published results

[RESULTS.md](RESULTS.md) is the table of one run in Claude Code with picks on the maintainer's machine, and [result.json](result.json) holds the same numbers. Both give the date, the binary's version, the model and the platform.

What to expect from your run: the gate-alone counts equal the published ones, because that replay has no model in it. The default install's counts can differ a little, because a model chooses the picks. The latency depends on your machine.

To publish, the maintainer runs the set with the released binary and commits both files:

```
python3 eval/public.py --binary "$(command -v monot)" --json eval/public/result.json > RESULTS.new && mv RESULTS.new eval/public/RESULTS.md
```

A run that stops early or has a pick job that did not end cleanly changes neither file.

No CI job runs the set with picks. `cd eval && python3 -m unittest test_public` checks the set and the runner, with no model call; the macOS build job runs it too.

## Question test

Extraction is the step that stores facts from a finished session. The replay above turns it off, and the question test runs it. Extraction reads the made-up sessions, a fixed model gets only the stored facts, and it answers questions about the sessions. When extraction loses a fact or stores it wrong, the model cannot answer the question about it correctly.

```
python3 eval/public_extract.py --binary "$(command -v monot)"
```

It needs Python 3, a `monot` binary and a logged-in Claude Code. It does the whole test three times, which takes about 15 minutes. `--runs N` changes the number of runs and `--json out.json` also writes the numbers as JSON.

Each run gives each repo an empty scratch home. One extraction worker reads the sessions of the repo and one session with nothing to save, oldest first, so a later session can change what an earlier one stored. When a call gives no usable reply, its session runs again after the other sessions of its repo, and a line under the table says how many calls did. The model then answers all questions of the repo in one call, three times, and the answer that it gives at least twice counts. The answering model and its effort are constants in the script, so two runs that you compare are answered the same way.

The table gives the right answers over all runs, with the lowest and the highest run, and then the right answers for each kind of question:

| Kind | Right answer | Example |
|---|---|---|
| `detail` | An exact value, path, name or reason. | The shortest delay that a retry function returns. |
| `subject` | A value that is easy to give to the wrong thing. | The column delimiter of an export that also has a decimal comma. |
| `newest` | The newest state of something that changed later. | The pull request that is open now. |
| `leave_out` | "The notes do not say.", because extraction must not store the value. | What one command printed. |

Read the size next to the score: the facts and characters stored, as the mean per run. A prompt can reach the same score with far more text, and that text later fills the user's context. The table also counts the sessions with nothing to save that gave no fact, and lists each missed question.

To compare two extraction prompts, run the script with a binary of each. The changed prompt is worse when each of its runs scores below every run of the other one. When the ranges overlap, the test shows no difference in the score.

A run is not a result when a session is not extracted to its end, or when an answer call fails twice. The first line of the output then starts with `FAILED RUN`, the exit code is 1 and `--json` writes no file.

[RESULTS-extraction.md](RESULTS-extraction.md) is the table of three runs on the maintainer's machine, with a source build, and [result-extraction.json](result-extraction.json) holds the same numbers and the counts of each run. To publish, the maintainer builds the binary and commits both files:

```
python3 eval/public_extract.py --json eval/public/result-extraction.json > RESULTS.new && mv RESULTS.new eval/public/RESULTS-extraction.md
```

The test does not show whether later sessions use a stored fact. It also does not run the step that completes the paths of a pointer fact from the repo's files.

### Add a question

Add it to `questions/<repo>.json`:

```json
{"id": "csv-delimiter", "kind": "subject", "sessions": ["tidepool-03"],
 "ask": "Which character separates the columns of the CSV export?",
 "answer": "a semicolon", "wrong": ["a comma", "a tab"]}
```

`sessions` names the sessions that hold the answer. For `leave_out`, `answer` holds the real value. Decide the question and its answer from the transcript before any run, and change them only when they are wrong about the session, never to move a number. Then check the questions:

```
python3 eval/public_extract.py --check
```

`--check` asks each question with no notes, where the answer must be "The notes do not say.", and with the full sessions, where it must be `answer`. Run it after each change to a question or to the answering model. `cd eval && python3 -m unittest test_public_extract` checks the runner and the question files with no model call.

## What the set holds

| Path | What it is |
|---|---|
| `sessions/<repo>/<session>.jsonl` | One transcript, in the shape Claude Code writes. |
| `sessions/<repo>/<session>.labels.json` | The labels of that session. |
| `memories/<repo>/`, `memories/global/` | Memories in the format Monot stores. A memory exists from the date in its `source` line on. |
| `memories/builtin/<repo>/` | Memories in the format of Claude Code's built-in memory. |
| `trees/<repo>/` | The few repo files that pointer memories cite. Monot drops a pointer to a file that is gone. |
| `questions/<repo>.json` | The questions of the question test. |
| `questions/sessions/<repo>/` | A short session with nothing to save, for the question test. The replay does not read it. |

The sessions replay in time order, as one user working in the three repos over thirteen days. Monot writes the handoff records itself during the replay, so the set holds none.

A case is one real prompt. Every real prompt of the set is a case, and the label file gives each one the memories that are useful for it:

```json
{
  "prompts": {
    "p1": {"useful": ["tidepool/export-csv-semicolon"], "near_miss": ["tidepool/csv-export-cache-ttl"]},
    "p2": {"useful": []}
  },
  "handoff": {"earlier": "tidepool-03", "receives": {"tickets": ["TID-150"], "paths": ["src/tidepool/export_csv.py"]}}
}
```

- `useful` names the memories that are useful for the prompt. A memory is useful when it states a fact, decision, pointer or gotcha that the task in the prompt needs and the prompt does not already contain. An empty list means nothing should be injected.
- `near_miss` names memories of the same repo that share words with the prompt and are about another topic.
- `handoff` makes the session the later one of a handoff pair. `receives` names the identifiers it should get from the earlier session. An empty `receives` means the later session is on another task, and nothing should carry over.

Each label was decided from its scenario before the first replay. An independent blind review then changed five labels that did not follow the definition of useful above. A label changes only when it was wrong about the scenario, never to move a number.

## Routes the replay runs

A route is a hook of `plugin/hooks/hooks.json` that can put a memory into a session. The scratch home has the settings that Monot writes for a new install, with one change: `extract = false`, because the set's memories stand in for extraction.

| Route | Hook | In the replay |
|---|---|---|
| Handoff record push | `monot recall` on the prompt | Yes, in both views. Carry-over measures it. |
| Gate | `monot recall` on the prompt | Yes, in both views. |
| Pick | `monot recall` starts the job, and `monot deliver` after a tool call delivers it | Default install only. The replay waits for the job, then calls `deliver` once in a turn that has a tool call. A turn with no tool call drops its pick, as in a live session. |
| Habit list | `monot habits` at session start | Default install only. |
| Hot cache | `monot handoff` at session start | No. A default install has it off, and it needs the record of which memories earlier real sessions used. |

The replay cannot make a pick late, because it waits for each job. A live session drops a pick that is not ready by the turn's last tool call. The `recall` and `history` tools are not hooks: Claude decides to call them, so the replay leaves them out.

## The numbers

The table has two views. "Gate alone" is a replay with picks off, in which only the gate puts a memory into a session. "Default install" is the replay with the gate, the picks and the habit list.

| Number | Numerator | Denominator |
|---|---|---|
| Precision | Memories that reached Claude at a prompt and are labeled useful for the case | All memories that reached Claude at a prompt: the gate's injections and the delivered picks |
| False injections | Memories that reached a case labeled "nothing should be injected" | The same as for precision |
| Near-miss injections | Near-miss memories that reached their case | Near-miss memories, counted once per case |
| Useful memories not delivered | Useful labels whose memory no route put into the session at or before the case | Useful labels, one per memory and case |
| Carry-over | Labeled identifiers that a handoff record pushed by the later session's third real prompt holds | Labeled identifiers of all handoff pairs |
| Pushes to another task | Later sessions on another task that got a handoff record | Later sessions on another task |
| Recall hook latency | p50 and p95 of the `monot recall` run time in ms, process start included | One timing per case |

Precision, false injections and near-miss injections are also split by origin: gate or pick. The false injections cell also gives how many of the "nothing should be injected" cases a memory reached. The habit list counts only in "useful memories not delivered": its lines come at session start, so they are not injections. "Deliveries by route" gives how many memories each route delivered. The gate can deliver less in the default install than alone: a session gets each memory once, so the gate does not inject a memory that a pick already delivered. "Useful memories not delivered" is wider than a miss in `GLOSSARY.md`: it also counts a useful memory that the search never scored.

## What the set does not measure

- **Extraction.** The replay turns it off and uses memories that were written by hand, so the quality of what extraction writes is not in its numbers. The [question test](#question-test) measures that.
- **Pick timing.** See "Routes the replay runs".
- **Expiry and stale records.** Monot compares both with today's date, so a replay of dated sessions cannot show them.
- **Live use.** The set is small and made up. Its numbers describe this set.

## What could be measured next

The set measures what reaches Claude, not what Claude does with it. Some of the next measurements need no model, and some need paid sessions:

| Measurement | Today | What is missing |
|---|---|---|
| Hook p50 and p95 latency | Measured here for each run. `monot dashboard` and `monot stats` show it for your own sessions. | Nothing. |
| Context overhead | `monot stats` prints the added tokens of your own sessions, estimated from characters. | This set does not print it. The replay already has each injected text, so it needs no model. |
| Tokens of Monot's own model calls | Published here for picks by the replay and for extraction by the question test. `monot stats` prints both for your own sessions. | Nothing. |
| Total tokens for a task, with and without Monot | No. | Whole sessions that Claude runs, with and without Monot. Costs tokens. |
| Task completion rate | Not on this set. `eval/clbench.py` scores answers with and without Monot on a public benchmark. It runs whole sessions and costs tokens. | Tasks with a checkable result in this set's repos. |
| Time to the first correct action, and prompts before productive work | No. | Whole sessions, and a label for the first correct action of each task. |
| Repeated investigations | No. | Pairs of sessions in which the second needs a result that the first one found, and a check for the repeated search. |
| A rejected approach suggested again | No. `eval/contradicted.py` looks at a related question, whether a delivered memory later turns out wrong. | Tasks whose obvious answer an earlier session rejected, run with and without Monot. |

Carry-over is not task completion. It counts the identifiers that a later session received, whether or not Claude used them.

## Reply test

`eval/replies.py` checks two replies of the MCP server: whether one `history` search holds the answer to a question, and when `recall` says that it found only weak matches.
It needs Python 3, Git and the binary, runs in temporary homes, and makes no model call and no network call.

```sh
cargo build --release --locked
python3 eval/replies.py target/release/monot
```

- `history`: each question of `questions/` is one search. The script first adds 12 tool calls to each turn of the sessions, so a turn is about as long as a real one. A question counts when the reply holds a fixed phrase of its answer.
- `recall`: it runs the searches of [issue #183](https://github.com/rajnandan1/monot/issues/183), the prompts of the sessions and the held-out searches of [replies.json](../replies.json). `due` counts the replies that should start with the weak match line by the script's own copy of the rule, and `shown` counts the replies that do. A second run adds 1,000 filler memories in another repo; `--filler` sets the number.

The last lines give the five limits of the issue, each with `pass` or `FAIL`, and the exit code is 1 when one fails.
The first three limits fail today, so the exit code is 1. The line appears above the right memory for 3 of 24 held-out searches, and for 11 of the 17 that list no answer. [Issue #183](https://github.com/rajnandan1/monot/issues/183#issuecomment-8093898852) says why the rule stays.
`-v` names each missed question and each search, and `--json out.json` also writes the counts to a file.

`replies.json` has 24 searches that a memory in `memories/` answers and 24 that none answers. It was committed before the weak match rule was written. Do not change it to make a limit pass.

## Answer quality

Live results are unmeasured. We have no estimate of the effect of Monot on answers.
The four cases in [answers](../answers/cases.json) are separate from the public set.
Each case has a prompt, an expected answer, starting files and a list of unnecessary calls.
The `unanswerable` case asks for something that no file and no memory holds, so the expected answer is `NOT RECORDED`.
Its memory and one file give the days of the reminder mails, which are not the answer.
Nine [background facts](../answers/background.json) bring the index size to ten, the minimum for the gate.

From the repository root, build the binary and check delivery for both clients.

```sh
cargo build --release --locked
python3 eval/answers.py --delivery
(cd eval && python3 -m unittest test_answers)
```

The delivery check uses only the binary. It makes no model call or network request.
Both commands report `binary.version` from `monot version` and `binary.sha256` from the binary file.
To compare two builds, run the same command once for each build with `MONOT_BINARY` set to its absolute path.
The default path is `target/release/monot`.
The JSON has a row for each client and case. `gate` lists the injected addresses.
`useful` and `false` count useful and false injections. Picks are off.
For the outdated case, the runner flags the UTF-16 memory and probes `recall` twice.
It searches for the export and reads the exact address.
For that read, `exact_note` checks for the flag note and `exact_original` checks for the full original text.
A case with a `search` runs it with `recall`: `weak_match` says whether the reply starts with the weak match line.
The line is the first line of a reply when no listed memory holds half of the words of the search.
Delivery alone does not show answer quality.

### Live comparison

Use `claude` and `codex` on PATH. Supply a separate test login for each client.
Set `CLAUDE_CODE_OAUTH_TOKEN` for Claude Code and `MONOT_EVAL_CODEX_AUTH` to the JSON of a test Codex login.
The runner creates a temporary home per session. It does not copy a login from your home.
If Codex refreshes the test login, the next session gets the refreshed copy. The runner deletes it after the comparison.
For a retry, get a current test login. A refresh can invalidate the original export even if the session failed.

WARNING: The live command sends the invented cases to the models and spends tokens.
Set `BUDGET` to the approved positive token count before the run. There is no default.

```sh
python3 eval/answers.py --budget "$BUDGET"
```

The runner starts a fresh session for each arm. It gives each client the same prompt and files with Monot off and on.
Claude Code uses `claude-sonnet-5-5` at low effort with Read. Codex uses `gpt-6-luna` at high effort with a read-only shell.
The on arm adds Monot's `recall` tool. Headless sessions skip Monot's hooks, so the runner calls the hooks itself.
Claude Code gets the recall lines through a `UserPromptSubmit` hook. Codex gets the same kind of context before the task text.
As in `clbench.py`, it waits for the pick and simulates a first Read to deliver it before the answer call.
This can give the model a pick earlier than a person would see it.
Extraction reads the prompt, assistant text and file calls after the session. It leaves out tool results and Monot's own calls.

The JSON has 16 rows under `rows`. Each row names the client, case, arm, model, effort, tools and starting files.
The runner strips surrounding space, backticks, quotes and one final period, then compares the answer with `expected`.
The setting `TZ=UTC` must match exactly. The encoding and the garden name can use either case.
Both encodings together or extra words count as wrong.
If the client gives no final answer, `correct` and `unnecessary_calls` are `unknown`.
The runner keeps known token counts and stops before the next session.
`unnecessary_calls` counts each tool call once if its file or query matches a term in `unnecessary`.
The useful case counts repeated diagnosis. The irrelevant case counts calls about the export even if the answer is right.

For the outdated case, `old_memory` records `injection`, `pick`, `search`, `exact_warned`, `exact_unmarked` and `direct_read`.
`direct_read` records a file or shell result that shows the memory outside `recall`.
`reached` means at least one route delivered the old memory. A query alone does not count.
Without a final answer, the runner keeps any delivery it saw. A missing search or read result is `unknown`.
If Claude Code gives no confirmation of hook delivery, the runner reports the affected routes as `unknown` and stops.
`client_tokens` includes cached input and output. `monot_tokens` counts pick and extraction usage from the log once.
The runner checks each Monot model reply for missing usage fields before Monot adds the counts.
It waits for the extraction worker to release its lock before it removes the temporary home.
If the wait times out, the runner stops and reports the known counts. A detached call can still finish after the report.
`total_tokens` adds the two. Compare the totals for each pair to see the extra tokens.

The budget applies across all rows. A session can exceed the remaining budget.
The runner checks `measured_tokens` before it starts the next session. If part of a total is unknown, it counts the known tokens.
It stops on missing usage or a failed session. `stopped` gives the reason.
Missing measurements show `unknown`. Rows that did not run show `unmeasured`.
An incomplete run exits with status 1.

## Add a case

Add a transcript and its label file under `sessions/<repo>/`. The runner finds cases by walking the folder, and `eval/test_public.py` checks that every real prompt has a label.

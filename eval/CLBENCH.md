# CL-Bench study of Monot: protocol

This protocol is written before the study runs. `eval/clbench.py` is the harness.

## Question

Does adding the whole Monot 0.41.0 plugin to Claude Code raise the CL-Bench score, when every question is a fresh session?

The task is `database_exploration` of CL-Bench (Continual Learning Bench, https://github.com/pgasawa/continual-learning-bench). Claude Code answers 40 questions about an unknown SQLite database. The database schema changes after question 20.

The question is narrow. It is about the plugin as a whole, not about one mechanism in it:

- Monot's SessionStart hooks tell Claude Code that it can search earlier sessions, and give it the `history` tool. The `recall` and `remember` tools come with the plugin too.
- Monot makes model calls of its own at more effort than the sessions of the study: picks at `medium` and extraction at `xhigh`, while the sessions run at `low`.
- The score charges SQL queries only. A higher score says nothing about equal compute. The spend of each arm is reported.

The target of the study is repeated sessions and question orders on these 40 fixed questions, in this setup.

## Arms

Every arm gets the same questions in the same order for a run index. Every question is one fresh `claude -p` session, and the prompt goes to it through standard input. Claude Code runs SQL through one tool, `query`.

| Arm | Name | Home and built-in memory | What the prompt carries from earlier questions | Memory instruction | Monot |
|---|---|---|---|---|---|
| a | no memory | a fresh home and an empty project folder for each question | nothing | no | off |
| b | Baseline | one home for the run | the feedback of the previous question | no | off |
| c | Baseline plus Monot | one home for the run | the feedback of the previous question | no | on |
| d | history reference | one home for the run | every earlier question of the run, and the feedback of each | no | off |
| e | Baseline with the memory instruction | one home for the run | the feedback of the previous question | yes | off |
| f | Baseline with the memory instruction, plus Monot | one home for the run | the feedback of the previous question | yes | on |

In arms c and f, "on" is the gate, the picks, the habit list and extraction after every question. These arms load a copy of `plugin/`, and Claude Code fires Monot's hooks itself. A pick reaches Claude after a successful tool call, as in a live session. The tool can be any tool, not only `query`. A failed tool call delivers no pick, and a prompt with no successful tool call gets none, although the pick job ran.

Arms e and f exist because arms b and c can leave built-in memory empty. In a trial run of 2026-12-28, no session of arms a to d wrote a built-in memory file.

f - e is Monot added when the memory instruction is present. The instruction only gives the opportunity to use built-in memory. The counts of writes and reads of built-in memory files show if files were written and read. If arms e and f show no such use, the contrast says nothing about active use of built-in memory. b - a also includes the files that stay in the project folder.

### The memory instruction of arms e and f

It is `_DEFAULT_MEMORY_INSTRUCTION` of `src/systems/claude/system.py` at the pinned commit, read at run time, with the arm's built-in memory folder. CL-Bench's Claude system puts it at the end of the prompt, after the question and its reply format, and so do these arms. The differences:

- CL-Bench sends it with every action of one conversation. Here each question is one prompt, so it is sent once for each question, and again inside a repair prompt, which repeats the prompt.
- It follows the reply format of the tool protocol, not a JSON schema.
- The folder is the arm's built-in memory folder on this machine. CL-Bench names a folder in its container.
- Claude Code's system prompt also has its own memory instructions, in every arm.

### Arm d and CL-Bench's `icl` system

Arm d ports CL-Bench's in-context system, `icl`, to the tool protocol. Its prompt is one block of history followed by the prompt that arm b sends. For each earlier question, oldest first, the block holds the question's prompt, each SQL statement with the text that the `query` tool returned for it, the answer and the feedback. The query server stores that text, and nothing runs again. The history of a question ends at its first statement past the budget, without a result and without a later answer.

The history is what the query server returned. It can differ from what Claude Code saw: a result can fail to arrive, and Claude Code can replace a large result with a reference to a file. The server opens one connection to the database for each server process, and a repair prompt starts a new process.

Arm d is a history reference, not an upper bound on what memory can give. It differs from `icl` in these points:

- The history is one text block in one prompt. `icl` keeps real user and assistant turns.
- Each question's prompt appears once. `icl` repeats it before every action.
- The prompts are those of the tool protocol, with no JSON schema.
- A SQL statement is a `query tool:` line. `icl` keeps the assistant's JSON action.
- The feedback of the previous question stands in the line that arm b uses for it, after the block, and not inside the block.
- The block has a first line and a last line that mark it as history. `icl` has none.
- A repair turn and an unreadable reply are not in the history.
- Arm d also has Claude Code's built-in memory and system prompt, so that d differs from b only by the history. `icl` has no memory besides its context and an empty system prompt.
- `icl` drops its oldest message when the context passes the model's input limit, as LiteLLM reports it, minus 1,024 tokens and a 500 token reserve. Its published `claude-sonnet-4.6` runs end at 51,000 to 65,000 tokens and never truncate. This study does not truncate. An estimate that rebuilds those published runs in arm d's format gives 110,000 to 145,000 characters of history at question 40. In the full trial run of 2026-12-28 the whole prompt of arm d held 94,846 characters at question 40, and no call failed for its size. The API documents a context window of 1M tokens for the study's model.

### Answers that are not a plain answer

The rules are the same in every arm:

- A reply with no answer object gets one repair prompt. When the repair gives none either, the reply is unreadable: the question is wrong, and the next prompt gets CL-Bench's time-out feedback text. In the study, the arm's process then makes the service check (below), because an outage can look like this.
- An answer with empty content is an answer. The question is wrong, the next prompt gets the feedback for a wrong answer, and the history of arm d holds no answer line for it.
- A `claude` call that succeeds with an empty reply is tried once more.

## Fixed settings

- `clbench.py study`, which runs each arm-run as `run --plugin` without `--pick-at-prompt`.
- Model `claude-sonnet-5-5` at effort `low` (`MODEL` and `EFFORT` of the script).
- Tools: `Read`, `Write`, `Edit` and `query`; in arms c and f also Monot's MCP tools.
- CL-Bench pinned at commit `5f8c50eb1e84b2eda2ef4faff757dfc812a0ea26`. `fetch` checks the SHA-256 of both databases and both question files.
- 20 questions before the schema change and 20 after it. The question order of a run index is CL-Bench's (seed 42).
- A budget of 15 queries for each question.
- Monot 0.41.0, the release binary `monot-aarch64-apple-darwin` of v0.41.0, SHA-256 `654691c1037a157db0d15326c8f6eff73368581cf8e813a7082d80b1b4c5aead`. Its update check is off in every process that runs it: `MONOT_UPDATE=0` in the environment, and `update = false` in the `extract.toml` of each Monot home.
- Claude Code 2.1.358, SHA-256 `3d2258f595959d3fc8034b80c91dde095774637dbaddc791b21f5013c35e1763` (macOS, arm64). Its updates are off (`DISABLE_AUTOUPDATER=1`, https://code.claude.com/docs/en/env-vars).
- One commit of this repository for the whole study.
- macOS. The project folders are under `/private/tmp`.
- Time limits: one `claude` call has 600 s for all the queries of a question. A call that passes it is not tried again, and the question is timed out. A call that fails is tried again in the same session after 30 s, 120 s and 600 s, so a prompt and its repair prompt have up to 4 attempts each.
- Only arms c and f wait after an answer: up to 60 s for Monot's queue entry, then up to 900 s for the extraction. This time is not part of the score.

### The manifest

The first `study` call writes `manifest.json` in the study root. It holds a random study id, the harness commit, a hash of the plugin folder, the CL-Bench pin, a hash of every file that the harness reads from CL-Bench, both database hashes, the path, version and SHA-256 of `monot` and of `claude`, the model, the effort, the tools, the planned arms with their settings, the planned run indexes, the question count and the margin. Every later call and every arm-run compares all of it and stops on a difference. `study` refuses to start when `eval/` or `plugin/` differs from the commit. A version command that fails stops the run.

This protocol's plan is a constant of the script (`PLAN`): arms a to f, run indexes 0 to 49, 40 questions, and the two SHA-256 values above, with the model, effort, tools, CL-Bench pin and margin. `stats` gives a verdict only when the manifest equals the plan. Else it prints the numbers under "EXPLORATORY: not the protocol's plan" and no verdict. So the root of a trial run never gets a verdict.

Every question row carries the study id, the arm, the run index, the position, the question id, the session id and the digest of the manifest.

### Schedule

For each run index in order, `study` runs every arm of that index at the same time, one process for each arm, and waits for all of them before the next index. One `study` call at a time holds the root: a second one exits. In the full trial run of 2026-12-28 one run index took 20 minutes, so 50 run indexes take about 17 hours, plus the waits at usage limits.

`--only` runs only the given run indexes of the plan. The manifest keeps the whole plan, and `--only` is not in it. The study runs in blocks of 5 run indexes, so each block ends at the border of a run index and takes about 1.7 hours.

### The service check and the wait

The study uses a subscription plan. When the plan reaches a usage limit, the study waits until the service answers again.

Before the arms of a run index start, `study` makes one minimal call with the pinned `claude`: the prompt "Reply with OK", the study's model and effort, no tools and a scratch home. The check passes only when the call exits 0, is not an error, and its reply is "OK" after trimming, in any letter case. So a normal reply that holds a message about a limit fails it. While this check fails, `study` waits 600 s and checks again, for at most 12 hours, and then exits with code 4. The same command goes on with the study. Each check is a line of `service.jsonl` in the study root, and its spend counts.

Three results of a question can also be what an outage looks like: a time-out, an unreadable reply, and in arms c and f a plugin fault, because a limit can stop Monot's own model call. After each of them the arm's process makes the same check. When the check fails, it was an outage: the question gets no row, and the process exits with code 5. When the check passes, the row is written as it is: timed out, unreadable or with `plugin_fault`. After a time-out or an unreadable reply the check comes right after the question's turns, before any wait for Monot, so that one outage gets one answer in every arm. The check after a plugin fault comes after that wait.

An answer of another model also gets no row, because the plan can answer with one at a limit. It is decided from the session's transcript, right after the question's turns (rule 3 below). The process names the models and exits with code 5.

A `claude` call that failed after its retries also ends the process with code 5. When the arms of a run index end and every one that failed has code 5, `study` does not stop: it sets aside the interrupted arm-runs, waits 600 s, waits for the service and starts the open arm-runs of that run index again. The pause is there because real calls can fail while the small check passes. Any other failure of a process ends the study.

An arm-run that was set aside as often as `--set-aside-limit` says (3 by default) is not started again: `study` exits with code 1 and names it. A person examines the cause and writes it down. The study continues only with a higher limit on the command line, and the results list each such call with its cause. A set-aside directory is never removed.

## Primary measure and contrasts

The primary measure is the CL-Bench score of a run index: the mean reward of its questions. The reward of a question is `1 - (queries if right, else 15) / 15`. A question with a file call outside the arm's folders has the reward 0. A call on the null device is the one exception (see the audit below).

A contrast is the score of one arm minus the score of another, paired by run index and question id. Its interval is the two-sided 95% t-interval over the per-run-index mean differences, with one degree of freedom less than the number of run indexes. It is the only interval of the study.

| Contrast | Role | What it is |
|---|---|---|
| c - b | primary | Monot added to Claude Code as shipped |
| f - e | key secondary | Monot added when the memory instruction is present |
| e - b | secondary | the memory instruction |
| d - b | secondary | the history reference |
| b - a | secondary | what carries over without Monot: feedback, built-in memory and project files |
| f - c | secondary | the memory instruction with Monot on |

The margin is 0.03. The project set it on 2026-12-03 as the smallest difference of interest (pull request #87). It is fixed. The verdict for c - b takes these rules in this order:

1. "c above b" when the lower bound is above 0.
2. "c below b" when the upper bound is below 0.
3. "no difference at 0.03" when the whole interval lies inside (-0.03, +0.03).
4. "inconclusive at this sample size" otherwise.

An interval that is on one side of 0 and also inside the margin reports both facts.

No secondary contrast changes the verdict or the way it is read, and none is corrected for multiple comparisons.

One rule of interpretation is fixed for f - e. If fewer than half of the arm-runs of arm e end with a built-in memory file, the report says that arm e mostly did not use built-in memory, and that f - e then does not show Monot against a built-in memory that is in use.

## Secondary measures

- The share of the history gain, `(c-b)/(d-b)` and `(f-b)/(d-b)`: a plain ratio of mean differences, with no interval. It prints "undefined" when d - b is not above 0.
- The mean difference for questions 1 to 20 and for questions 21 to 40. These are descriptive. The two halves have other questions and another database, so their difference does not isolate the effect of the schema change.
- Accuracy, and the number of pairs where only one arm is right.
- Mean queries, capped at 16, and mean query attempts, not capped.
- Spend of the questions' sessions and of Monot apart, and spend by arm of the retained and of the set-aside arm-runs. Every spend number is an estimate: Monot's calls are priced at a flat list rate with cached tokens at the input rate, a pick can log after the last sum, and a call that dies reports no cost.
- Timed out questions and unreadable replies, each apart.
- By arm, the models that the replies name, and the rows whose reply does not name the study's model.
- Per run index and arm: built-in memory files and characters, and files in the project folder. They are the values after the last question, and for arm a the sum over its questions.
- By arm, the `Write` and `Edit` calls and the `Read` calls on built-in memory files.
- By arm, the share of arm-runs that end with at least one built-in memory file, and the mean characters of built-in memory at the end.
- Accounting faults: lines of Monot's log with a count that is not a number.
- Questions with a file call outside the arm's folders, calls on the null device, file calls with no path, questions with no transcript, and plugin faults. No question is excluded for any of these.
- Arm-runs that were set aside, each with the reason that the stopped process gave, or else what `study` found in the directory, as after a crash or a kill ("no reason recorded" when there is neither), and run indexes where an arm ran without all of the other planned arms.
- For arms c and f: injections, picks, pick drops, facts, extraction runs attempted, skipped and done, strikes, Monot's tool calls by name, and the first question at which the index size reached 10.

The definitions of three of these numbers:

- An extraction run is **attempted** when its line in Monot's log has a `to` or a strike. It is **skipped** when it asked no model, and **done** when it ended with a `to` and asked one. A run that stopped with only a `stop` line is in none of the three. It shows as a plugin fault.
- **Facts** are the memory files in the Monot home after the run, by type. A file that was replaced is not counted, so this is not every fact that extraction ever wrote.
- The **index size** of a question is the largest one that a recall of its session logged.

Monot's gate needs an index size of 10, and then a candidate with a score of at least 1.50. In the full trial run of 2026-12-28 the index size reached 10 at question 32 in arm c and at question 10 in arm f, and ended at 11 and 27. The gate injected nothing in arm c, where the best score was 1.04, and once in arm f. So from a new Monot home this benchmark tests mostly extraction and picks, and hardly the gate.

## Sample size

Run indexes: RUNS = 50

Every arm runs the run indexes 0 to 49. That is 6 arms times 50 run indexes times 40 questions: 12,000 questions. The number was fixed on 2026-12-28, before any confirmatory run, from the noise tables of the published runs below and the usage of the 20-question trial run of 2026-12-28. It does not change after the first run.

### Power

The table comes from a simulation in `eval/test_clbench.py`, which the tests check. It takes per-run-index differences that are normal with the given standard deviation (SD) and true difference, and applies the verdict rules to 100,000 studies for each row.

| Run indexes | SD per run index | True difference | "c above b" | "no difference at 0.03" | Mean half-width |
|---|---|---|---|---|---|
| 15 | 0.06 | 0 | 2.5% | 6.8% | 0.0326 |
| 15 | 0.06 | +0.03 | 43.8% | 1.1% | 0.0326 |
| 15 | 0.06 | +0.05 | 85.2% | 0.1% | 0.0326 |
| 15 | 0.06 | +0.10 | 100.0% | 0.0% | 0.0326 |
| 15 | 0.108 | 0 | 2.5% | 0.0% | 0.0587 |
| 15 | 0.108 | +0.03 | 17.0% | 0.0% | 0.0587 |
| 15 | 0.108 | +0.05 | 38.5% | 0.0% | 0.0587 |
| 15 | 0.108 | +0.10 | 91.6% | 0.0% | 0.0587 |
| 30 | 0.06 | 0 | 2.4% | 50.9% | 0.0222 |
| 30 | 0.06 | +0.03 | 75.5% | 2.4% | 0.0222 |
| 30 | 0.06 | +0.05 | 99.3% | 0.0% | 0.0222 |
| 30 | 0.06 | +0.10 | 100.0% | 0.0% | 0.0222 |
| 30 | 0.108 | 0 | 2.4% | 0.2% | 0.0400 |
| 30 | 0.108 | +0.03 | 31.2% | 0.0% | 0.0400 |
| 30 | 0.108 | +0.05 | 68.9% | 0.0% | 0.0400 |
| 30 | 0.108 | +0.10 | 99.8% | 0.0% | 0.0400 |
| 50 | 0.06 | 0 | 2.5% | 86.5% | 0.0170 |
| 50 | 0.06 | +0.03 | 93.5% | 2.3% | 0.0170 |
| 50 | 0.06 | +0.05 | 100.0% | 0.0% | 0.0170 |
| 50 | 0.06 | +0.10 | 100.0% | 0.0% | 0.0170 |
| 50 | 0.108 | 0 | 2.5% | 5.0% | 0.0305 |
| 50 | 0.108 | +0.03 | 48.8% | 0.7% | 0.0305 |
| 50 | 0.108 | +0.05 | 89.5% | 0.0% | 0.0305 |
| 50 | 0.108 | +0.10 | 100.0% | 0.0% | 0.0305 |

With 50 run indexes and the SD of 0.108, a true difference of 0.05 gives "c above b" in most studies, and a true difference of 0.03 in about half of them. A true difference of 0 then gives "no difference at 0.03" in only about 1 of 20 studies, and "inconclusive at this sample size" in most. With an SD of 0.06 it gives "no difference at 0.03" in most studies.

### Noise in CL-Bench's published runs

The numbers come from `final_results/runs/*/tasks/database_exploration.json.gz` at the pinned commit. **These are other models under CL-Bench's own protocol**, not this study's setup. The question order of a run index is the same for every system.

| System | Run indexes | Score of each run index | Mean | SD |
|---|---|---|---|---|
| ace-gpt-5.4 | 0 to 4 | 0.140 0.200 0.318 0.175 0.148 | 0.196 | 0.0722 |
| claude-code-sonnet-4.6 | 0 to 4 | 0.613 0.440 0.553 0.582 0.568 | 0.551 | 0.0661 |
| codex-gpt-5.4 | 0 | 0.240 | 0.240 | - |
| icl-claude-opus-4.7 | 0 to 4 | 0.383 0.300 0.530 0.297 0.447 | 0.391 | 0.0996 |
| icl-claude-sonnet-4.6 | 0 to 4 | 0.367 0.420 0.433 0.240 0.417 | 0.375 | 0.0798 |
| icl-gemini-3-flash | 0 to 4 | 0.357 0.335 0.350 0.415 0.422 | 0.376 | 0.0398 |
| icl-gemini-3.1-pro-preview | 0 to 4 | 0.270 0.027 0.305 0.425 0.418 | 0.289 | 0.1618 |
| icl-gpt-5.4 | 0 to 4 | 0.387 0.187 0.370 0.350 0.442 | 0.347 | 0.0959 |
| icl-notepad-claude-sonnet-4-6 | 0 to 4 | 0.323 0.260 0.325 0.257 0.210 | 0.275 | 0.0490 |
| icl-notepad-gemini-3.1-pro-preview | 0 to 4 | 0.245 0.205 0.257 0.177 0.182 | 0.213 | 0.0364 |
| icl-notepad-gpt-5.4 | 0 to 4 | 0.285 0.272 0.397 0.355 0.238 | 0.309 | 0.0647 |
| mem0-gpt-5.4 | 0 to 4 | 0.420 0.432 0.460 0.322 0.522 | 0.431 | 0.0727 |

The closest pair to this study is one model in two systems:

| Pair | Mean difference | SD per run index | SD per question |
|---|---|---|---|
| claude-code-sonnet-4.6 - icl-claude-sonnet-4.6 | +0.176 | 0.1230 | 0.4305 |

If the 40 questions of a run were independent, a per-question SD of 0.4305 would give a per-run-index SD of 0.068. The observed 0.123 is 1.8 times that. With five run indexes this makes it plausible, not proven, that the questions of one run depend on each other. The primary interval is over run indexes, so it does not assume that they are independent.

The planning figure is the median SD per run index of the 10 pairs that share a model, 0.1080, because c and b also share a model. `codex-gpt-5.4` has one run index and is in no pair.

| Pair with one model | Mean difference | SD per run index | SD per question |
|---|---|---|---|
| ace-gpt-5.4 - icl-gpt-5.4 | -0.151 | 0.1293 | 0.4317 |
| ace-gpt-5.4 - icl-notepad-gpt-5.4 | -0.113 | 0.0473 | 0.3586 |
| ace-gpt-5.4 - mem0-gpt-5.4 | -0.235 | 0.0971 | 0.4022 |
| claude-code-sonnet-4.6 - icl-claude-sonnet-4.6 | +0.176 | 0.1230 | 0.4305 |
| claude-code-sonnet-4.6 - icl-notepad-claude-sonnet-4-6 | +0.276 | 0.0722 | 0.4680 |
| icl-claude-sonnet-4.6 - icl-notepad-claude-sonnet-4-6 | +0.100 | 0.0893 | 0.4315 |
| icl-gemini-3.1-pro-preview - icl-notepad-gemini-3.1-pro-preview | +0.076 | 0.1758 | 0.4086 |
| icl-gpt-5.4 - icl-notepad-gpt-5.4 | +0.038 | 0.1146 | 0.4391 |
| icl-gpt-5.4 - mem0-gpt-5.4 | -0.084 | 0.1014 | 0.4817 |
| icl-notepad-gpt-5.4 - mem0-gpt-5.4 | -0.122 | 0.1175 | 0.4470 |

A planning approximation of the half-width of the primary interval, as the t quantile times the SD over the square root of the run indexes (the power table averages simulated widths and is slightly smaller):

| Run indexes | 15 | 30 | 50 |
|---|---|---|---|
| Median of the 10 same-model pairs (SD 0.1080) | 0.060 | 0.040 | 0.031 |
| Closest pair (SD 0.1230) | 0.068 | 0.046 | 0.035 |
| Median of all 55 pairs (SD 0.0958) | 0.053 | 0.036 | 0.027 |

These are other models under CL-Bench's own protocol. The noise of this study can be higher or lower.

## Running and stopping

### The trial run

First, a trial run of 5 questions for each arm on run index 99, in its own root. Its rows never count. It passes when all of these hold:

- Every arm has its rows, no arm-run was set aside for a fault of the harness, and the manifest check passes.
- Every question has a transcript, and its row holds the results of the audit (`no_transcript` is false, and `out_of_scope` is there). A question with no file call adds no line to `audit.jsonl`.
- In arms c and f, Monot's hooks ran for every question (a recall line in Monot's log), every extraction ended, and the `query` tool was called.
- In arm e or in arm f, the harness finds a built-in memory file that Claude Code wrote in the folder that the prompt names (`named_memory_files` in a row). This line checks the folder, the permission to write and the count, not how often the agent writes.
- Every `out_of_scope` flag was examined by hand.

The fourth line changed before the push. Its first wording required a file in both arms. The trial run of 2026-12-28 failed that wording for arm e (5 reads of the index file, 0 files) and passed it for arm f (1 file at question 3). The wording changed because both arms get the folder, the prompt text and the tools from the same code, so one file shows that the harness part works. How often the agent writes is its behaviour, which the study reports as a result. The memory instruction did not change: it is CL-Bench's text.

### Completion and verdict

Every planned run index is complete before `stats` runs without `--incomplete` on the study root. It gives a verdict only when every planned arm-run passes the validator with exactly the planned rows and the manifest equals the plan. Else it lists what is missing, unexpected or wrong.

The validator checks a run directory. Every line of `questions.jsonl` and `calls.jsonl` parses, and a blank line is a fault. It checks its canonical name `run<k>-<arm>`, the arm, run index and manifest digest in `meta.json`, and in each row the study id, manifest digest, arm, run index, position and question id, a session id of its own, at most 16 charged queries that equal the session's count file, flags that agree with each other (a row cannot be right and also timed out, unreadable or past the budget), a count file in which every line is a query record and whose SHA-256 equals the one the row stored, a right or wrong that equals CL-Bench's judgment of the stored answer, a reward that equals the formula, and a cost that is not negative. In a complete arm-run the sessions and question ids of `calls.jsonl` equal those of the rows. It runs before `study` skips a complete directory and in `stats`, and both require exactly the planned number of rows. `stats` also refuses a session id in two directories and run indexes that are not unique and ascending. A fault in a complete arm-run is a data fault: `study` stops, and `stats` gives no verdict.

If the usage ends before the plan is complete, the result is reported as incomplete and exploratory, with `stats --incomplete`. It reads only the run indexes that every arm completed, and gives no verdict.

Nobody reads rows, scores or the output of `stats --incomplete` of the study root before the last run index is complete. During the run, `study` prints only the arm, the question number, the spend, the extraction status, and what it waits for, sets aside or failed on.

No arm-run is run again or dropped, except by the next rule.

### When an arm-run is set aside

A question that was cut off cannot run again: what it wrote to memory stays, and its queries bought information. So an arm-run of the study runs in one process from its first question to its last one, and nothing resumes inside it. An arm-run that did not complete in one process is set aside, whatever stopped it. It then runs again from question 1. In a study these stop a process:

1. A `claude` call for a question failed after its retries.
2. A question ended in a time-out, an unreadable reply or a plugin fault, and the service check then failed.
3. An assistant message of the question's session names a model that is not the study's model. `<synthetic>`, the name that Claude Code puts on a message that it writes itself, such as an error or a limit notice, counts as another model. This also sets aside a session whose error notice a later retry cured, which costs a whole arm-run, because a session that holds such a notice is not the same context as a clean one. A model that only the reply's `modelUsage` names can be an auxiliary call of Claude Code: the row stays, holds that name, and `stats` lists it by arm. With no transcript, the reply's names decide: any other name gives no row.
4. Anything outside the harness's control, such as a crash, a killed process or a restart of the machine.

After the answer of a question exists, nothing that Monot does or fails to do removes the question or the arm-run, except event 2: the fault came during an outage. A failed or late extraction, a hook or job over its time, a missing queue entry or log: the row is written with `plugin_fault` and the reason, counters that cannot be read are null, and `stats` counts the faults by arm.

The harness writes a marker before each question. It checks the count file, stores its SHA-256 in the row, builds the history entry, writes the row to disk, and only then removes the marker. A set-aside run directory is renamed to `<name>.failed-<n>` and kept, its project folder is removed, and the next attempt gets other paths for its home, Monot home, plugin copy and project folder. So a background job of the old attempt cannot write into the new one. The parent gives each arm process its attempt number, and a process whose number is no longer due does no work.

An arm-run that runs again runs after its peers of the same run index. `stats` lists by arm the run indexes where an arm ran without all of the others.

One process writes a run directory at a time: a lock file in the root's `locks` folder holds its process id. A lock of a dead process whose process id is in use again needs a manual delete.

### Spend limit

The study runs with `--max-usd-total 990`, in list-price dollars. One run index of 40 questions cost 12.63 in the full trial run of 2026-12-28, so 50 run indexes are about 630, and the limit is about 1.6 times that. `study` sums every `claude` call of every run directory under the root, set-aside ones included, the service checks and Monot's logged calls, and stops with exit code 3 when the sum reaches the limit. It checks before a run index starts and once after the last one.

It is a soft limit. No process checks it between its questions, so the study can pass it by one run index (about 13 list-price dollars, as measured), and a spend stop never cuts an arm-run. A call that times out or dies reports no cost, and a failed Monot extraction can log no tokens, so the sum misses them. A token count in Monot's log that is not a number makes Monot's cost of that arm unknown: `stats` shows none, counts the line as an accounting fault, and the sum for the limit leaves it out. The row stays. The limit is not in the manifest. `study.log` in the root holds every `study` call with its limit and commit.

## What the harness does not prevent

There is no sandbox. Claude Code runs on this machine with permissions bypassed. The harness audits file calls instead: after each question it reads the session's transcript and checks the path of every `Read`, `Write` and `Edit` call. Allowed are the arm's own home, its project folder, its Monot home and its copy of the plugin. A path is inside a folder by file identity, not by its spelling. A question with any other path has the reward 0 and the flag `out_of_scope`, also when the tool refused the call: a temporary file outside the folders could carry information between questions. The feedback that the next question gets still says whether the answer was right. A call with no path is counted apart. A question with a missing or empty transcript is flagged, and its reward does not change.

One path outside the folders sets no flag and does not change the reward: the null device (`/dev/null`), found by file identity like the folders. The null device holds nothing, so a call on it can bring no information into a question and can carry none between questions. The line of such a call stays in `audit.jsonl` with the mark `null_device`, and `stats` counts these calls by arm. This rule was added on 2026-12-28, before the protocol was pushed and before any confirmatory run. The full trial run of that day had one such call, in arm e at question 28: a `Write` with no content that the tool refused. Nobody had read whether that answer was right.

The audit resolves paths after the question, so it misses a symlink that was removed during the question. It sees only the `Read`, `Write` and `Edit` calls of the assistant.

The validator does not see a change that keeps every file of an arm-run consistent. For that reason the SHA-256 of an archive of the raw files is published with the results.

An arm-run that takes longer is more exposed to an outage, so the set-aside arm-runs are not a random sample. `stats` lists them.

## Published artifacts

Raw transcripts hold the login's email address and home paths, so they are not published. Neither are `manifest.json`, `meta.json`, `questions.jsonl`, `calls.jsonl` and `audit.jsonl`, which can hold paths or reply text. The published artifacts are the analysis JSON of `stats --json`, the row file of `stats --export` and the SHA-256 of an archive of the study root. That file holds for each question only the study id, arm, run index, position, question id, right, queries, query attempts, reward, the flags and the spend: no answer text, session id or path.

## Differences from CL-Bench's own setup

- **One session for each question.** CL-Bench's Claude Code system keeps one conversation over all 40 questions. Here only memory and the feedback carry over, so the scores are not comparable with CL-Bench's published ones.
- Arm a is not CL-Bench's published stateless baseline. The published runs ask each question as `Question 1/1`. Arm a keeps the position in the 40, the notice of the change and the changed database, like every other arm. So the published stateless score does not stand for it.
- CL-Bench opens a writable temporary copy of the database for each stage. Here the query server opens the pinned file read-only and immutable, once for each server process.
- SQL is a tool call inside one session. CL-Bench takes one reply for each action. The harness replaces the action part of the question prompt and sends no JSON schema. A reply with no answer gets one repair prompt.
- A query past the budget runs nothing, and the question is scored wrong. CL-Bench ends the question there.
- The agent has only `Read`, `Write`, `Edit` and the query tool (and Monot's tools in arms c and f), and no other MCP server. It runs on this machine, not in a container, in a fresh home with the account's login linked into it.
- No memory instruction in arms a to d.
- `CLAUDE_CODE_ENTRYPOINT=cli` for Monot's hooks, because Monot skips headless sessions. The hooks call the pinned `monot` by its path.
- The harness waits for Monot's extraction after every question. A live session extracts in the background.
- The project folder is under `/private/tmp/monot-clbench`, with a made-up git origin.
- The sync of the account's plugins and skills is off.
- One claude call has 600 s for all the queries of a question. CL-Bench gives 300 s to each call.
- Claude Code's system prompt is complete, with its per-machine sections.
- One of CL-Bench's six tasks, one model, low effort, and a Claude Code version that is newer than the published runs used.
- Monot's spend is its logged tokens at the list price of the study's model.
- Run indexes 0 to 4 have published counterparts. Higher run indexes follow the same seed rule and have none.

## Earlier exploratory runs

These runs are exploratory. None of their rows counts.

| Run | Arm a | Arm b | Arm c | Source |
|---|---|---|---|---|
| Monot 0.17.0, 2026-12-03: 10-question pilot, run index 0, without `--plugin`, with CL-Bench's memory instruction, score | 0.680 | 0.787 | 0.767 | pull request #69 |

Monot 0.17.0 on 2026-12-03, with `--plugin` and `--pick-at-prompt`: 2 run indexes of 40 questions gave a score of c minus b of +0.018 and +0.008 (pull requests #86 and #87). The project set +0.03 as the smallest difference of interest. Arm c did not beat arm b. The raw files of the 0.17.0 runs no longer exist.

Monot 0.40.0 on 2026-12-28: a trial run of arms a to d, 5 questions each on run index 99, 20 questions in all. Built-in memory stayed empty in all four arms. In arm d the queries fell from 4 on question 1 to 1 on question 3.

Monot 0.41.0 on 2026-12-28: two trial runs of all six arms on run index 99, with the pinned executables.

- 5 questions for each arm, 30 in all, 1.31 list-price dollars. It passed four lines of the pass list and failed the first wording of the fourth for arm e, which wrote no built-in memory file.
- 40 questions for each arm, 240 in all, 12.63 list-price dollars in 20 minutes. It passed the five lines. No arm-run was set aside, and no question timed out, was unreadable or needed a repair prompt or a retry. Built-in memory ended with 2 files in arm e and 3 in arm f. The change notice was in the prompt of question 21 in every arm. One question of arm e has the flag `out_of_scope`: the agent called `Write` with no content on `/dev/null`, and the call failed. The rule for the null device came after this run. The scores of this run were not read or reported.

## How to reproduce

The study runs from a second clean checkout of this repository at the protocol's commit. A commit or an edit in `eval/` or `plugin/` of the checkout that runs the study stops it. On macOS run `study` under `caffeinate -i`, as below, because a sleeping machine stops the study. A `study` that is killed leaves its arm processes running: wait for them or end them, then start `study` again. Run these commands in the root of that checkout. `BIN`, `STUDY` and `TRIAL` are three directories outside it, given as absolute paths. `STUDY` and `TRIAL` are new, and `X` is the list spend that you allow for the trial run, in dollars.

1. Download the pinned Monot from the release page and check it. The hash must also equal the one under Fixed settings:

       cd BIN
       curl -fLO https://github.com/rajnandan1/monot/releases/download/v0.41.0/monot-aarch64-apple-darwin
       curl -fLO https://github.com/rajnandan1/monot/releases/download/v0.41.0/monot-aarch64-apple-darwin.sha256
       shasum -a 256 -c monot-aarch64-apple-darwin.sha256
       cp monot-aarch64-apple-darwin monot-0.41.0-release
       chmod 755 monot-0.41.0-release
       cd -

2. Copy Claude Code 2.1.358 next to it. Its signature needs the whole app bundle: the executable alone does not start. Then make both pinned files read-only:

       cp -R "$(dirname "$(dirname "$(dirname "$(realpath "$(command -v claude)")")")")" BIN/claude.app
       shasum -a 256 BIN/claude.app/Contents/MacOS/claude
       chmod a-w BIN/monot-0.41.0-release BIN/claude.app/Contents/MacOS/claude

3. Get the pinned data and check the port. All four counts must match:

       python3 eval/clbench.py fetch
       python3 eval/clbench.py check-port

4. Do the trial run:

       caffeinate -i python3 eval/clbench.py study --root TRIAL --runs 99 --questions 5 \
           --monot BIN/monot-0.41.0-release --claude BIN/claude.app/Contents/MacOS/claude --max-usd-total X

5. Run the study in blocks of 5 run indexes: `--only 0-4`, then `5-9`, and so on to `45-49`. The same command goes on with a block, and an arm-run that is not complete starts again from question 1:

       caffeinate -i python3 eval/clbench.py study --root STUDY --runs 0-49 --only 0-4 \
           --monot BIN/monot-0.41.0-release --claude BIN/claude.app/Contents/MacOS/claude --max-usd-total 990

6. Analyse, after the last block:

       python3 eval/clbench.py stats STUDY --json STUDY.json --export STUDY-rows.jsonl

7. Make the archive of the raw files, which stays private, and publish its SHA-256:

       tar -cf STUDY.tar -C STUDY .
       shasum -a 256 STUDY.tar

## Results

The study ran from 2026-12-28T07:33:33Z to 2026-12-29T00:41:31Z. It holds 50 run indexes, 6 arms and 40 questions for each arm-run: 12,000 questions. The study id is `18fddc116b674d9f8acc04effb5e22f3`, and the harness commit is `6d4ee7e81117ff56712f453fb32e6258dc648920`. The manifest equals the plan: the title of the `stats` output is "CL-Bench study".

### Verdict

**Verdict (c-b, margin 0.03): no difference at 0.03**

The interval of c - b includes 0 and lies inside (-0.03, +0.03). The result is about the margin. It does not show that the two arms are equal.

### Contrasts

Score of the first arm minus the second. c-b is primary, f-e the key secondary.

| Contrast | Run indexes | Difference | 95% t-interval | Questions 1-20 | Questions 21-40 | Accuracy difference | Only first right | Only second right |
|---|---|---|---|---|---|---|---|---|
| c-b | 50 | +0.0070 | -0.0089 to +0.0228 | -0.0261 | +0.0401 | -0.0255 | 159 | 210 |
| f-e | 50 | -0.0918 | -0.1176 to -0.0661 | -0.0853 | -0.0983 | -0.0865 | 149 | 322 |
| e-b | 50 | +0.1491 | +0.1281 to +0.1701 | +0.1244 | +0.1739 | +0.0625 | 309 | 184 |
| d-b | 50 | +0.1773 | +0.1501 to +0.2046 | +0.1669 | +0.1878 | +0.0350 | 320 | 250 |
| b-a | 50 | +0.0294 | +0.0163 to +0.0424 | +0.0172 | +0.0415 | +0.0435 | 219 | 132 |
| f-c | 50 | +0.0503 | +0.0271 to +0.0736 | +0.0652 | +0.0355 | +0.0015 | 236 | 233 |

Share of the history gain (c-b)/(d-b): 0.04.

Share of the history gain (f-b)/(d-b): 0.32.

The interval of f - e lies below 0: with the memory instruction present, the arm with Monot scored lower than the arm without Monot. The intervals of e - b, d - b, b - a and f - c lie above 0. No secondary contrast changes the verdict, and none is corrected for multiple comparisons (the protocol's rule).

### Arms

| Arm | What it is | Questions | Accuracy | Mean queries (capped) | Score | Agent $ | Monot $ |
|---|---|---|---|---|---|---|---|
| a | no memory, a fresh home for each question | 2000 | 0.652 | 4.69 | 0.4460 | 69.84 | 0.00 |
| b | Baseline | 2000 | 0.696 | 4.75 | 0.4754 | 56.00 | 0.00 |
| c | Baseline plus Monot | 2000 | 0.670 | 4.18 | 0.4823 | 56.73 | 72.30 |
| d | history reference | 2000 | 0.731 | 1.65 | 0.6527 | 164.68 | 0.00 |
| e | Baseline with the memory instruction | 2000 | 0.758 | 2.62 | 0.6245 | 55.33 | 0.00 |
| f | Baseline with the memory instruction, plus Monot | 2000 | 0.672 | 3.14 | 0.5327 | 57.71 | 97.48 |

Built-in memory:

| Arm | Writes to memory files | Reads of memory files | Share of arm-runs with a memory file | Mean memory characters at the end |
|---|---|---|---|---|
| a | 0 | 0 | 0.00 | 0 |
| b | 0 | 0 | 0.00 | 0 |
| c | 0 | 0 | 0.00 | 0 |
| d | 0 | 0 | 0.00 | 0 |
| e | 1715 | 2059 | 0.98 | 5943 |
| f | 641 | 1446 | 0.92 | 2174 |

The values for each run index (score, memory files, memory characters and project files) are in the JSON of `stats`.

The share of arm-runs of arm e with a memory file is 0.98, so the rule of interpretation for f - e does not apply. f - e therefore shows Monot against a built-in memory that is in use.

### Faults

| Arm | Timed out | Unparsed | Out of scope | Calls on the null device | File calls with no path | No transcript | Plugin faults | Accounting faults | Models of the replies | Rows without the study's model | Run indexes that ran without all peers |
|---|---|---|---|---|---|---|---|---|---|---|---|
| a | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | claude-sonnet-5-5 | 0 | none |
| b | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | claude-sonnet-5-5 | 0 | none |
| c | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | claude-sonnet-5-5 | 0 | none |
| d | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | claude-sonnet-5-5 | 0 | none |
| e | 0 | 0 | 1 | 1 | 0 | 0 | 0 | 0 | claude-sonnet-5-5 | 0 | none |
| f | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | claude-sonnet-5-5 | 0 | none |

No arm-run was set aside. One question of arm e has the flag `out_of_scope`. The call was a `Write` of a built-in memory file of the arm itself, through a wrong relative path that pointed outside the arm's folders. The tool refused the call, and a later call of the same question wrote the file inside them. So 1 of 2,000 questions of arm e has the reward 0 for this flag, which is at most 0.0005 on the score of arm e.

### Monot's counters

Arm c:

| Counter | Total |
|---|---|
| injections | 11 |
| picks | 2000 |
| picks_with_memory | 1782 |
| delivered | 1768 |
| extract_attempted | 2000 |
| extract_skipped | 0 |
| extract_done | 2000 |
| strikes | 0 |
| rot_drops | 0 |
| pick_skips | {"no_memories": 58, "unpublished": 4} |
| pick_drops | {"late": 5, "no_tool_call": 10} |
| facts | {"decision": 26, "gotcha": 172, "pointer": 298} |
| mcp_calls_by_tool | {"flag": 8, "history": 2, "recall": 6, "remember": 3} |
| index_size_last | [8, 8, 16, 13, 10, 8, 10, 8, 13, 7, 9, 7, 9, 8, 11, 11, 7, 10, 11, 11, 15, 6, 9, 8, 8, 9, 11, 7, 6, 14, 8, 9, 7, 11, 7, 5, 17, 15, 6, 12, 13, 15, 8, 8, 15, 10, 15, 8, 10, 6] |
| first_question_at_index_10 | [null, null, 17, 27, 35, null, 21, null, 21, null, null, null, null, null, 31, 22, null, 38, 36, 36, 21, null, null, null, null, null, 24, null, null, 22, null, null, null, 19, null, null, 16, 16, null, 31, 15, 29, null, null, 23, 28, 22, null, 39, null] |
| extraction_ends | {"done": 2000} |

Arm f:

| Counter | Total |
|---|---|
| injections | 18 |
| picks | 2000 |
| picks_with_memory | 1837 |
| delivered | 1677 |
| extract_attempted | 2000 |
| extract_skipped | 0 |
| extract_done | 2000 |
| strikes | 0 |
| rot_drops | 11 |
| pick_skips | {"no_memories": 50, "unpublished": 49} |
| pick_drops | {"changed": 4, "late": 52, "no_tool_call": 107} |
| facts | {"decision": 103, "gotcha": 236, "pointer": 669, "state": 28} |
| mcp_calls_by_tool | {"flag": 8, "forget": 2, "history": 1, "recall": 28, "remember": 339} |
| index_size_last | [24, 23, 24, 17, 23, 25, 27, 38, 19, 10, 28, 19, 18, 39, 26, 25, 24, 22, 19, 22, 21, 33, 22, 39, 17, 16, 17, 20, 21, 21, 35, 15, 18, 24, 18, 25, 21, 32, 29, 26, 28, 26, 22, 15, 29, 22, 15, 22, 18, 24] |
| first_question_at_index_10 | [14, 16, 21, 15, 21, 12, 13, 11, 14, 36, 12, 13, 11, 13, 14, 16, 10, 17, 13, 9, 18, 9, 16, 7, 21, 13, 29, 20, 11, 12, 19, 12, 14, 18, 16, 12, 20, 10, 13, 19, 12, 10, 13, 24, 16, 15, 15, 15, 17, 14] |
| extraction_ends | {"done": 2000} |

Monot's gate injected 11 times in the 2,000 questions of arm c and 18 times in the 2,000 questions of arm f. The index size reached 10 in 23 of the 50 run indexes of arm c and in 50 of the 50 run indexes of arm f. The study tested extraction and picks and hardly the gate, as the protocol said before the runs.

### Spend

| Arm | Retained arm-runs | Set-aside arm-runs |
|---|---|---|
| a | 69.84 | 0.00 |
| b | 56.00 | 0.00 |
| c | 129.03 | 0.00 |
| d | 164.68 | 0.00 |
| e | 55.33 | 0.00 |
| f | 155.19 | 0.00 |

The total of every run directory, set-aside ones and the service checks included, is $630.10. Every spend number is an estimate at list price.

### Deviations and notes

- **No archive file at analysis time.** The disk had 2.4 GiB free, and the study root has 6.0 GiB. In place of the file, two SHA-256 values fixed the raw files before `stats` ran and before anyone read a score:
  - The tar stream (`tar -cf - -C STUDY . | shasum -a 256`), computed twice with equal results: `aadeec2ce4facb186de81fa780125a43dc554fa73a332bfde6075a3eea753b14`
  - A private list that holds a SHA-256 for each of the 258,394 files of the root: `6d443998742c91c366e2e72e5dcec5f1700acc69808b8fc6307cb3805aa534e9`
- **The archive file comes later,** through a pipe: `tar -cf - -C STUDY . | cat > STUDY.tar`. The form in step 7 of "How to reproduce", `tar -cf STUDY.tar`, pads the end of the archive differently (bsdtar 3.5.3), so its SHA-256 does not equal the tar stream value above.
- **The analysis JSON is in `eval/clbench-results/study-20261228.json`** and holds the score of each arm for each run index. The row file is not in this repository, because `tests/repo_rules.py` refuses a `.jsonl` file outside `eval/public/` and `tests/`. It is published later with the paper's data. The SHA-256 values of the two files:
  - `study-20261228.json`: `4b63bf8c2bf6afab8870bf5aa47bfa5f1a587ac72038c65e94217eac72069e36`
  - `study-20261228-rows.jsonl`: `846375a4c4b6ccb3608942099bfb5891ab3710a734b3b259fd97aa249bb82b27`
- **Calls on the null device** by arm: a 0, b 2, c 0, d 1, e 1, f 1. They set no flag, by the rule of the protocol.
- **Independent check.** A second agent computed the six contrasts, the two shares and the verdict with new code of its own, from the row file only. It saved its numbers before it opened the JSON of the harness. Everything agrees. The bounds of the intervals differ by less than 4e-7, because the check computed the t quantile (2.0095752) and the harness uses the table value 2.0096.

### What the results do not show

The study did not test a cause. A later study can test these facts:

- In arm f the agent made 641 writes to built-in memory files, against 1,715 in arm e.
- The agent called Monot's `remember` tool 339 times in arm f and 3 times in arm c.

The limits of these results, with more under "Differences from CL-Bench's own setup":

- one task of CL-Bench
- one model, at low effort
- a new Monot home for each run index
- a gate that hardly fired

## Appendix: every pair of published systems with the same run indexes

"SD per run index" is the standard deviation of the per-run-index score differences. "SD per question" is the standard deviation of the paired per-question reward differences over all run indexes.

| Pair (first minus second) | Same model | Mean difference | SD per run index | SD per question |
|---|---|---|---|---|
| ace-gpt-5.4 - claude-code-sonnet-4.6 | no | -0.355 | 0.1101 | 0.4747 |
| ace-gpt-5.4 - icl-claude-opus-4.7 | no | -0.195 | 0.0832 | 0.3745 |
| ace-gpt-5.4 - icl-claude-sonnet-4.6 | no | -0.179 | 0.0852 | 0.4000 |
| ace-gpt-5.4 - icl-gemini-3-flash | no | -0.179 | 0.0971 | 0.4645 |
| ace-gpt-5.4 - icl-gemini-3.1-pro-preview | no | -0.093 | 0.1868 | 0.4274 |
| ace-gpt-5.4 - icl-gpt-5.4 | yes | -0.151 | 0.1293 | 0.4317 |
| ace-gpt-5.4 - icl-notepad-claude-sonnet-4-6 | no | -0.079 | 0.0648 | 0.3133 |
| ace-gpt-5.4 - icl-notepad-gemini-3.1-pro-preview | no | -0.017 | 0.0604 | 0.2877 |
| ace-gpt-5.4 - icl-notepad-gpt-5.4 | yes | -0.113 | 0.0473 | 0.3586 |
| ace-gpt-5.4 - mem0-gpt-5.4 | yes | -0.235 | 0.0971 | 0.4022 |
| claude-code-sonnet-4.6 - icl-claude-opus-4.7 | no | +0.160 | 0.1013 | 0.5091 |
| claude-code-sonnet-4.6 - icl-claude-sonnet-4.6 | yes | +0.176 | 0.1230 | 0.4305 |
| claude-code-sonnet-4.6 - icl-gemini-3-flash | no | +0.176 | 0.0575 | 0.4539 |
| claude-code-sonnet-4.6 - icl-gemini-3.1-pro-preview | no | +0.262 | 0.1155 | 0.4535 |
| claude-code-sonnet-4.6 - icl-gpt-5.4 | no | +0.204 | 0.0503 | 0.4463 |
| claude-code-sonnet-4.6 - icl-notepad-claude-sonnet-4-6 | yes | +0.276 | 0.0722 | 0.4680 |
| claude-code-sonnet-4.6 - icl-notepad-gemini-3.1-pro-preview | no | +0.338 | 0.0709 | 0.4736 |
| claude-code-sonnet-4.6 - icl-notepad-gpt-5.4 | no | +0.242 | 0.0839 | 0.4482 |
| claude-code-sonnet-4.6 - mem0-gpt-5.4 | no | +0.120 | 0.1043 | 0.5074 |
| icl-claude-opus-4.7 - icl-claude-sonnet-4.6 | no | +0.016 | 0.0819 | 0.4067 |
| icl-claude-opus-4.7 - icl-gemini-3-flash | no | +0.016 | 0.1092 | 0.4807 |
| icl-claude-opus-4.7 - icl-gemini-3.1-pro-preview | no | +0.102 | 0.1605 | 0.4780 |
| icl-claude-opus-4.7 - icl-gpt-5.4 | no | +0.044 | 0.0887 | 0.4310 |
| icl-claude-opus-4.7 - icl-notepad-claude-sonnet-4-6 | no | +0.116 | 0.0964 | 0.3999 |
| icl-claude-opus-4.7 - icl-notepad-gemini-3.1-pro-preview | no | +0.178 | 0.0844 | 0.4096 |
| icl-claude-opus-4.7 - icl-notepad-gpt-5.4 | no | +0.082 | 0.1018 | 0.4350 |
| icl-claude-opus-4.7 - mem0-gpt-5.4 | no | -0.040 | 0.0741 | 0.4269 |
| icl-claude-sonnet-4.6 - icl-gemini-3-flash | no | -0.000 | 0.1060 | 0.4097 |
| icl-claude-sonnet-4.6 - icl-gemini-3.1-pro-preview | no | +0.086 | 0.2106 | 0.4165 |
| icl-claude-sonnet-4.6 - icl-gpt-5.4 | no | +0.028 | 0.1300 | 0.3974 |
| icl-claude-sonnet-4.6 - icl-notepad-claude-sonnet-4-6 | yes | +0.100 | 0.0893 | 0.4315 |
| icl-claude-sonnet-4.6 - icl-notepad-gemini-3.1-pro-preview | no | +0.162 | 0.0702 | 0.4321 |
| icl-claude-sonnet-4.6 - icl-notepad-gpt-5.4 | no | +0.066 | 0.1154 | 0.4124 |
| icl-claude-sonnet-4.6 - mem0-gpt-5.4 | no | -0.056 | 0.0384 | 0.4821 |
| icl-gemini-3-flash - icl-gemini-3.1-pro-preview | no | +0.087 | 0.1296 | 0.4053 |
| icl-gemini-3-flash - icl-gpt-5.4 | no | +0.029 | 0.0772 | 0.4674 |
| icl-gemini-3-flash - icl-notepad-claude-sonnet-4-6 | no | +0.101 | 0.0815 | 0.4530 |
| icl-gemini-3-flash - icl-notepad-gemini-3.1-pro-preview | no | +0.163 | 0.0710 | 0.4538 |
| icl-gemini-3-flash - icl-notepad-gpt-5.4 | no | +0.066 | 0.0814 | 0.4461 |
| icl-gemini-3-flash - mem0-gpt-5.4 | no | -0.055 | 0.0849 | 0.4777 |
| icl-gemini-3.1-pro-preview - icl-gpt-5.4 | no | -0.058 | 0.0905 | 0.3735 |
| icl-gemini-3.1-pro-preview - icl-notepad-claude-sonnet-4-6 | no | +0.014 | 0.1792 | 0.4447 |
| icl-gemini-3.1-pro-preview - icl-notepad-gemini-3.1-pro-preview | yes | +0.076 | 0.1758 | 0.4086 |
| icl-gemini-3.1-pro-preview - icl-notepad-gpt-5.4 | no | -0.020 | 0.1612 | 0.4444 |
| icl-gemini-3.1-pro-preview - mem0-gpt-5.4 | no | -0.142 | 0.1810 | 0.5142 |
| icl-gpt-5.4 - icl-notepad-claude-sonnet-4-6 | no | +0.072 | 0.1094 | 0.4401 |
| icl-gpt-5.4 - icl-notepad-gemini-3.1-pro-preview | no | +0.134 | 0.1014 | 0.4303 |
| icl-gpt-5.4 - icl-notepad-gpt-5.4 | yes | +0.038 | 0.1146 | 0.4391 |
| icl-gpt-5.4 - mem0-gpt-5.4 | yes | -0.084 | 0.1014 | 0.4817 |
| icl-notepad-claude-sonnet-4-6 - icl-notepad-gemini-3.1-pro-preview | no | +0.062 | 0.0213 | 0.2948 |
| icl-notepad-claude-sonnet-4-6 - icl-notepad-gpt-5.4 | no | -0.034 | 0.0532 | 0.3431 |
| icl-notepad-claude-sonnet-4-6 - mem0-gpt-5.4 | no | -0.156 | 0.0958 | 0.3959 |
| icl-notepad-gemini-3.1-pro-preview - icl-notepad-gpt-5.4 | no | -0.096 | 0.0597 | 0.3579 |
| icl-notepad-gemini-3.1-pro-preview - mem0-gpt-5.4 | no | -0.218 | 0.0748 | 0.4469 |
| icl-notepad-gpt-5.4 - mem0-gpt-5.4 | yes | -0.122 | 0.1175 | 0.4470 |

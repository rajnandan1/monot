# CL-Bench study of Monot: protocol

This protocol is written before the study runs. `eval/clbench.py` is the harness.

## Question

Does Monot 0.40.0 raise the CL-Bench score of Claude Code above the score that Claude Code gets with its built-in memory alone?

The task is `database_exploration` of CL-Bench (Continual Learning Bench, https://github.com/pgasawa/continual-learning-bench). The agent answers 40 questions about an unknown SQLite database. The database schema changes after question 20.

## Arms

Every arm gets the same questions in the same order for a run index. Every question is one fresh `claude -p` session. The agent runs SQL through one tool, `query`.

| Arm | Name | Home and built-in memory | What the prompt carries from earlier questions | Monot |
|---|---|---|---|---|
| a | no memory | a fresh home and an empty project folder for each question | nothing | off |
| b | Baseline | one home for the run | the feedback of the previous question | off |
| c | Baseline plus Monot | one home for the run | the feedback of the previous question | on: gate, picks, habit list, extraction after every question |
| d | full history | one home for the run | every earlier question of the run, and the feedback of each | off |

Arm c loads a copy of `plugin/`, and Claude Code fires Monot's hooks itself. A pick reaches Claude after a tool call, as in a live session, so a question that Claude answers with no query gets no pick.

### Arm d and CL-Bench's `icl` system

Arm d ports CL-Bench's in-context system, `icl`, to the tool protocol. Its prompt is one block of history followed by the prompt that arm b sends. For each earlier question, oldest first, the block holds the question's prompt, each SQL statement with its result, the answer and the feedback. The harness takes the statements from the session's count file and runs each one again on the database of that question's stage: `products.db` for questions 1 to 20 and `products_drifted.db` for questions 21 to 40. A statement past the query budget shows the budget message and no result.

Arm d differs from `icl` in these points:

- The history is one text block in one prompt. `icl` keeps real user and assistant turns.
- Each question's prompt appears once. `icl` repeats it before every action.
- The prompts are those of the tool protocol, with no JSON schema.
- A SQL statement is a `query tool:` line. `icl` keeps the assistant's JSON action.
- Query results are rebuilt, not captured. A statement near the 10 s limit can give another result the second time.
- The feedback of the previous question stands in the line that arm b uses for it, after the block, and not inside the block.
- The block has a first line and a last line that mark it as history. `icl` has none.
- A repair turn and an unreadable reply are not in the history.
- Arm d also has Claude Code's built-in memory and system prompt, so that d differs from b only by the history. `icl` has no memory besides its context and an empty system prompt.
- `icl` drops its oldest message when the context passes the model's input limit, as LiteLLM reports it, minus 1,024 tokens and a 500 token reserve. Its published `claude-sonnet-4.6` runs end at 51,000 to 65,000 tokens and never truncate. This study does not truncate. An estimate that rebuilds those published runs in arm d's format gives 110,000 to 145,000 characters of history at question 40. The API documents a context window of 1M tokens for the study's model. If `claude` refuses a prompt, the run stops.

## Fixed settings

- `clbench.py run --plugin`, started by `clbench.py study`, without `--pick-at-prompt`.
- Model `claude-sonnet-5-5` at effort `low` (`MODEL` and `EFFORT` of the script).
- Tools: `Read`, `Write`, `Edit` and `query`; in arm c also Monot's MCP tools.
- CL-Bench pinned at commit `5f8c50eb1e84b2eda2ef4faff757dfc812a0ea26`. `fetch` checks the SHA-256 of both databases and both question files.
- 20 questions before the schema change and 20 after it. The question order of a run index is CL-Bench's (seed 42).
- A budget of 15 queries for each question.
- Monot 0.40.0, the release binary `monot-aarch64-apple-darwin` of `v0.40.0`, SHA-256 `4412d659147ad0735de5a7aeb528c8904a04f2a94deaf5da0f2a0af962ed7b00`.
- One commit of this repository for the whole study.
- The Claude Code version is not fixed. The harness records it for each run and each question row.
- macOS. The project folders are under `/private/tmp`, and arm d passes a prompt longer than Linux allows for one argument.

## Primary measure and primary contrast

The primary measure is the CL-Bench score of a run index: the mean reward of its questions. The reward of a question is `1 - (queries if right, else 15) / 15`.

The primary contrast is c minus b. Questions are paired by run index and question id. The primary interval is the two-sided 95% t-interval over the per-run-index mean differences, with one degree of freedom less than the number of run indexes. Past 30 degrees of freedom, the quantile of 30 applies.

The margin is 0.03. The project set it on 2026-12-03 as the smallest difference of interest (pull request #87). The rules apply in this order:

1. "Monot helps" when the lower bound is above 0.
2. "Monot hurts" when the upper bound is below 0.
3. "no difference at 0.03" when the whole interval lies inside (-0.03, +0.03).
4. "inconclusive at this sample size" otherwise.

An interval that is on one side of 0 and also inside the margin reports both facts.

## Secondary measures

No secondary measure changes the verdict, and none is corrected for multiple comparisons.

- **d minus b, the headroom check.** d is above b when the primary interval of d minus b lies above 0. When it does not, the study has not shown that the task has room for any memory to help in this setup, and a "no difference" or "inconclusive" verdict for c minus b says nothing about Monot.
- c minus a, b minus a and d minus c.
- For each contrast, a 95% percentile bootstrap that resamples question ids (10,000 resamples, fixed seed), and a two-sided sign-flip test over the per-question mean differences (exact for 12 questions or fewer, else 10,000 flips with a fixed seed). Both treat questions as independent, but the questions of one run share a memory. Their intervals and p values can be too narrow.
- The mean difference for questions 1 to 20 and for questions 21 to 40.
- Accuracy, and the number of pairs where only one arm is right.
- Mean queries, list spend of the agent and of Monot apart, and timed out or unreadable questions.
- Built-in memory at the end of each run: the number of files and their characters. It shows whether built-in memory held anything.
- Monot's counters in arm c.

## Sample size

Run indexes: TBD

### Two stages

The number of run indexes is set by a blinded sample size re-estimation.

1. Stage 1 is run indexes 0 to 4, all four arms.
2. `stats DIR --plan` prints, for c minus b only, the number of complete run indexes, the standard deviation s of the per-run-index score differences, the expected half-width `t(0.975, R-1) * s / sqrt(R)` for each R up to RMAX, and the smallest R whose half-width is at or below the margin. It prints no mean, score, interval or verdict.
3. Stage 2 is run indexes 5 to R-1, where R is that number, capped at RMAX = 15. It is a second `study` call with `--runs 5-<R-1>`. "above RMAX" means R = RMAX. When R is 5 or less, there is no stage 2.

Nobody runs `stats` without `--plan`, or `report`, on the study root before the last planned run index is complete. The final analysis uses every run index of both stages. RMAX can be lowered before this protocol is pushed, and never after. If the maintainer does not allow the usage for stage 2, the analysis uses stage 1 alone, and the results say so.

The final t-interval does not correct for the choice of R from the stage 1 spread. A standard deviation from 5 run indexes is imprecise, so the final half-width can differ much from the expected one.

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

If the 40 questions of a run were independent, a per-question SD of 0.4305 would give a per-run-index SD of 0.068. The observed 0.123 is 1.8 times that, so the questions of one run depend on each other. That is why the primary interval is over run indexes.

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

Expected half-width of the primary interval:

| Run indexes | 5 | 8 | 10 | 15 |
|---|---|---|---|---|
| Median of the 10 same-model pairs (SD 0.1080) | 0.134 | 0.090 | 0.077 | 0.060 |
| Closest pair (SD 0.1230) | 0.153 | 0.103 | 0.088 | 0.068 |
| Median of all 55 pairs (SD 0.0958) | 0.119 | 0.080 | 0.069 | 0.053 |

**If this study were as noisy as the published runs, a half-width of 0.03 would need about 50 run indexes** (53 at the median of the same-model pairs, 67 at the closest pair). At RMAX = 15 the expected outcome is then "inconclusive at this sample size", unless the difference is larger than about 0.06.

## Stop rules

- First, a smoke test of 2 questions per arm on run index 99, in its own root. Its rows never count.
- Every planned run index is complete before `stats` runs without `--plan` on the study root.
- No arm-run is run again or dropped once it has rows.
- An arm-run that a failed `claude` call stopped resumes at the question that failed. What the failed attempt wrote to built-in memory or to Monot's store stays.
- `study` stops with exit code 3 past `--max-usd-total`. It checks before each arm-run and each question. Processes that share a root can each pass the limit by one question. The limit counts finished questions and Monot's calls, not a failed or unfinished `claude` call.

## Differences from CL-Bench's own setup

- **One session for each question.** CL-Bench's Claude Code system keeps one conversation over all 40 questions. Here only memory and the feedback carry over, so the scores are not comparable with CL-Bench's published ones.
- SQL is a tool call inside one session. CL-Bench takes one reply for each action. The harness replaces the action part of the question prompt and sends no JSON schema. A reply with no answer gets one repair prompt.
- A query past the budget runs nothing, and the question is scored wrong. CL-Bench ends the question there.
- The agent has only `Read`, `Write`, `Edit` and the query tool (and Monot's tools in arm c), and no other MCP server. It runs on the host with permissions bypassed, not in a container, in a fresh home with the account's login linked into it.
- No memory instruction. CL-Bench's Claude system asks the agent to keep notes. Without it, built-in memory can stay empty, and then arm b holds only the previous feedback.
- `CLAUDE_CODE_ENTRYPOINT=cli` for Monot's hooks, because Monot skips headless sessions.
- The harness waits for Monot's extraction after every question. A live session extracts in the background.
- The project folder is under `/private/tmp/monot-clbench`, with a made-up git origin.
- The sync of the account's plugins and skills is off.
- One claude call has 600 s for all the queries of a question. CL-Bench gives 300 s to each call.
- Claude Code's system prompt is complete, with its per-machine sections.
- One of CL-Bench's six tasks, one model, low effort, and a Claude Code version that is newer than the published runs used.
- Monot's spend is its logged tokens at the list price of the study's model.
- Run indexes 0 to 4 have published counterparts. Higher run indexes follow the same seed rule and have none.

## Earlier exploratory runs

These runs are exploratory. They used Monot 0.17.0 on 2026-12-03, and their raw files no longer exist.

| Run | Arm a | Arm b | Arm c | Source |
|---|---|---|---|---|
| 10-question pilot, run index 0, without `--plugin`, with CL-Bench's memory instruction, score | 0.680 | 0.787 | 0.767 | pull request #69 |

With `--plugin` and `--pick-at-prompt`, 2 run indexes of 40 questions gave a score of c minus b of +0.018 and +0.008 (pull requests #86 and #87). The project set +0.03 as the smallest difference of interest. Arm c did not beat arm b.

## How to reproduce

Run these commands in the root of the repository. `STUDY` and `SMOKE` are two new directories outside it, and `X` is the list spend that you allow, in dollars.

1. Put the release binary on PATH as `monot`, and compare its hash with the one under Fixed settings:

       gh release download v0.40.0 -p monot-aarch64-apple-darwin
       shasum -a 256 "$(command -v monot)"

2. Get the pinned data and check the port:

       python3 eval/clbench.py fetch
       python3 eval/clbench.py check-port

3. Run the smoke test:

       python3 eval/clbench.py study --root SMOKE --runs 99 --questions 2 --max-usd-total X

4. Run stage 1. To run the arms at the same time, start one process for each with `--arms a` to `--arms d`:

       python3 eval/clbench.py study --root STUDY --runs 0-4 --max-usd-total X

5. Get the sample size of stage 2:

       python3 eval/clbench.py stats STUDY --plan

6. Run stage 2 with the number R from step 5:

       python3 eval/clbench.py study --root STUDY --runs 5-<R-1> --max-usd-total X

7. Analyse:

       python3 eval/clbench.py stats STUDY --json STUDY.json

## Results

Not run yet.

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

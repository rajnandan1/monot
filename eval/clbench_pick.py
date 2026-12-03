#!/usr/bin/env python3
"""The second UserPromptSubmit hook of `clbench.py run --plugin --pick-at-prompt`, for the test copy of hooks.json.

It waits for the pick line of this prompt, then hands the pick over with the prompt: `monot deliver` gets a
PostToolUse payload, and its text goes out as UserPromptSubmit context. Claude Code holds the prompt until then.
One line per prompt goes to the file named in argv[1]. MONOT_HOME and the CLI entrypoint come from the hook.
"""
import json
import os
import subprocess
import sys
import time

from clbench import wait_pick


def main(waits):
    asked = json.load(sys.stdin)
    sid, pid, started = asked["session_id"], asked["prompt_id"], time.monotonic()
    line = wait_pick(os.path.join(os.environ["MONOT_HOME"], "log", "monot.jsonl"), sid, pid)
    seconds, text = round(time.monotonic() - started, 2), ""
    if line.get("memory"):
        payload = dict(hook_event_name="PostToolUse", session_id=sid, prompt_id=pid, tool_name="Read",
                       cwd=asked.get("cwd"), transcript_path=asked.get("transcript_path"))
        out = subprocess.run(["monot", "deliver"], input=json.dumps(payload), capture_output=True, text=True,
                             check=True).stdout
        if out.strip():
            text = json.loads(out)["hookSpecificOutput"]["additionalContext"]
            print(json.dumps({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": text}}))
    with open(waits, "a") as fh:
        fh.write(json.dumps(dict(session=sid, prompt_id=pid, wait_s=seconds, memory=line.get("memory"),
                                 skip=line.get("skip"), chars=len(text))) + "\n")


if __name__ == "__main__":
    main(sys.argv[1])

#!/usr/bin/env python3
"""CL-Bench's SQL as an MCP server on stdio with one tool, `query(sql)`, for `clbench.py run --plugin`.

CLBENCH_DB is the question's database file, CLBENCH_COUNT the session's count file (one line per call, errors
included: the statement and the text the call returned), CLBENCH_RESULT CL-Bench's result template. A call past the
budget runs nothing.
"""
import json
import os
import sqlite3
import sys

from clbench import BUDGET, calls_in, run_sql

OVER = "Query budget used up. Give your answer now."
TOOL = dict(name="query", description="Run one SQL statement on the question's SQLite database.",
            inputSchema=dict(type="object", properties=dict(sql=dict(type="string")), required=["sql"]))


def query(conn, count, template, sql):
    used = calls_in(count) + 1
    if used > BUDGET:
        text = OVER
    else:
        result = run_sql(conn, sql) if isinstance(sql, str) else "ERROR: sql must be a string"
        text = template.format(queries_used=used, budget=BUDGET, remaining=BUDGET - used, result_text=result)
    with open(count, "a") as fh:
        fh.write(json.dumps([sql, text]) + "\n")
    return text


def reply(request, run):
    """The response to one JSON-RPC message, or None for a notification."""
    if "id" not in request:
        return None
    method, params = request.get("method"), request.get("params") or {}
    out = dict(jsonrpc="2.0", id=request["id"])
    if method == "initialize":
        out["result"] = dict(protocolVersion=params.get("protocolVersion"), capabilities=dict(tools={}),
                             serverInfo=dict(name="sql", version="1"))
    elif method == "tools/list":
        out["result"] = dict(tools=[TOOL])
    elif method == "tools/call" and params.get("name") == "query":
        text = run((params.get("arguments") or {}).get("sql"))
        out["result"] = dict(content=[dict(type="text", text=text)])
    elif method == "ping":
        out["result"] = {}
    else:
        out["error"] = dict(code=-32601, message="unknown method or tool")
    return out


def main():
    # immutable: the benchmark's databases are WAL files, which mode=ro cannot open
    conn = sqlite3.connect("file:%s?immutable=1" % os.environ["CLBENCH_DB"], uri=True)
    run = lambda sql: query(conn, os.environ["CLBENCH_COUNT"], os.environ["CLBENCH_RESULT"], sql)
    for line in sys.stdin:
        out = reply(json.loads(line), run)
        if out:
            print(json.dumps(out), flush=True)


if __name__ == "__main__":
    main()

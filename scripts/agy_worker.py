#!/usr/bin/env python3
"""Run one AGY acceptance turn on a dedicated Qiao test run (Python 3.9+).

Select the existing AGY test profile under your home directory and its next ready task.

python3 scripts/agy_worker.py --agy /path/to/agy --qiao target/release/qiao \
    --db /path/to/run.sqlite --project /path/to/repo --gemini-dir ~/agy-test --task 1
"""

import argparse
import asyncio
import json
import os
from pathlib import Path
import signal
import subprocess
import sys


SERVER = "qiao-probe"
CLAIM = f"mcp_{SERVER}_claim_task"
COMPLETE = f"mcp_{SERVER}_complete_task"


def permission(params, granted):
    tool = params["toolCall"]
    expected = COMPLETE if CLAIM in granted else CLAIM
    allowed = tool["title"].lower() == f"run {expected}" and tool.get("name", expected) == expected
    kind = "allow_once" if allowed else "reject_once"
    for option in params["options"]:
        if option["kind"] == kind:
            if allowed:
                granted.add(expected)
            return {"outcome": "selected", "optionId": option["optionId"]}
    return {"outcome": "cancelled"}


async def request(proc, number, method, params, granted):
    async def send(frame):
        proc.stdin.write((json.dumps({"jsonrpc": "2.0", **frame}) + "\n").encode())
        await proc.stdin.drain()

    await send({"id": number, "method": method, "params": params})
    while True:
        line = await proc.stdout.readline()
        if not line:
            raise RuntimeError(f"AGY closed the connection during {method}")
        frame = json.loads(line)
        if "method" in frame:
            if "id" not in frame:
                continue
            if frame["method"] == "session/request_permission":
                details = frame["params"]
                outcome = {"outcome": "cancelled"}
                if method == "session/prompt" and details.get("sessionId") == params["sessionId"]:
                    outcome = permission(details, granted)
                await send({"id": frame["id"], "result": {"outcome": outcome}})
            else:
                await send({"id": frame["id"], "error": {"code": -32601, "message": "Unsupported"}})
        elif frame.get("id") == number:
            if "error" in frame or "result" not in frame:
                raise RuntimeError(f"AGY rejected {method}")
            return frame["result"]


async def turn(proc, args):
    granted = set()
    await request(proc, 1, "initialize", {
        "protocolVersion": 1, "clientCapabilities": {},
        "clientInfo": {"name": "qiao-acceptance", "version": "1"},
    }, granted)
    session = await request(proc, 2, "session/new", {
        "cwd": str(args.project),
        "mcpServers": [{"name": SERVER, "command": str(args.qiao),
                        "args": ["--db", str(args.db), "mcp", "--agent", "agy"], "env": []}],
    }, granted)
    await request(proc, 3, "session/prompt", {
        "sessionId": session["sessionId"], "prompt": [{"type": "text", "text":
            f"Handle one assigned Qiao task (expected id {args.task}). Use only the {SERVER} "
            "MCP tools. Call claim_task once, follow its instruction, and submit the result "
            "string using complete_task with the returned id and receipt. Stop after this task."
        }],
    }, granted)
    if granted != {CLAIM, COMPLETE}:
        raise RuntimeError("AGY did not request both named Qiao tools")


async def run(args):
    env = {k: os.environ[k] for k in ("HOME", "PATH", "TMPDIR", "LANG") if k in os.environ}
    env["BROWSER"] = "/usr/bin/false"
    proc = await asyncio.create_subprocess_exec(
        str(args.agy), "acp", "--stdio", "--disable-telemetry", "--app-data-dir", "acp",
        "--gemini-dir", str(args.gemini_dir.relative_to(Path.home())),
        "--cli_log_file", os.devnull, "--include-default-customizations=false",
        cwd=args.project, env=env, start_new_session=True, limit=8 * 1024 * 1024,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )
    try:
        await asyncio.wait_for(turn(proc, args), timeout=args.timeout)
    finally:
        proc.stdin.close()
        try:
            await asyncio.wait_for(proc.wait(), timeout=3)
        except asyncio.TimeoutError:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            await proc.wait()


def state(args):
    raw = subprocess.check_output(
        [args.qiao, "--db", args.db, "status", str(args.task)], timeout=10,
    )
    task = json.loads(raw)
    if task["agent"] != "agy":
        raise ValueError("expected an AGY task")
    return task["status"]


def next_ready_task(args):
    snapshot = json.loads(subprocess.check_output([args.qiao, "--db", args.db, "snapshot"], timeout=10))
    tasks = snapshot["tasks"]
    done = {task["id"] for task in tasks if task["status"] == "completed"}
    waiting = {edge["to"] for edge in snapshot["edges"] if edge["from"] not in done}
    return min((task["id"] for task in tasks if task["agent"] == "agy" and
                task["status"] == "queued" and task["id"] not in waiting), default=None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("agy", "qiao", "db", "project", "gemini-dir"):
        parser.add_argument("--" + name, type=lambda p: Path(p).expanduser().resolve(strict=True),
                            required=True)
    parser.add_argument("--task", type=int, required=True)
    parser.add_argument("--timeout", type=int, default=120, help="overall ACP deadline in seconds")
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("timeout must be positive")
    if next_ready_task(args) != args.task:
        parser.error("select the next ready AGY task in this dedicated run")
    asyncio.run(run(args))
    if state(args) != "completed":
        raise RuntimeError("the selected AGY task was not completed; inspect qiao status")
    print(f"AGY completed task {args.task}")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.SubprocessError, RuntimeError, asyncio.TimeoutError) as exc:
        sys.exit(str(exc) or "ACP timeout")

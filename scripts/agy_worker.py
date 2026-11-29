#!/usr/bin/env python3
"""Run one AGY acceptance turn on a dedicated Qiao test run (Python 3.9+).

Select the existing AGY test profile under your home directory and its next ready task.

python3 scripts/agy_worker.py --agy /path/to/agy --qiao target/release/qiao \
    --db /path/to/run.sqlite --project /path/to/repo --gemini-dir ~/agy-test --task 1

Use --list-models in place of --task to inspect AGY without starting a model turn.
Add --model ID to a task to choose a model from the newly opened host session.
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
PREVIEW = f"mcp_{SERVER}_preview_plan"
COMPLETE = f"mcp_{SERVER}_complete_task"


def permission(params, granted):
    tool = params["toolCall"]
    available = {CLAIM} if CLAIM not in granted else {COMPLETE}
    if CLAIM in granted and COMPLETE not in granted:
        available.add(PREVIEW)
    requested = next((name for name in available if tool["title"].lower() == f"run {name}"
                      and tool.get("name", name) == name), None)
    kind = "allow_once" if requested else "reject_once"
    for option in params["options"]:
        if option["kind"] == kind:
            if requested:
                granted.add(requested)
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


def model_catalog(session):
    model_state = session.get("models") or {}
    if model_state.get("availableModels"):
        return {
            "source": "session_models", "current": model_state.get("currentModelId"),
            "models": [{"id": m["modelId"], "name": m["name"]} for m in model_state["availableModels"]],
        }
    for option in session.get("configOptions", []):
        if option.get("category") == "model" and option.get("type") == "select":
            choices = [choice for entry in option["options"] for choice in entry.get("options", [entry])]
            return {
                "source": "config_option", "config_id": option["id"], "current": option["currentValue"],
                "models": [{"id": c["value"], "name": c["name"]} for c in choices],
            }
    return {"source": "host", "current": None, "models": []}


async def turn(proc, args):
    granted = set()
    await request(proc, 1, "initialize", {
        "protocolVersion": 1, "clientCapabilities": {},
        "clientInfo": {"name": "qiao-acceptance", "version": "1"},
    }, granted)
    servers = [] if args.list_models else [{
        "name": SERVER, "command": str(args.qiao),
        "args": ["--db", str(args.db), "mcp", "--agent", "agy"], "env": [],
    }]
    session = await request(proc, 2, "session/new", {"cwd": str(args.project), "mcpServers": servers}, granted)
    if args.list_models or args.model is not None:
        catalog = model_catalog(session)
        if args.list_models:
            print(json.dumps(catalog, ensure_ascii=False))
            return
        if args.model not in {choice["id"] for choice in catalog["models"]}:
            raise ValueError("model is not offered by this AGY session; see --list-models")
        params = {"sessionId": session["sessionId"]}
        if catalog["source"] == "session_models":
            reply = await request(proc, 3, "session/set_model", {**params, "modelId": args.model}, granted)
            if not isinstance(reply, dict):
                raise RuntimeError("AGY did not acknowledge the model selection")
        else:
            reply = await request(proc, 3, "session/set_config_option", {
                **params, "configId": catalog["config_id"], "value": args.model,
            }, granted)
            if not isinstance(reply, dict) or not any(
                option["id"] == catalog["config_id"] and option.get("currentValue") == args.model
                for option in reply.get("configOptions", [])
            ):
                raise RuntimeError("AGY did not confirm the requested model option")
    await request(proc, 4, "session/prompt", {
        "sessionId": session["sessionId"], "prompt": [{"type": "text", "text":
            f"Handle one assigned Qiao task (expected id {args.task}). Use only the {SERVER} "
            "MCP tools. Call claim_task once and follow its instruction. For a dispatch planner, "
            "you can use preview_plan if available to check a proposed result before publishing. "
            "Submit the result string using complete_task with the returned id and receipt. Stop after this task."
        }],
    }, granted)
    if not {CLAIM, COMPLETE}.issubset(granted):
        raise RuntimeError("AGY did not request both claim_task and complete_task")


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
    view = json.loads(subprocess.check_output([args.qiao, "--db", args.db, "readiness"], timeout=10))
    return next((task["id"] for task in view["tasks"] if task["agent"] == "agy" and task["next_for_role"]), None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("agy", "qiao", "db", "project", "gemini-dir"):
        parser.add_argument("--" + name, type=lambda p: Path(p).expanduser().resolve(strict=True),
                            required=name not in ("qiao", "db"))
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--task", type=int)
    mode.add_argument("--list-models", action="store_true")
    parser.add_argument("--model", help="exact model ID advertised by the AGY session")
    parser.add_argument("--timeout", type=int, default=120, help="overall ACP deadline in seconds")
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("timeout must be positive")
    if args.list_models and args.model is not None:
        parser.error("use --model together with --task")
    if not args.list_models and (args.db is None or args.qiao is None):
        parser.error("--task requires --db and --qiao")
    if not args.list_models and next_ready_task(args) != args.task:
        parser.error("select the next ready AGY task in this dedicated run")
    asyncio.run(run(args))
    if args.list_models:
        return
    if state(args) != "completed":
        raise RuntimeError("the selected AGY task was not completed; inspect qiao status")
    print(f"AGY completed task {args.task}")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.SubprocessError, RuntimeError, asyncio.TimeoutError) as exc:
        sys.exit(str(exc) or "ACP timeout")

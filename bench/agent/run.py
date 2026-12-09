#!/usr/bin/env python3
"""Real-agent benchmark for Forge Zero.

A Claude model gets one ForgeLang task at a time and only the
`forge_eval` tool of a fresh `forge serve` process (the same tool, the
same description, the same instructions an MCP client would see). It
writes and tests the function until it is satisfied; the harness then
grades the function it left defined in the session against hidden test
cases, and records where the agent stumbled: compile errors, runtime
errors, failing cases, and whether Forge could compile the result.

    python bench/agent/run.py --check            # no API calls: validate tasks
    python bench/agent/run.py                    # all tasks, default model
    python bench/agent/run.py --tasks clamp,roman --effort high

Needs `pip install -r bench/agent/requirements.txt` and Anthropic
credentials (`ant auth login`, or ANTHROPIC_API_KEY) for real runs.
Results go to bench/agent/results/<run-id>/ (report.md, results.json,
one transcript per task).
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent

# $ per million tokens: input, output, cache read, cache write (5 min),
# by model family (matched against the model id). Check current prices
# before trusting the report's cost column; unknown models show no cost.
PRICES = {
    "opus": (4.00, 20.00, 0.20, 5.00),
    "sonnet": (2.00, 10.00, 0.10, 2.50),
    "haiku": (0.10, 0.50, 0.01, 0.125),
}

SYSTEM = """You have access to Forge Zero through the forge_eval tool.

{instructions}"""

TASK = """Write a ForgeLang function with this signature:

    {signature}

{prompt}

Example: {examples}

Define it with forge_eval and test it until you are confident it is correct; it will then be graded on hidden test cases, including edge cases. You may define helper functions. When you are done, reply with a one-line final message."""


# --------------------------------------------------------------- forge serve


class Forge:
    """A `forge serve` process spoken to over stdio JSON-RPC (MCP)."""

    def __init__(self, binary: str, workdir: Path):
        self.proc = subprocess.Popen(
            [binary, "serve"],
            cwd=workdir,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.next_id = 0
        init = self.rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}})
        self.instructions = init.get("instructions", "")
        self.tools = {t["name"]: t for t in self.rpc("tools/list")["tools"]}

    def rpc(self, method: str, params: dict | None = None) -> dict:
        self.next_id += 1
        msg = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params or {}}
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError(f"forge serve exited (code {self.proc.poll()})")
        resp = json.loads(line)
        if "error" in resp:
            raise RuntimeError(f"forge serve: {resp['error']}")
        return resp["result"]

    def call(self, tool: str, args: dict) -> tuple[str, bool]:
        r = self.rpc("tools/call", {"name": tool, "arguments": args})
        text = "".join(c.get("text", "") for c in r.get("content", []))
        return text, bool(r.get("isError"))

    def eval(self, args: dict) -> dict:
        text, _ = self.call("forge_eval", args)
        return json.loads(text)

    def close(self):
        try:
            self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


def find_forge(arg: str | None) -> str:
    for c in [arg, str(REPO / "target/release/forge"), shutil.which("forge")]:
        if c and Path(c).exists():
            return str(Path(c).resolve())
    sys.exit("forge binary not found: build it (cargo build --release) or pass --forge")


def fn_name(task: dict) -> str:
    return task["signature"].split("(")[0].strip()


def grade(forge: Forge, task: dict) -> dict:
    """Run the hidden cases on what the agent left defined, then try to compile it."""
    out = forge.eval({"function": fn_name(task), "cases": task["hidden"], "optimize": "never"})
    if out.get("stage"):
        return {"solved": False, "passed": 0, "total": len(task["hidden"]),
                "error": out.get("message"), "failures": []}
    failures = [
        {k: r.get(k) for k in ("args", "expect", "result", "error") if k in r}
        for r in out["results"] if not r.get("passed")
    ]
    g = {"solved": out["ok"], "passed": out["summary"]["passed"], "total": len(task["hidden"]),
         "failures": failures}
    if out["ok"]:
        opt = forge.eval({"function": fn_name(task), "cases": task["hidden"], "optimize": "always"})
        o = opt.get("optimization") or {}
        g["optimization"] = {"status": o.get("status"), "reason": o.get("reason"),
                             "speedup": (o.get("benchmark") or {}).get("speedup")}
    return g


# ----------------------------------------------------------------- --check


def check_tasks(binary: str, tasks: list[dict]) -> int:
    """Every task must be solvable: its reference passes examples and hidden cases."""
    bad = 0
    for t in tasks:
        with tempfile.TemporaryDirectory() as wd:
            forge = Forge(binary, Path(wd))
            try:
                out = forge.eval({"source": "\n".join(t["reference"]),
                                  "function": fn_name(t),
                                  "cases": t["examples"] + t["hidden"], "optimize": "never"})
            finally:
                forge.close()
        ok = out.get("ok") is True
        bad += not ok
        print(f"{'ok  ' if ok else 'FAIL'} {t['id']}")
        if not ok:
            print(json.dumps(out, indent=1)[:2000])
    print(f"{len(tasks) - bad}/{len(tasks)} reference solutions pass")
    return 1 if bad else 0


# ------------------------------------------------------------------ the agent


def summarize_call(result: dict) -> dict:
    """What one forge_eval result says, for the friction report."""
    s = {"ok": result.get("ok"), "stage": result.get("stage")}
    if result.get("stage") == "compile":
        s["compile_errors"] = [e.get("message", "") for e in result.get("errors", [])]
    elif result.get("stage"):
        s["request_error"] = result.get("message")
    if "summary" in result:
        s["summary"] = result["summary"]
        s["runtime_errors"] = [r["error"]["kind"] for r in result.get("results", []) if "error" in r]
    if result.get("optimization"):
        s["optimization"] = result["optimization"].get("status")
    return s


def run_task(client, args, binary: str, task: dict, out_dir: Path) -> dict:
    wd = Path(tempfile.mkdtemp(prefix=f"forge-{task['id']}-"))
    forge = Forge(binary, wd)
    tool = forge.tools["forge_eval"]
    tools = [{"name": tool["name"], "description": tool["description"],
              "input_schema": tool["inputSchema"]}]
    examples = "; ".join(
        f"{fn_name(task)}({', '.join(json.dumps(a) for a in e['args'])}) == {json.dumps(e['expect'])}"
        for e in task["examples"])
    messages = [{"role": "user", "content": TASK.format(
        signature=task["signature"], prompt=task["prompt"], examples=examples)}]
    usage = collections.Counter()
    calls, transcript, served_by = [], [], set()
    stop, final_text, error = None, "", None
    t0 = time.time()
    try:
        for _ in range(args.max_requests):
            response = client.beta.messages.create(
                model=args.model,
                max_tokens=16000,
                system=SYSTEM.format(instructions=forge.instructions),
                tools=tools,
                messages=messages,
                output_config={"effort": args.effort},
                cache_control={"type": "ephemeral"},
                betas=["server-side-fallback-2026-07-01"],
                fallbacks="default",
            )
            served_by.add(response.model)
            u = response.usage
            usage["input"] += u.input_tokens
            usage["output"] += u.output_tokens
            usage["cache_read"] += u.cache_read_input_tokens or 0
            usage["cache_write"] += u.cache_creation_input_tokens or 0
            usage["requests"] += 1
            transcript.append({"role": "assistant", "stop_reason": response.stop_reason,
                               "content": [b.model_dump(mode="json") for b in response.content]})
            stop = response.stop_reason
            messages.append({"role": "assistant", "content": response.content})
            if stop == "pause_turn":
                continue
            if stop != "tool_use":
                final_text = "".join(b.text for b in response.content if b.type == "text")
                break
            results = []
            for block in response.content:
                if block.type != "tool_use":
                    continue
                if block.name != "forge_eval":
                    text, is_err = f"unknown tool {block.name}", True
                else:
                    text, is_err = forge.call("forge_eval", block.input)
                try:
                    parsed = json.loads(text)
                except json.JSONDecodeError:
                    parsed = {"raw": text}
                calls.append({"input": block.input, "is_error": is_err,
                              "summary": summarize_call(parsed) if not is_err else {"tool_error": text}})
                results.append({"type": "tool_result", "tool_use_id": block.id,
                                "content": text, "is_error": is_err})
            transcript.append({"role": "user", "content": results})
            messages.append({"role": "user", "content": results})
        else:
            stop = "max_requests"
        graded = grade(forge, task)
    except Exception as e:  # keep going with the next task; the report shows it
        error = f"{type(e).__name__}: {e}"
        graded = {"solved": False, "passed": 0, "total": len(task["hidden"]), "failures": []}
    finally:
        forge.close()
        shutil.rmtree(wd, ignore_errors=True)
    elapsed = time.time() - t0
    rec = {
        "id": task["id"], "tags": task["tags"], "grade": graded, "stop_reason": stop,
        "error": error, "final_text": final_text, "elapsed_s": round(elapsed, 1),
        "tool_calls": len(calls), "calls": calls, "usage": dict(usage),
        "served_by": sorted(served_by), "cost_usd": cost(args.model, usage),
    }
    (out_dir / "transcripts").mkdir(parents=True, exist_ok=True)
    (out_dir / "transcripts" / f"{task['id']}.json").write_text(
        json.dumps({"task": task, "record": rec, "transcript": transcript}, indent=1))
    return rec


def cost(model: str, usage) -> float | None:
    p = next((v for k, v in PRICES.items() if k in model), None)
    if not p:
        return None
    return round((usage["input"] * p[0] + usage["output"] * p[1]
                  + usage["cache_read"] * p[2] + usage["cache_write"] * p[3]) / 1e6, 4)


# --------------------------------------------------------------------- report


def normalize(msg: str) -> str:
    """Group compile errors by shape: names and literals become `_`."""
    msg = re.sub(r"`[^`]*`", "`_`", msg)
    return re.sub(r"\d+", "N", msg)


def report(args, recs: list[dict]) -> str:
    n = len(recs)
    solved = sum(r["grade"]["solved"] for r in recs)
    calls = sum(r["tool_calls"] for r in recs)
    first_ok = sum(1 for r in recs if r["calls"] and r["calls"][0]["summary"].get("stage") is None
                   and not r["calls"][0]["is_error"])
    compile_err = collections.Counter()
    runtime = collections.Counter()
    tool_errors = collections.Counter()
    for r in recs:
        for c in r["calls"]:
            s = c["summary"]
            for m in s.get("compile_errors", []):
                compile_err[normalize(m)] += 1
            for k in s.get("runtime_errors", []):
                runtime[k] += 1
            if "tool_error" in s:
                tool_errors[s["tool_error"][:120]] += 1
            if s.get("request_error"):
                tool_errors[normalize(s["request_error"])] += 1
    total_cost = sum(r["cost_usd"] or 0 for r in recs)
    u = collections.Counter()
    for r in recs:
        u.update(r["usage"])
    lines = [
        f"# Forge Zero agent benchmark — {args.model}, effort {args.effort}",
        "",
        f"Run {args.run_id}. Forge `{args.forge_version}`.",
        "",
        f"- **Solved: {solved}/{n}** (all hidden cases pass)",
        f"- First forge_eval call compiled: {first_ok}/{n}",
        f"- forge_eval calls: {calls} ({calls / max(n, 1):.1f} per task); model requests: {u['requests']}",
        f"- Tokens: {u['input']:,} input, {u['cache_read']:,} cache read, {u['cache_write']:,} cache write, {u['output']:,} output"
        + (f"; cost ${total_cost:.2f}" if total_cost else ""),
        "",
        "| task | solved | hidden | calls | compile errs | wrong-answer calls | runtime errs | compiled? | stop | time |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for r in recs:
        g = r["grade"]
        ce = sum(len(c["summary"].get("compile_errors", [])) for c in r["calls"])
        re_ = sum(len(c["summary"].get("runtime_errors", [])) for c in r["calls"])
        wrong = sum(1 for c in r["calls"] if (c["summary"].get("summary") or {}).get("failed"))
        opt = (g.get("optimization") or {}).get("status") or "-"
        lines.append(
            f"| {r['id']} | {'yes' if g['solved'] else '**no**'} | {g['passed']}/{g['total']} | {r['tool_calls']} "
            f"| {ce} | {wrong} | {re_} | {opt} | {r['stop_reason']} | {r['elapsed_s']}s |")
    lines += ["", "## Compile errors the agent hit (most common first)", ""]
    lines += [f"- {k}: {v}" for k, v in compile_err.most_common()] or ["- none"]
    lines += ["", "## Runtime error kinds", ""]
    lines += [f"- {k}: {v}" for k, v in runtime.most_common()] or ["- none"]
    if tool_errors:
        lines += ["", "## Tool and request errors", ""]
        lines += [f"- {k}: {v}" for k, v in tool_errors.most_common()]
    unsolved = [r for r in recs if not r["grade"]["solved"]]
    if unsolved:
        lines += ["", "## Unsolved", ""]
        for r in unsolved:
            g = r["grade"]
            why = r["error"] or g.get("error") or json.dumps(g["failures"][:2])
            lines.append(f"- **{r['id']}** ({r['stop_reason']}): {why[:400]}")
    not_compiled = [r for r in recs if r["grade"]["solved"]
                    and (r["grade"].get("optimization") or {}).get("status") != "swapped"]
    if not_compiled:
        lines += ["", "## Solved but not compiled", ""]
        for r in not_compiled:
            o = r["grade"]["optimization"]
            lines.append(f"- **{r['id']}**: {o['status']}: {(o.get('reason') or '')[:300]}")
    return "\n".join(lines) + "\n"


# ----------------------------------------------------------------------- main


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--check", action="store_true", help="validate tasks with their reference solutions (no API calls)")
    ap.add_argument("--forge", help="forge binary (default: target/release/forge, then PATH)")
    ap.add_argument("--model", help="model id to benchmark (required unless --check)")
    ap.add_argument("--effort", default="medium", choices=["low", "medium", "high", "xhigh", "max"])
    ap.add_argument("--tasks", help="comma-separated task ids (default: all)")
    ap.add_argument("--max-requests", type=int, default=20, help="model requests per task")
    ap.add_argument("--out", default=str(HERE / "results"))
    args = ap.parse_args()

    tasks = json.loads((HERE / "tasks.json").read_text())["tasks"]
    if args.tasks:
        want = set(args.tasks.split(","))
        unknown = want - {t["id"] for t in tasks}
        if unknown:
            sys.exit(f"unknown task ids: {', '.join(sorted(unknown))}")
        tasks = [t for t in tasks if t["id"] in want]
    binary = find_forge(args.forge)
    args.forge_version = subprocess.run([binary, "--version"], capture_output=True, text=True).stdout.strip()

    if args.check:
        sys.exit(check_tasks(binary, tasks))
    if not args.model:
        ap.error("--model is required for a real run (e.g. --model <model-id>)")

    import anthropic  # only needed for real runs

    client = anthropic.Anthropic()
    args.run_id = dt.datetime.now().strftime("%Y%m%d-%H%M%S") + f"-{args.model}-{args.effort}"
    out_dir = Path(args.out) / args.run_id
    out_dir.mkdir(parents=True, exist_ok=True)
    print(f"{len(tasks)} tasks, {args.model} (effort {args.effort}), {args.forge_version} -> {out_dir}")
    recs = []
    for t in tasks:
        rec = run_task(client, args, binary, t, out_dir)
        recs.append(rec)
        g = rec["grade"]
        print(f"  {t['id']:15} {'solved' if g['solved'] else 'FAILED':7} {g['passed']}/{g['total']} hidden, "
              f"{rec['tool_calls']} calls, {rec['elapsed_s']}s"
              + (f", ${rec['cost_usd']:.3f}" if rec["cost_usd"] is not None else "")
              + (f"  [{rec['error']}]" if rec["error"] else ""), flush=True)
        (out_dir / "results.json").write_text(json.dumps(recs, indent=1))
    text = report(args, recs)
    (out_dir / "report.md").write_text(text)
    print()
    print(text)


if __name__ == "__main__":
    main()

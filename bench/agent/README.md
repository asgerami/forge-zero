# Agent benchmark

Does Forge Zero work for a real agent? This harness gives a Claude
model one ForgeLang task at a time and nothing but the `forge_eval`
tool of a fresh `forge serve` process: the same tool description and
server instructions any MCP client sees. The model writes and tests
the function until it is satisfied. The harness then grades the
function it left defined against hidden test cases, tries to compile
it, and records every stumble: compile errors, wrong answers, runtime
errors.

The point is the friction report, not the score: the most common
compile errors and failures are the list of what to fix in Forge next.

## Tasks

`tasks.json` has 24 tasks (strings, arrays, nested arrays, math,
parsing, helper functions). Each has a prompt with one example,
hidden cases with edge cases, and a reference solution proving the
task can be done in ForgeLang. `cargo test` checks every reference
against its cases; so does:

```bash
python3 bench/agent/run.py --check
```

## Running

```bash
cargo build --release
python3 -m venv .venv && .venv/bin/pip install -r bench/agent/requirements.txt
ant auth login   # or set ANTHROPIC_API_KEY
.venv/bin/python bench/agent/run.py --model <model-id>                         # all tasks
.venv/bin/python bench/agent/run.py --model <model-id> --tasks roman,balanced  # some
.venv/bin/python bench/agent/run.py --model <model-id> --effort high
```

`--model` takes any Claude model id. Defaults: effort `medium`, at most 20 model
requests per task, prompt caching on, and server-side refusal
fallbacks on (a declined request is retried on a fallback model; the
report lists which model served each task). A full run is roughly
100 model requests.

Output in `bench/agent/results/<run-id>/`: `report.md` (scoreboard
and friction lists), `results.json` (per-task records), and
`transcripts/<task>.json` (every request and tool result).

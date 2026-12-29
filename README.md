# Hive SDK Rust

*Español: [README.es.md](README.es.md)*

<!-- release:start -->
**Published:** npm `@johpaz/hive-sdk-rust` 0.1.5 · PyPI `johpaz-hive-sdk-rust` 0.1.5 · crates `hive-agent-core` 0.1.6 and `hive-gateway-rust` 0.1.10 · [Releases](https://github.com/johpaz/hiveSDK-Rust/releases/tag/v0.1.5)
<!-- release:end -->

An agent engine in Rust with JavaScript/TypeScript and Python APIs. It is independent of the existing Bun SDK and does not modify `../../hive` or `../../hive-sdk`.

**Status: a new SDK built from scratch, with a first working implementation; still in preview.** It starts from new foundations and its own APIs. The engine does not depend on Bun, Node or Python. The bindings run custom tools and providers in the application's own language.

## What works today

- [Embedded secrets](docs/embedded-secrets.md): a per-tenant vault with authenticated encryption, CAS and atomic rotation; explicit host keys and reveal kept separate from metadata.
- [Native tools](docs/native-tools.md): files under a root, allow-listed commands with timeout/cancellation, and optional web GET/search, with Rust executors for Node/Python.

- [Durable queue and Rust executor pool](docs/durable-queue.md), optional: priority/FIFO per lane, idempotency, leases and fencing, safe retries, cooperative cancellation and atomic claims with a root budget. Node/Python callbacks and exchange with recovery after an abrupt exit.
- [Durable delegation to specialists](docs/durable-delegation.md): atomic groups, stable sessions, a single synthesis and acceptance tests tied to the result, with Node/Python APIs.
- [Gateway with durable delegation](docs/gateway-durable-delegation.md): parallel text queries, a persistent shared objective and one coordinator continuation with explicit failures/certainty.
- [How the gateway's agents work](docs/gateway-agents.md): the coordinator starts each turn with a few basic tools and finds the rest in HiveDB (`search_knowledge`); specialists keep a fixed list of tools and take over only when the coordinator gets stuck or the person asks for them.
- [Embedded scheduler](docs/native-scheduler.md): native dates, intervals and cron, atomic publishing onto the queue, limits and optional polling in Rust/Node/Python.
- [Functional parity expansion with TS](docs/parity.md), referenced by hashes and excluding project management. Still incomplete; the matrix separates partial and pending capabilities.
- [Embedded catalog services](docs/embedded-services.md): CRUD for ten entity types, optimistic revisions, per-tenant scopes, BM25 search and YAML skill import. Eight native memory/discovery tools, available in npm and Python.
- [Obscura browser](docs/obscura.md): the SDK's browser is Obscura (no Chromium or Playwright), 31 `obscura_*` tools; tested against a fake MCP server, real binary pending.
- [Optional CDP client](docs/native-browser.md): a Rust client to attach to an existing page, navigate, interact, extract text and capture images; no Node/Bun driver. It is a low-level client for a page the host already controls; the tools' browser is Obscura.
- MCP resources/list, resources/read, prompts/list and prompts/get, including on servers without tools; explicit exposure in npm and Python.
- A Rust state machine for conversation → model → tools → response.
- Rust handles for in-memory agents and durable sessions, without full snapshots on every loop transition. Durable checkpoints use workers that wait on cancel. [Memory](docs/engine-handles.md) and [durable sessions](docs/durable-handles.md), with local measurements.
- `open` factories and public async alternatives to load, inspect, reconcile and close without using the synchronous native storage entry points. [API and remaining scope](docs/async-storage.md).
- Internal async durable control of objectives, delegation, summaries, verifications and triggers; scopes protected during claims/finalization and watchers that make no inferences while waiting. [Contract and concurrency measurement](docs/objective-runtime.md).
- Async Rust HTTP transport for Chat Completions, with a reusable client, timeout, byte limit and cancellation of the active request.
- A native Anthropic Messages adapter for text and client tools, JSON/SSE and cache-usage normalization, with the same transport and budgets.
- Native Gemini GenerateContent with JSON/SSE, tools, durable signatures and normalized cache/thought usage.
- Synchronous/asynchronous tools and custom providers from npm and Python.
- In-memory or HiveDB-persisted history, observable events, explicit close and rejection of concurrent runs on the same agent.
- Sessions identified by tenant, agent and conversation; version control and explicit recovery of interrupted runs.
- Checkpoints after every response and tool result; explicit resume that keeps the budget and the turn's identity.
- A tool ledger with execution IDs and results; uncertain operations require reconciliation before continuing.
- Call limits, repeated-result detection and an optional budget of reported tokens.
- A structured result that distinguishes a finished response from a stopped run.
- Optional final JSON output through a shared schema, native adapters and Rust validation, with no repair calls.
- JSON Schema validation in Rust when tools are registered and before their callbacks, with structured feedback to correct invalid arguments.
- Real streaming of text, tool fragments and usage through npm/Python async iterators, including `resumeStream` / `resume_stream`.
- Output reservation before calling the provider and an absolute turn deadline, both preserved on resume.
- Input bounded in JSON bytes; optional selection of whole old turns without deleting history or making summary calls.
- A local BPE budget with explicit encoding and margin; the estimate is reported separately from real consumption.
- A Rust MCP client for stdio and Streamable HTTP, a validated catalog and uncertain operations without automatic retries.
- Explicit in-process delegation through `Objective`: shared budget, with depth and cancellation inherited. It also supports a durable root budget in HiveDB, coordinated with each session's checkpoints.
- Explicit verifiers with callbacks, a durable cache and reconciliation. LLM review requires opt-in and consumes the same budget; there is no automatic review at the end.

**Pending:** additional provider capabilities, quality/cost evaluation with remote models, and multi-platform binary distribution. Local search, budgeted explicit summaries, context plans, JSON profiles, accumulated input and a combined window are available. There is a reproducible fixture evaluation that uses no paid models. Triggers are disabled by default. HTTP cancellation is implemented; application callbacks require cooperation and synchronous threads are not forcibly interrupted. `onEvent` remains a lifecycle hook; read deltas with `stream`.

## Build and test locally

### Gateway for Hive Desktop Rune

`cargo build -p hive-gateway-rust` produces the local server for the neighbouring Rune client.
It uses the existing HiveDB configuration and the SDK's native transports; it needs neither Bun nor Node.
The integration covers chat, streaming, narrations, cancellation, sessions, the live 3D office and
delegation to the HiveDB specialists, who have their own tools (files, web, browser, Office); see
[how the gateway's agents work](docs/gateway-agents.md). See also
[`../hive-desktop-rune/README.md`](../hive-desktop-rune/README.md) to prepare an isolated copy and open the app.
`cargo test -p hive-gateway-rust` checks the HTTP/WebSocket contract against a deterministic local provider.
The login dependencies of this first delivery are prepared for Linux (`libcrypt` / `libargon2`).

The HiveAgents provider uses the native adapter `kind: "hiveagents"`: it prepares the GGUF
through `/api/status` and `/api/load`, takes its context from HiveDB and infers with `model: "local"`.
It keeps the configured GGUF in the checkpoints and does not repeat failed inferences. See
[delegation diagnosis and validation](docs/hiveagents-delegation-fix.md).

### SDK and bindings

Requires Rust >=1.100, Node >=24 and Python >=3.10. These are development requirements: the final packages ship precompiled binaries for the consumer.

From this folder:

```bash
python3 scripts/build-dev.py
cargo test --locked
node --test packages/npm/test/*.test.mjs
PYTHONPATH=packages/python/python python3 -m unittest discover -s packages/python/tests -v
PYTHONPATH=packages/python/python python3 tests/session-parity.py
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The tests use deterministic providers and local HTTP servers, with no real API keys and no model spend.

## JavaScript / TypeScript

```javascript
import { Agent, OpenAICompatible } from '@johpaz/hive-sdk-rust';

const agent = new Agent({
  model: process.env.HIVE_MODEL,
  provider: new OpenAICompatible({ apiKey: process.env.OPENAI_API_KEY }),
  tools: [{
    name: 'add',
    description: 'Add two numbers',
    parameters: {
      type: 'object',
      properties: { a: { type: 'number' }, b: { type: 'number' } },
      required: ['a', 'b'],
    },
    execute: async ({ a, b }) => a + b,
  }],
});

const result = await agent.run('Add 2 and 3 using the tool');
console.log(result.status, result.content, result.stop_reason, result.stats);
agent.close();
```

Install it with `npm install @johpaz/hive-sdk-rust`. The package ships prebuilt native binaries for six platforms as optional dependencies; Node >=24 is required. When working from a checkout, import from `./packages/npm/index.mjs` after `python3 scripts/build-dev.py`.

## Python

Install it with `pip install johpaz-hive-sdk-rust`; it is imported as `hive_sdk`. From a checkout, after the local build, use `PYTHONPATH=packages/python/python`:

```python
import asyncio
import os
from hive_sdk import Agent, OpenAICompatible, Tool

async def main():
    agent = Agent(
        model=os.environ['HIVE_MODEL'],
        provider=OpenAICompatible(api_key=os.environ['OPENAI_API_KEY']),
        tools=[Tool(
            name='add',
            description='Add two numbers',
            parameters={'type': 'object', 'properties': {
                'a': {'type': 'number'}, 'b': {'type': 'number'}},
                'required': ['a', 'b']},
            execute=lambda args: args['a'] + args['b'],
        )],
    )
    result = await agent.run('Add 2 and 3 using the tool')
    print(result)
    agent.close()

asyncio.run(main())
```

The project includes a Maturin configuration; the published wheels are abi3 and cover six platforms.

## Rust

Add `hive-agent-core` to your `Cargo.toml`. The engine says what comes next (`Action`), your program does it and reports back. Two complete examples, run from a checkout:

```bash
export HIVE_BASE_URL=https://api.openai.com/v1 HIVE_MODEL=... HIVE_API_KEY=...
cargo run -p hive-agent-core --example agent -- "Add 2 and 3 using the tool"
cargo run -p hive-agent-core --example durable_agent -- ./data "My name is Ana"
```

The [Rust guide](docs/getting-started-rust.md) (in Spanish) explains them step by step: your own tools, conversations kept in HiveDB, what to do after an interruption, limits and specialists.

## Streaming and cancellation

```javascript
const controller = new AbortController();
for await (const event of agent.stream('Explain the result', { signal: controller.signal })) {
  if (event.type === 'text_delta') process.stdout.write(event.text);
  if (event.type === 'result') console.log(event.result);
}
// From another event: controller.abort() or agent.cancel().
```

```python
cancel_event = asyncio.Event()
async for event in agent.stream('Explain the result', cancel_event=cancel_event):
    if event['type'] == 'text_delta':
        print(event['text'], end='', flush=True)
    if event['type'] == 'result':
        print(event['result'])
# From another task: cancel_event.set() or agent.cancel().
```

The final result arrives in `result`; deltas are partial and do not confirm the turn. Tools wait for assembled arguments, a finished response and validation. An error or cancellation leaves the persistent operation uncertain if no complete response has been saved yet, and the provider is not retried.

When you abandon an iterator, close it: JavaScript does so on leaving `for await`; in Python use `contextlib.aclosing` or `await events.aclose()`. `resumeStream()` / `resume_stream()` continue a clean checkpoint and keep the counters. See [contract and limits](docs/streaming.md).

## Durable sessions with HiveDB

HiveDB is an embedded Rust storage library. Here it is linked straight into the engine: there is no database process, no HiveDB npm package and no extra Python install. The dependency comes from crates.io (HiveDB 0.7.3); consumers of the published packages need nothing extra.

```javascript
import { Agent, SessionStore } from '@johpaz/hive-sdk-rust';
const store = new SessionStore({ path: './data/hive-sdk', tenantId: 'company-1' });
const agent = new Agent({
  model: 'my-model', store, agentId: 'assistant', sessionId: 'conversation-1',
  provider: { complete: async () => ({ content: 'Hello' }) },
});
await agent.run('Hello');
agent.close();
store.close();
// Reopening the same path/tenant/agent/session with the same configuration
// recovers the history. Callbacks must be registered again.
```

In Python: `store = SessionStore('./data/hive-sdk', tenant_id='company-1')` and `Agent(..., store=store, agent_id='assistant', session_id='conversation-1')`.

Share one store instance between agents. Use `store.forTenant('other-company')` / `store.for_tenant('other-company')` for another scope over the same handle; close every scope to release the database. A second independent handle on the same directory may fail because of the engine's lock.

The model, system prompt, tools and policy configuration must match when reopening; credentials and callbacks are supplied again. Changing the configuration requires another session; in Rust, `SessionStore::reconfigure_to` keeps the conversation and moves it to the new one. IDs separate records; authorizing access to each tenant is the application's job.

Each run saves the prompt before starting and commits every engine transition to HiveDB. An operation is marked before it is dispatched; its result and the new checkpoint are saved in one transaction. The visible conversation history is committed when the turn ends.

To continue from a clean checkpoint, rebuild the agent with the same configuration and `resume: true` in npm / `resume=True` in Python, and call `await agent.resume()` in both. No further prompt is sent and no counters are reset. A normal load still returns `SESSION_INTERRUPTED` for inconclusive runs.

If the model or a tool started without a saved result, resuming fails with `SESSION_OPERATION_UNCERTAIN`. Use `store.inspect` to learn about the operation and, after verifying its external result, `resolveTool` / `resolve_tool` or `resolveModel` / `resolve_model`. It is never re-executed automatically. See [recovery examples](docs/checkpoints.md).

To discard the whole turn, `store.recover(...)` keeps its ledger as abandoned and restores the previous conversation. Stop the original executor first and review its external effects. Use a new folder for this SDK; do not share the previous SDK's production database.

## Execution policy

By default: eight model calls and sixteen tool attempts per run, counting executions and argument rejections; two identical results from the same tool with the same arguments stop the run. A final response ends immediately, with no extra review calls.

For deliberate polling, mark the tool with `allowRepeatedResults: true` in npm or `allow_repeated_results=True` in Python. You can also disable the global detector with `max_identical_tool_results: null` / `None`; the other limits stay active.

Schemas are compiled when the tool is registered. Without `$schema`, Draft 2020-12 is used; recognized declared drafts are honoured. Known formats are checked; unknown ones remain annotations. References must be included in the schema: external files and URLs are not resolved. No defaults are inserted and no types are converted.

An invalid call emits `tool_rejected` and returns `INVALID_TOOL_ARGUMENTS` to the model, without running the callback. `stats.tool_rejections` counts these rejections and `stats.tool_calls` the real executions. Both consume the `max_tool_calls` limit. Repeated rejections keep their detector even on polling-enabled tools; disabling the detector globally is still possible. See [tool validation](docs/tool-validation.md).

`policy.max_total_tokens` is optional. It accumulates reported input+output and stops on reaching the threshold; if the provider omits usage, it returns `usage_unavailable`. **It does not guarantee a billed maximum:** input is not counted exactly before inferring. The new up-front reservation applies to output and relies on the provider respecting its limit and reporting usage correctly.

To control output before inferring and total time:

```javascript
const policy = {
  max_output_tokens: 2048,       // maximum requested per call
  max_total_output_tokens: 8192, // aggregate output of the turn
  max_run_ms: 60_000,            // includes pauses and resumes
};
```

Python uses the same dict. These limits are opt-in; null/None keeps the previous behaviour. The engine reserves the lesser of the per-call cap and the remaining output, sends it to the provider and reconciles with real usage. An uncertain call keeps its reservation. The deadline is not reset on resume. See [budgets and deadline](docs/budgets.md).

Tool errors return to the model as error results. A provider or hook error aborts without committing the turn's history; it is not retried automatically. The external effects of an already executed tool are not undone. A policy stop keeps the diagnosis and leaves the agent terminal: use a new session for another explicit run. Persistence keeps this stop on reopening; it does not reset the budget automatically.

To bound input, set `policy.max_context_bytes: 65536`. `context_overflow: 'stop'` returns `context_limit` without inferring; `'drop_oldest_turns'` omits whole old turns from the request while keeping the system prompt, the active turn and the history. `request.context` reports JSON bytes and omitted messages. This measure is not equivalent to model tokens.

To require final JSON, set `policy.structured_output: {name, schema}`. The schema counts towards the context and is validated in Rust; an invalid response stops with `invalid_structured_output`, keeps its text/usage and does not trigger a repair call. Available on custom providers and the OpenAI, Anthropic and Gemini adapters, subject to model compatibility. See [examples and contract](docs/structured-output.md).

`policy.input_token_budget: { encoding: 'cl100k_base', max_tokens: 8192, overhead_tokens: 256 }` is also supported. Local BPE is counted over the neutral JSON, with no network, and `request.context.token_estimate` is exposed. The application chooses the encoding and margin for its integration; they are not guessed from aliases. This count does not reproduce the vendor's template and does not replace its real reported usage.

## Documentation

- [Plan and progress](PLAN.md)
- [Delivery status as of 10 November 2026](docs/progress-2026-11-10.md)
- [How to validate the SDK with the local project](docs/local-project-validation.md)
- [Contract and behaviour specification](SPEC.md)
- [Decisions on the agent loop and the paper](docs/agent-loop.md)
- [Initial validation and limits of the tests](docs/validation.md)
- [Checkpoints and operation reconciliation](docs/checkpoints.md)
- [JSON Schema and argument correction](docs/tool-validation.md)
- [Streaming, deadlines and cancellation](docs/streaming.md)
- [Output reservations and global deadline](docs/budgets.md)
- [Bounded context without summary calls](docs/context.md)
- [Local input-token budget](docs/tokens.md)
- [Native Anthropic Messages](docs/anthropic.md)
- [Gemini and durable signatures](docs/gemini.md)
- [MCP tools, transports and reconciliation](docs/mcp.md)
- [Objectives and delegation with a shared budget](docs/objectives.md)
- [How the gateway's agents work: tools per turn and specialists](docs/gateway-agents.md)
- [The person's own browser](docs/user-browser.md)
- [Computer use: screen, pointer and keyboard](docs/computer-use.md)
- [Explicit verifiers and review cost](docs/verification.md)
- [Optional triggers, callbacks and watchers](docs/triggers.md)
- [Sources, local search and context plans with supplied summaries](docs/memory.md)
- [Explicit summary generation and auxiliary cost](docs/summary.md)
- [Native packages, wheels and the distribution matrix](docs/distribution.md)

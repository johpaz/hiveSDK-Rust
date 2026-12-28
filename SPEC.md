# Initial specification — 0.1.0 development

November 15 expansion: [embedded services](docs/embedded-services.md), [optional CDP browser](docs/native-browser.md) and the [parity matrix with TS](docs/parity.md). The new scope includes capabilities of the previous harness, with its own APIs and without project management or data migration. The matrix identifies the capabilities that are not yet implemented or verified.

## Architecture

`hive-agent-core` contains the engine and the HTTP transport. `hive-agent-napi` and `hive-agent-python` convert inputs/outputs and free the host thread during HTTP. The wrappers dispatch the engine's actions and run callbacks; they do not decide budgets, tool order or termination.

The state machine is serializable. In-memory agents use an owning Rust handle: it keeps the committed state and a working state cloned when the turn starts; transitions exchange commands and actions without sending full snapshots to the host. Committing a terminal action publishes the state; errors, cancellation or closing the iterator discard the work. The durable path uses a Rust handle that keeps the revision and the checkpoint; its loop transitions run I/O in workers without transporting full snapshots. Open factories and public async alternatives are offered; the internal durable control of Objective/Trigger also uses workers. The explicit synchronous compatibility methods may block. The internal bridges are not a public session format, do not validate external snapshots and must not be exposed as an endpoint or accept third-party state. See [scope and measurement](docs/engine-handles.md).

## Current public contracts

- `Agent`: model, optional system prompt, tools, optional provider, maximum calls, policy and event hook. An agent keeps one in-memory conversation.
- `Tool`: unique name, description, object JSON Schema, callback and an opt-out of the repeated-results detector for executed results. Inputs and results must be JSON values. Schemas are compiled at registration; arguments are validated before every execution, including a tool left pending when resuming an earlier checkpoint.
- `Provider.complete(request)`: receives model, messages and tools; returns content/calls and optional usage. It may be synchronous or asynchronous. `Provider.stream` is optional and returns an iterator of deltas/usage terminated by a single `reply` event. A stream-only provider is supported; `run` consumes it internally. Without a stream method, the agent's iterator delivers lifecycle and result, without fabricating tokens.
- `OpenAICompatible`: a reusable async Rust client per adapter, configured and validated at construction. `baseUrl`/`base_url`, optional API key, request timeout (60 s) and `maxResponseBytes`/`max_response_bytes` (16 MiB). It supports Chat Completions JSON and SSE; no redirects and no automatic retries.
- `Anthropic`: the native Messages API for text and client tools, JSON/SSE, with a shared transport. API version 2026-10-21 by default, configurable; output default of 4096 when the neutral request carries no cap. It uses Bearer and anthropic-version. It converts system/blocks/tools and groups results. Reported input adds ordinary input and cache; accumulated SSE usage is only confirmed with the reply. Credentials are not serialized. See [contract and scope](docs/anthropic.md).
- `run(prompt)`: returns `{status, content, stop_reason, stats}`. `status` is `completed` or `stopped`. A stop is not presented as success of the objective.
- `Gemini`: Developer API GenerateContent, JSON/SSE, complete text and functionCall. Base URL v1beta, key in x-goog-api-key and model in the path. The neutral cap maps to maxOutputTokens. Input includes the prompt and the tool-use prompt; output includes candidates and thoughts. Cache already included in the prompt is not added again. See [scope](docs/gemini.md).
- `resume()`: available for an agent built with `resume: true` / `resume=True` and a store. It continues the same turn from the checkpoint, with no new prompt and no budget reset.
- `stream(prompt)` and `resumeStream()` / `resume_stream()`: async iterators of actions, `text_delta`, `tool_call_delta`, `usage` and a final `result` event. The provider `reply` event is consumed by the engine and is not published as the agent's result. Consume to the end or close the iterator explicitly.
- `cancel()`: requests cancellation of the active turn and returns a bool; it does not mean every host function has already finished. npm also accepts `{signal}` in run/resume/stream; Python accepts `cancel_event`. HTTP is aborted; other callbacks need cooperation or to be waited on until they finish.
- `stats`: model calls, executed tools, `tool_rejections`, reported tokens, unmetered calls and `reserved_output_tokens`. The new fields default to zero in earlier snapshots. The reservation is not equivalent to confirmed spend. Monetary costs are not estimated.
- `messages`: a copy of the committed history. The adapter's credentials are not stored as engine configuration; messages remain application content.
- `SessionStore`: a HiveDB directory and a default tenant `default`. Optional on `Agent`; if used, agent ID and session ID are mandatory. `forTenant` / `for_tenant` shares the database. `inspect` queries operations/checkpoints; `resolveTool` and `resolveModel` (snake_case in Python) supply reconciled results with the revision and operation ID. `recover` explicitly abandons a turn. `close` releases the handle.
- Tool context: IDs `run_id`, `execution_id`, `tool_call_id`; durable IDs with a store, and without one run/execution are null. npm adds a non-enumerable `context.signal`. Python enables the second argument with `with_context=True`: `ToolContext` keeps the IDs as a serializable dict and adds the non-persisted attribute `context.cancel_event`.
- `onEvent` / `on_event`: receives the actions `model`, `tool`, `tool_rejected`, `complete`, `stopped`. It is observation before dispatch, with backpressure; it does not run another model by default. A failing hook aborts the turn.
- `close()`: prevents new calls; rejects closing during an active run. It does not cancel tasks in progress.

The internal JSON contracts use snake_case in both languages. The public npm options use camelCase, except the `policy` object, whose shared schema uses snake_case. Python uses snake_case. The wrappers are responsible for translating tool metadata for the engine.

`policy.structured_output: {name, schema}` configures final JSON output. The engine validates the schema offline and the final response without tools; invalid text stops with `invalid_structured_output`, keeping the message and known usage, with no repair call. A valid response keeps the original text. The adapters send the schema without rewriting it and the input budgets count it. Model/subset compatibility, streaming and reopening are in [structured output](docs/structured-output.md).

## Transitions and limits

ModelReply and Message add an optional provider_state, initially `{provider:'gemini',version:1,parts:[...]}`. The engine validates consistency with content/tool_calls before mutating and keeps complete parts/signatures in history and checkpoints. Thought text is not visible content; its parts remain in the state if present. OpenAI/Anthropic reject that state before connecting. Records without the field remain readable; there is no implicit migration between protocols.

```text
idle → model → complete
         ↓
        tool → model
         ↓       ↓
       stopped ← budget / repetition
```

| Limit | Initial value | Behaviour |
|---|---|---|
| Model calls | 8 per `run` | If the last call asks for tools with no room to continue, stop before executing them. |
| Tool attempts | 16 per `run` | `tool_calls + tool_rejections`; also checked within a batch. |
| Identical observations | 2 per `run` | Compare name + arguments + result as JSON, ignoring the call ID. Stop before querying the model again. |
| Total reported tokens | No limit by default | If configured, stop on reaching the threshold or on missing usage. It may be exceeded within an already billed call. |
| Output per call | No limit by default | `max_output_tokens`, requested from the provider before inferring. |
| Aggregate output | No limit by default | `max_total_output_tokens`: reserve the remaining output, reconcile usage and block continuation when exhausted. |
| Turn time | No limit by default | `max_run_ms`: an absolute deadline stored once; it is not reset at checkpoints. |
| JSON input | No limit by default | `max_context_bytes`: neutral UTF-8 bytes; stop or drop whole old turns according to `context_overflow`. |
| BPE input estimate | No limit by default | `input_token_budget`: explicit encoding, maximum and margin over the neutral JSON before dispatch. |

Observations are counted over the whole run, not only consecutively. Detection identifies exact repetition, not semantic equivalence, and does not prove lack of progress. Polling tools can disable it individually; other limits remain.

Stable reasons: `model_call_limit`, `tool_call_limit`, `repeated_tool_result`, `token_limit`, `usage_unavailable`, `output_limit`, `deadline_exceeded`, `context_limit`, `invalid_structured_output`. `content` is null for stops; the diagnosis is in `stop_reason` and `stats`. A stopped agent is terminal in this phase: it receives no new prompt and its limits are not reset. A terminal checkpoint still pending confirmation can be finalized.

A final response needs no additional verifier. This certifies the end of the conversation, not verifiable success of an external task. Independent checking is opt-in; no autonomous loop is offered that retries until it gets a favourable verdict.

`Objective.verify(key, value, callback, options)` offers that explicit check and does not restart the Agent loop. Each claim consumes one root attempt; it requires a structured boolean verdict, stores input/options/ID and reuses confirmed results. An uncertain claim is not repeated: `resolveVerification` / `resolve_verification` supplies the result with fencing by execution ID. The context allows reviewers under the same budget and depth, only with explicit evaluation/justification evidence. References and limits in `docs/verification.md`.

## Context preparation

`max_context_bytes` accepts a positive integer or null; `context_overflow` is `stop` by default or `drop_oldest_turns`, which requires a bytes or local-token limit. UTF-8 bytes of the compact neutral JSON `{model,messages,tools}` are measured, including escapes and schemas. They are neither tokens nor the vendor's bytes. The optional `ModelRequest.context` reports `serialized_bytes` and `dropped_messages`; native HTTP does not send that metadata.

Stop mode produces `context_limit` before reserving output or dispatching. The alternative removes whole user→assistant/tools/results turns starting from the oldest, from the request only. The system prompt and the active turn stay complete. If they do not fit, it stops; a schema, string or tool pair is never cut. History and ledger remain intact, including a known tool result that prevents continuing because of its size. On resume the same selection is obtained without modifying counters. There is no auxiliary inference and no token-window guarantee. See [context](docs/context.md).

## BPE input estimate

The optional `input_token_budget` contains `encoding` (`cl100k_base` / `o200k_base`), a positive `max_tokens` and a non-negative `overhead_tokens` (zero by default, less than the maximum). It counts ordinary BPE of the complete neutral JSON in Rust order, without metadata, and adds an explicit margin. Unknown encodings, invalid fields and inconsistent limits fail at construction; there is no guessing by name and no fallback. The `context.token_estimate` report contains encoding, serialized_tokens, overhead_tokens and total_tokens. The configuration is persisted with the model and the same report is rebuilt on resume. It is not mixed with the real usage in stats.

Exceeding the local limit also produces `context_limit` and uses the same selection of whole turns. With both limits active, the selection must fit in bytes and BPE; the count is not summed by fragments. There is no dispatch and no new reservation if the mandatory input does not fit. The deadline is checked again after the local computation. It does not represent the provider's real framing and guarantees neither a window nor the bill. See [tokens](docs/tokens.md).

## Concurrency and failures

- One active run per agent. Independent agents may run concurrently; tools in a batch run sequentially.
- Each turn commits history only on completing or stopping by policy. Protocol/provider/hook errors keep the earlier history and cause no automatic retry.
- Failures or non-serializable results of tools become `{error:{message}}` feedback. Do not include credentials in the messages of custom exceptions.
- Duplicate/empty IDs and malformed tool names are protocol errors of the batch. A tool the model was not given (`UNKNOWN_TOOL`) and invalid arguments, including values that are not objects, produce per-call feedback before running their callback. A valid earlier tool in a batch may have run before another was rejected.
- Python runs synchronous callbacks in threads; asynchronous ones stay in the event loop. Their callbacks must respect this semantics. npm runs JS callbacks in the event loop; CPU-heavy work needs the consumer's workers.
- There are no transactions for external effects and no exactly-once guarantees. HTTP is genuinely cancelled; that does not guarantee the remote provider stops generating or billing. Synchronous callbacks are not forcibly killed. Durable IDs can be used as idempotency keys where supported.

## Implemented persistence

HiveDB 0.7.3 is consumed as the published Rust crates `hivedb-core` and `hivedb-index` from crates.io. It does not depend on HiveDB's npm/Python packages or on the local `../hiveBD` folder.

Collection `hive_sdk_rust_sessions_v1`, with a key formed by the JSON tuple `[tenant, agent, session]`. Runs keep formats 2–5 depending on objective, context and summary attribution; earlier records remain readable. Handles do not change those formats. It includes identity, committed history, `ready` / `running` state and the turn's checkpoint. The provider's functions and credentials are registered again on opening. Identifiers are not an authorization barrier against the application that owns the handle.

`begin_run` saves the prompt and generates a run ID. Before provider/tool, `claim` saves an execution ID and the pending operation. `advance` applies the response to the authoritative engine and saves the checkpoint together with the tool result, without trusting counters computed by the wrapper. Each operation requires the current revision. The same directory has a single writer handle; share the `SessionStore` or its scopes between agents.

Collection `hive_sdk_rust_runs_v1` keeps each turn by `[tenant, agent, session, run_id]`, with state, pending operation and a ledger of tools `started` / `completed` / `rejected`. A schema rejection is applied locally and commits ledger, counter and checkpoint in a single transaction, with no pending external operation. The session document and the turn document are updated with CAS. Abandoned turns are kept; there is no automatic retention/deletion.

Reopening requires the same model, system prompt, tools in the same order and policy. `SessionStore::reconfigure` / `DurableEngineHandle::reconfigure` (Rust) explicitly move a stored conversation to another configuration: they keep messages, counters and history, and are refused in the middle of a turn. `abandon_refused` drops a model call that the provider clearly refused, only if the turn ran no tool. The SDK is built from scratch and uses new databases. It only reopens state generated by its own store. Importing data, snapshots or configurations of the previous SDK is out of scope.


On a crash/error, a normal load fails with `SESSION_INTERRUPTED`. The explicit open-to-resume accepts only checkpoints with no pending operation and keeps turns, tokens, observations and limits. A pending operation causes `SESSION_OPERATION_UNCERTAIN`: it is not repeated automatically, even if the cut might have happened before the real dispatch.

`resolveTool` / `resolveModel` validate revision, type and ID before applying the supplied result. `recover` discards the turn and keeps its abandoned record. Both paths invalidate late writes through CAS, but do not stop external effects of a live executor: finish it before intervening. Hooks may repeat when an action is observed again after resuming.

Additional errors: `STORAGE_ERROR`, `SESSION_CONFLICT`, `SESSION_INTERRUPTED`, `SESSION_CONFIG_MISMATCH`, `SESSION_OPERATION_UNCERTAIN`. The loop's checkpoints use a Rust handle with workers and a write join on cancel. There are open factories and Async/_async alternatives for opening, inspection, recovery, resolution, closing, plans and Objective control. The synchronous variants are kept; Objective/Trigger's internal checks/inspections and claims/finalizations already use durable async paths. Scopes are retained before the first await and cancellation waits for workers and known results. There is a [local measurement with history and concurrency](docs/objective-runtime.md), with no production latency bound. See [async APIs](docs/async-storage.md). See [durable handles](docs/durable-handles.md).

There is no automatic retry of ambiguous operations and no external exactly-once execution. A session stopped by policy keeps its terminal state on reopening: limits are not reset as a continuation mechanism. A turn in the earlier format without a checkpoint requires explicit abandonment; it is not reconstructed speculatively.

## Goal of the public v1

Keep the earlier core and extend providers, context and delegation under a shared budget. MCP stdio and Streamable HTTP are available for 2025 revisions, with a fixed validated catalog and no retries. Uncertain responses keep the durable claim and require reconciliation; see `docs/mcp.md`. The pending operational details and acceptance are in `PLAN.md`.

`Objective` is an explicit shared Rust counter for in-process delegation. It reserves calls/output before the provider, counts tools and rejections, limits depth and keeps reservations on unknown results. The deadline starts at construction and is not reset between turns. Missing usage or exceeding the cap prevents continuing. `context.delegate` inherits objective and cancellation; the parent waits for its children before continuing, including on errors. It enables no verifiers, triggers or auxiliary calls by default. With `SessionStore` and an explicit ID, the root reservation is committed together with the claim and its settlement together with the response/checkpoint in the same HiveDB transaction. The objective binding and depth are kept on reopening; see `docs/objectives.md`.

Event, UTC-date and interval triggers are registered disabled on the same objective. `emit` and `tick` run explicit callbacks; `watch` only waits while its iterator is consumed, outside the Agent loop. Each new occurrence consumes one root attempt, without resetting balances, and `context.delegate` shares budget/depth/cancellation. Overdue intervals produce a single coalesced claim. Calendar, claim and counter are saved together; an uncertain result blocks other dispatches of the trigger until explicit reconciliation. A confirmed receipt can be queried without repeating the effect, even if its result is JSON null. Callbacks are not serialized and no scheduler is started on reopening. See `docs/triggers.md`.

`input_token_budget` accepts explicit profiles `neutral_json`, `openai_chat_json`, `anthropic_messages_json` and `gemini_generate_content_json`, with configurable local BPE and margin. The adapter profiles reuse their JSON builder and exclude output and streaming; they do not represent a private tokenizer. `max_total_tokens` inside that budget limits the turn's accumulated input with the maximum load between the estimate and reported usage. `context_window_tokens` checks estimated input + explicit output cap before dispatch. Selection and load are kept on reopening, without altering reported usage or the global limits of Objective. See `docs/tokens.md`.

The context plan accepts a supplied summary and explicit retrieval of whole historical turns, with sources bound by SHA-256 to the original history. Search is lexical, local and bounded, with no auxiliary models. The plan is modified between turns with CAS and uses session format 4; it does not alter original messages or active checkpoints. System prompt, summary, retrieved sources and the active turn take part whole in bytes/BPE and are not removed to make a request fit. Explicit generation uses callbacks under the root objective, with ledger and cost by permissions; nested delegates and checkpoints keep the scope. Attributed checkpoints use format 5. Context is not summarized automatically on overflow and uncertain callbacks are not repeated. See `docs/memory.md` and `docs/summary.md`.

## Streaming and transport

Tokio runs async HTTP. The npm binding consumes futures; Python uses a shared Tokio runtime and the binding's readers in its executor, without blocking the event loop while waiting on the network. One client per adapter reuses the connection pool. The timeout covers sending/reading/assembly/backpressure of each request; it is not a global deadline of the agent.

SSE is decoded incrementally, with fragmented UTF-8, LF/CRLF/CR, comments and multi-line data fields. The native queue holds 32 events, each SSE event at most 1 MiB and the total response a configurable maximum of 16 MiB by default. Chat Completions requests `include_usage` and requires an accepted finish_reason and `[DONE]`. Anthropic requires `message_stop` with an accepted stop_reason. Gemini requires STOP and a clean HTTP end/SSE framing, keeping every signed part without merging it. The neutral tool indices skip text blocks. Premature EOF, truncation or unrepresentable content are errors; tools are not dispatched with partial deltas.

Deltas are neither durable checkpoints nor do they increase usage by themselves: only a complete `reply` reaches the engine. An error/cancellation in mid-HTTP leaves the persistent claim uncertain. `CANCELLED`, `TIMEOUT` and `DEADLINE_EXCEEDED` are errors, with no extra model query. Python expresses cancellation as `asyncio.CancelledError`, HTTP timeout as `TimeoutError` and the global deadline as `DeadlineExceeded`, a subclass of TimeoutError. If there is no uncertain operation and the engine can confirm a stop, it returns `stopped/deadline_exceeded`.

Custom npm providers receive `{signal}` as the second argument. In Python they can opt in with `with_context=True` to receive `{cancel_event}`. Old callbacks without context keep working. Cooperative tools can query their context; if they return a known result after cancelling, it is saved before stopping the continuation. In Python a synchronous callback in a thread keeps the agent busy until it ends. Hooks/functions that ignore cancellation may delay closing; there is no forced termination.

## Reservation and global deadline

New options, positive or null/None: `max_output_tokens`, `max_total_output_tokens`, `max_run_ms`; all disabled by default. Before each ModelRequest, `min(per_call_cap, remaining_aggregate_output)` is computed for the limits present. If no output remains, there is no new dispatch. The active reservation is saved in the checkpoint before the operation is marked, and is not added again when checking/resuming the same request.

The neutral contract adds optional `ModelRequest.max_output_tokens` and `deadline_unix_ms`. The compatible adapter sends the cap as `max_completion_tokens`; `outputTokenParameter` / `output_token_parameter` lets you choose `max_tokens` explicitly. The deadline and the neutral names do not go in the vendor's body. A custom provider must respect the cap. There is no automatic retry with another parameter.

Known usage settles the reservation and adds real output. Missing usage with an aggregate budget stops with `usage_unavailable` and keeps the reservation. A provider that reports output above the cap produces `output_limit`, without hiding the overconsumption. A natural final response may complete exactly at the limit; if it asks for tools with no remaining output, it stops before executing them.

On start, `Engine.deadline_unix_ms` is stored, computed with the system's Unix clock and limited to JavaScript's safe-integer range. It includes the time paused between processes; it presupposes a trustworthy system clock. `preflight` and CAS check again before every dispatch; the transport uses the lesser of the HTTP timeout and the remaining deadline. Host timers propagate the signal to cooperative callbacks. No new timestamps are fabricated on a resume.

An uncertain HTTP/model operation keeps its reservation and cannot be resumed automatically even if it has expired. An expired clean checkpoint is confirmed as a stop and releases its undispatched reservation. Known results that arrive late are recorded before stopping; no other call is paid to synthesize them. Earlier records remain readable with the new fields at their defaults; enabling different limits requires a new session/configuration.

These budgets cover one harness turn, not a billing account or calls a callback makes on its own outside the engine. Input is not yet counted exactly; `max_total_tokens` remains a control over reported usage. The economic guarantee on output depends on the provider honouring the parameter and reporting reliable usage.

## Argument validation

A Rust `jsonschema` engine with Draft 2020-12 by default and detection of the declared draft. Recognized formats are validated; unrecognized custom formats or keywords follow the validator's annotation rules. There is no HTTP/file retrieval of references. Compiled schemas are shared in a FIFO cache of up to 64 entries per process.

`INVALID_TOOL_SCHEMA` prevents registering a schema that is invalid or has unavailable references. An incompatible call produces `tool_rejected` with the result `{error:{code:"INVALID_TOOL_ARGUMENTS",tool,message,issues,truncated}}`. Each issue gives `instance_path`, `schema_path` and a message with instance values masked. At most 8 issues and 512 characters per message are returned; the input is not modified, no defaults are inserted and no types are coerced.

The engine consumes the rejection as a tool message so the model can correct it in a normal later call. It counts within the existing limits; there is no additional loop and no validator model. Identical repeated errors take part in the stagnation detector even if the tool allows polling. The configurable global detector and the call limits remain in force.

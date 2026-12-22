# Initial validation — November 7, 2026

Environment tested: Linux x64, Rust 1.99.1, Node 26.13.0, Python 3.10 and Python 3.15. macOS, Windows, ARM64 and installation from public registries have not been tested.

| Check | Result |
|---|---|
| `cargo check --workspace` | Passed; missing dependencies downloaded during preparation. |
| `cargo test --offline` | 13 engine tests passed. |
| `python3 scripts/build-dev.py` | Both native bindings compiled and copied into their local packages. |
| `node --test packages/npm/test/*.test.mjs` | 7 tests passed. |
| `PYTHONPATH=packages/python/python python3 -m unittest discover -s packages/python/tests -v` | 7 tests passed on Python 3.15. |
| The same command with `python3.10` | 7 tests passed, using the same abi3 binary. |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | Passed, no warnings. |
| `cargo fmt --all -- --check` | Passed. |

The npm and Python HTTP tests need permission to open an ephemeral port on localhost. The first restricted run failed because of the sandbox block; the authorized runs passed. Those tests were not skipped and the native transport was not replaced with a mock.

Verified: a direct response, a loop with a tool, history, tool errors, model failure, concurrent execution, native HTTP, missing usage, call/token limits and repetition. The budgets and repetition are also tested directly in Rust, including the exception for polling and the stop within a batch.

No calls to paid models. These tests verify behaviour and basic parity; they do not prove response quality, real cost reduction, crash tolerance or compatibility of the final packages. The consumption and quality evaluation described in `agent-loop.md` remains pending.

## HiveDB integration

- `cargo check --workspace --locked --offline`: passed with the pinned remote HiveDB crate.
- `cargo test --locked --offline`: 21 tests, including 8 persistence and 13 loop tests.
- `python3 scripts/build-dev.py`: both bindings rebuilt with HiveDB linked directly.
- npm suite: 12 tests passed.
- Python suite: 12 tests passed on both Python 3.15 and Python 3.10, with the same abi3 binary.
- `PYTHONPATH=packages/python/python python3 tests/session-parity.py`: a session created in Node, continued in Python and reopened in Node correctly.
- Clippy with no warnings and Rust formatting checked.

The new tests verify reopening, separation of identifiers, conflicts before any provider call, incompatible configuration, explicit recovery and persistence of policy stops. They simulate an interruption by closing/reopening the handle without committing; they do not include disk-fault injection or any power-loss tolerance guarantee.

## Checkpoints within the turn

- Rust: 29 tests passed (13 engine, 8 session and 8 checkpoint).
- npm: 15 tests passed.
- Python: 15 tests passed, run on Python 3.10 and 3.15.
- The cross test checks Node → Python → Node history and a checkpoint after a tool created in Node and resumed in Python without repeating it.
- Compilation of both bindings, Clippy and Rust formatting verified.

The npm and Python suites include a real termination of the child process inside a tool, after writing an external test receipt. On reopening, the operation is left uncertain and resuming is blocked. After supplying the verified result, the callback counter confirms zero repetitions.

Also verified: resolving a model response without another query, keeping usage and the repetition detector on resume, fencing by revision, reading records of the earlier format and keeping the ledger of abandoned turns. These scenarios do not prove exactly-once execution in external systems, power cuts or recovery from corruption.

## JSON Schema and argument feedback

- Rust: 40 tests passed, including 10 validation tests and one on updating an old checkpoint with invalid arguments.
- npm: 20 tests passed.
- Python: 20 tests passed on Python 3.10 and 3.15.
- History and checkpoint parity between npm/Python: passed.
- Both bindings rebuilt, Clippy with no warnings and Rust formatting correct.

The new cases verify invalid schemas at registration; types, required, limits, arrays, formats, included references, combinators and conditionals; rejection of HTTP/file references with no external retrieval; no coercion/defaults; bounded feedback; correction by the model without executing the invalid call; and persistence of the rejection in the ledger.

Also tested: a stop on repeated rejections, consumption of the attempt budget within a batch and revalidation of a pending tool saved by an earlier version. The tests do not certify all the cases of the specification nor measure performance/isolation against malicious schemas. They use no paid-model calls.

## Async transport, streaming and cancellation

- Rust: 56 tests passed; includes 9 SSE parser/assembly tests and 7 transport/configuration tests.
- npm: 30 tests passed.
- Python: 30 tests passed on Python 3.10 and 3.15.
- Node/Python history and checkpoints: parity passed.
- Both bindings rebuilt; Clippy and Rust formatting correct.
- npm declarations checked with strict TypeScript and no emit, using the compiler already installed with the original SDK.

The local servers verify that deltas arrive before the final response is released, that fragmented tools are assembled and executed only after finishing, and that each response adds its usage once. They verify connection reuse for JSON responses, socket closing before headers, a timeout during SSE and cancellation with backpressure/a paused iterator.

Also checked: closing on returning/closing the iterator, no dispatch on an already-cancelled signal, rejection of premature EOF without executing tools, streaming resume with accumulated usage without repeating a tool and saving a known result before stopping the continuation. A synchronous Python tool keeps the agent busy until it finishes; forced thread termination is neither tested nor offered.

Everything uses local HTTP/SSE and deterministic providers, with no requests to paid models. The socket-closing test proves cancellation of the local transport; it does not prove that a remote service stops generating/billing nor guarantee a monetary maximum per turn.

## Output reservations and global deadline

- Rust: 68 tests passed, including 9 budget tests and 10 transport tests.
- npm: 36 tests passed.
- Python: 36 tests passed on Python 3.10 and 3.15, using the same abi3 binding.
- Clippy with no warnings, Rust formatting and strict TypeScript declarations correct.

Verified: reservation before dispatch, reduction of the next cap according to real usage, retention of reservations on unknown usage and reconciliation exactly once after an interruption. HTTP JSON and SSE receive the explicitly chosen modern or legacy parameter, with no second fallback request.

The timing cases verify socket closing by global deadline, no connection if it already expired, a check after hooks and before claiming an operation, preservation of the timestamp on resume and saving a late tool without another inference. The tests use local HTTP and deterministic callbacks, with no paid models. The limit controls reported output; counting input beforehand and a monetary ceiling are not implemented. See the [budget contract](budgets.md).

## Context bounded in JSON bytes

- Rust: 76 tests passed, including 8 context tests.
- npm: 40 tests passed.
- Python: 40 tests passed on Python 3.10 and 3.15 with the same abi3 binding.
- Cross parity: Node → Python → Node history, a checkpoint after a tool and a bounded-context checkpoint Node → Python correct.
- Both bindings rebuilt; Clippy with no warnings, Rust formatting and strict TypeScript declarations correct.

Verified: the exact boundary of UTF-8 bytes and JSON escapes, inclusion of schemas, a fixed system prompt and active turn, selection of the most recent turns and removal of whole tool batches. Also a large result saved before stopping, zero reservation when nothing is dispatched, repeated checks without mutation, reading of absent fields in earlier records and reconstruction on reopening HiveDB keeping all the history.

The integration cases test complete responses and streaming with custom providers. The limit measures the neutral JSON contract, not tokens or HTTP size. No paid-model calls were made and neither savings nor response quality was measured. See [context scope](context.md).

## Local BPE input budget

- Rust: 84 tests passed, including 8 on tokenization and input budget.
- npm: 44 tests passed.
- Python: 44 tests passed on Python 3.10 and 3.15 with the same abi3 binding.
- Node/Python parity: history, tool checkpoints and context report/selection with a persisted BPE profile correct.
- Both bindings rebuilt; Clippy with no warnings, Rust formatting and strict TypeScript declarations correct. Public tokenization types also imported on Python 3.10.

The tests compare the counts of both encodings with the tokenizer's encode_ordinary over the same neutral envelope. They include Unicode, escapes, literals that look like special tokens, the exact boundary, margin, invalid profiles and no guessing by alias. They check the BPE limit alone and combined with bytes, idempotent preflight, durable resume, incompatible configuration and reading of absent fields in earlier records.

The bindings verify complete responses and streaming, zero dispatch and reservation on excessive input, intact history on reopening and saving large tool results before stopping. Real reported usage and unmetered calls remain independent of the estimate. The vocabularies are compiled with the crate; the tests run without tokenizer retrieval or paid-model calls.

This validation does not certify equivalence with the templates or billed counts of remote services, combined windows, production savings or performance with large histories. See the [count contract](tokens.md).

## Anthropic Messages and shared transport

- Rust: 99 tests passed, including 12 Anthropic protocol tests and 3 native Anthropic HTTP transport tests.
- npm: 50 tests passed, including 6 Anthropic integration tests.
- Python: 50 tests passed on Python 3.10 and 3.15, including the same 6 integration tests.
- Both bindings rebuilt. Clippy with no warnings, Rust formatting and strict TypeScript declarations correct.
- History, tool checkpoint and context/BPE parity between Node/Python correct.

Verified: the Messages route, authentication/version headers, the max_tokens default and the priority of the neutral cap; system, schemas, grouping of tool results and the error flag; text/JSON blocks and SSE, UTF-8 fragmentation, partial arguments and their neutral indices; ordinary input plus cache and accumulated usage snapshots without duplicating confirmed consumption.

The local servers check that deltas arrive before the rest of the response is released, connection reuse between JSON/SSE, closing on cancellation and global deadline before headers, and failure on EOF without message_stop. The integrations test that tools are not executed on that EOF, that an uncertain reservation/claim is kept, resuming after a tool without repeating it or resetting consumption/cap, and zero retries on truncation, pause, refusal and HTTP 429.

The regression detected an accidental change in the OpenAI EOF diagnostic text. Its reference to [DONE] was restored, message_stop was kept for Anthropic and the complete suites were repeated successfully. The expectations of the old tests were not changed to accept the regression.

Everything was validated with deterministic providers and local HTTP/SSE, with no real keys or paid calls. Remote models, cloud compatibility and the capabilities excluded from the [Anthropic contract](anthropic.md) are not certified.

## Gemini and signed state across languages

- Rust: 115 tests passed, including 12 Gemini tests and 4 on its transport.
- npm: 56 tests passed, including 6 Gemini tests.
- Python: 56 tests passed on Python 3.10 and 3.15, using the same abi3 binding.
- Both bindings rebuilt; Clippy with no warnings, Rust formatting and strict TypeScript declarations correct.
- Parity: signed checkpoints Node → Python → Node keep the original parts, consumption and remaining cap without repeating the tool. The earlier history, tool and context/BPE cases also pass.

Verified: GenerateContent/SSE routes, key in a header, model IDs without path injection, JSON schemas and caps. The tests keep signatures on text, functionCall, empty text and signature-only parts, hide thought text from visible content and reject state inconsistencies before changing the engine. Remote and local IDs keep their association; results without a remote ID do not invent one.

Verified: accumulated usage, cache without double counting, candidates+thoughts, tool-use prompt and missing/invalid usage. Streaming requires STOP and a clean HTTP/SSE end; EOF without STOP or inside a final event does not produce a reply. Also checked: fragmented UTF-8, reused connection, closing on cancellation/deadline, rejection of another protocol's signatures before connecting, storage/reopening and trimming of whole turns while keeping the active state.

The integrations include JSON and SSE, JSON→SSE resume, zero tools on an incomplete response, uncertain reservations and zero retries on truncation, safety, malformed calls or HTTP 429. The complete regression keeps the earlier OpenAI and Anthropic tests.

Everything uses local HTTP/SSE and deterministic payloads, with no real keys or paid models. It does not certify remote models, Interactions, Vertex or the capabilities excluded from the [Gemini contract](gemini.md).

## MCP stdio and Streamable HTTP

- Rust: 129 tests passed, including 9 stdio and 5 MCP HTTP tests.
- npm: 65 tests passed, including 6 stdio and 3 MCP HTTP tests.
- Python: 65 tests passed on Python 3.10 and 3.15, with the same abi3 binding.
- Both bindings rebuilt; Clippy and strict TypeScript declarations correct.

Verified: handshake, explicit revision, paginated and bounded discovery, invalid schemas and external references, a duplicate catalog and pagination cycles. Stdio tests a filtered environment, stderr, ping, unsupported requests, framing, malformed output, concurrency, cancellation, timeout and reaping of the direct child. HTTP checks headers, sessions, JSON/SSE, ping during SSE, cancellation, lost response, session changes, redirects and absence of retries.

The integrations test correction of arguments before dispatch, metadata with durable identity, known errors, a claim retained when a response is lost and manual reconciliation without repeating the tool. `ToolOperationUncertain` also prevents custom callbacks from turning an uncertain result into feedback followed by another inference.

Deterministic local processes and servers are used, with no paid requests. Interoperability with every MCP server, OAuth, the 2026 protocol or rollback of external effects is not certified. See the [MCP scope](mcp.md).

## Shared objectives and in-process delegation

- Rust: 136 tests passed, including 7 on the shared objective.
- npm: 76 tests passed, including 11 on objective/delegation.
- Python: 77 tests passed on Python 3.10 and 3.15; it includes 12 on objective/delegation.
- Both bindings rebuilt; Clippy with no warnings.

The engine tests 20 threads competing for a balance of five permits, reconciliation exactly once, limits of depth/calls/tools, a balance with no reset, missing/excessive usage, terminal cancellation and an absolute deadline. The integrations verify the parent/child balance, reduction of the cap between calls, rejections without effects, rejection of another objective, cancellation of active children, waiting for children not awaited by the callback, closing of the context, streaming and no continuation after a failure.

Python adds cancellation of the child before its provider callback starts. Scheduling may grant its reservation before propagating the parent's failure; that permit is kept and is not interpreted as free capacity. It is tested on both Python versions.

Mixing in-process objectives with persistent sessions is explicitly rejected. These tests do not certify durable recovery of the root budget, isolation of custom callbacks or savings with real models. No paid calls were made. See the [objective scope](objectives.md).

## Installed packages and Node 24 minimum — November 8, 2026

- npm: 78 tests passed on Node 24.15.0 and 26.13.0, including two platform resolution/manifest cases.
- Strict TypeScript declarations correct; history, tools, context/BPE and signed Gemini checkpoints keep Node/Python parity.
- Regression workflows and six platforms validated with actionlint 1.7.12. They have not yet been run on GitHub.
- Local optimized build of both bindings correct. First local wheel `cp310-abi3-linux_x86_64` installed in Python 3.10 and 3.15 environments with a limited PATH, without Rust/Bun.
- The first GNU tarball built on the host failed to load on Debian: it required GLIBC_2.38. It was rebuilt from sources in `manylinux_2_28_x86_64`, with Rust 1.99.1 and Maturin 1.16.0; GLIBC symbols up to 2.28 and an audited wheel `cp310-abi3-manylinux_2_28_x86_64`.
- The corrected tarballs were installed offline, without scripts and without the development binding, in local Node 24.15.0/26.13.0 consumers and a Debian container with Node 24.22.2. Tools, HiveDB and shared objective correct.
- The same manylinux wheel passed installation and smoke test on isolated local Python 3.10/3.15 and a Debian container with Python 3.10, with no Rust compilers or Bun on PATH.

The main npm package requires Node >=24 and keeps `private: true`, like the generated native manifests. The local tests supply the native tarball explicitly; they do not verify resolution from public registries. The other five platforms, the complete licence inventory and publication are still missing. (These items were completed later; the 0.1.1 release is published.)

`cargo package -p hive-agent-core --locked --offline --no-verify` confirmed another pending item: the Git dependency on `hivedb-core` lacks a publishable version requirement. Cargo removes the Git source when packaging and requires a version resolvable on crates.io. The dependency was not silently changed nor was another project published to work around it. (Resolved later: HiveDB is now consumed from crates.io.)

## Durable root budget and checkpoint coordination

- Rust: 146 tests passed; 9 on durable objectives and one on transaction rollback are added.
- npm: 85 tests passed on Node 24 and 26; 7 new durable-objective cases.
- Python: 84 tests passed on Python 3.10 and 3.15; the same 7 durable integration cases.
- Both bindings rebuilt; Clippy with no warnings, Rust formatting and the strict TypeScript contract correct.
- New parity: an objective/checkpoint created in Node, resumed in Python and read again in Node keeps the ID, balance, reduced cap and confirmed usage without repeating the tool.
- The earlier parity of history, tools, context/BPE and Gemini signatures still passes. CI includes both checks.

Tested: reopening with no further allocation or new deadline, separation by tenant, an incompatible policy, attempts shared between runs and rejections, sibling consumption, concurrent reservations that do not exceed the balance and simultaneous settlement of eight responses without losing usage. A direct test forces an invalid session CAS in the same batch as the root reservation and verifies a complete rollback.

The bindings test persistent parents and children, aliases of the same objective, cap reduction, a clean checkpoint, depth kept when directly resuming a child, rejection when removing the objective from a linked session, durable cancellation and a close block during active runs. A response without usage leaves a retained reservation and a durable stop.

Both languages include a real process termination inside the provider callback. On reopening, the reservation and the claim are still present; there is no second query. Supplying a verified response confirms the checkpoint and settlement exactly once; a repeated resolution fails.

Everything uses test callbacks and storage, with no paid models. It does not prove recovery from corruption, physical power cuts, idempotency of external services or production savings. The distribution artifacts built in the previous section belong to the earlier snapshot: they must be rebuilt and retested with these changes before a publication.

## Explicit verifiers — November 9, 2026

- Rust: 155 tests passed; 7 on verification and 2 additional ones on formats/versioning.
- npm: 95 tests passed on Node 24 and 26, including 10 on verification.
- Python: 96 tests passed on Python 3.10 and 3.15, including 12 on verification.
- Clippy with no warnings, Rust formatting and strict TypeScript declarations correct. Workflows checked with actionlint.
- New parity: a verdict confirmed in Node read from Python without a callback, Unicode input and property order preserved; a verification interrupted/resolved in Python read from Node without repeating work.

Verified: no automatic verification, caching of successes and failures, incompatible keys/inputs, limits before the claim, strict verdicts, resolution with a current ID and rejection of repeated resolutions. Reviewers require evaluation metadata, inherit quota and depth, and cannot add a call when the balance is exhausted. Reviewers not awaited by the callback are waited for, also when cancelling them.

Both bindings test a real process termination after writing a test receipt inside the verifier. The pending claim is kept; on reopening the callback is not executed. Supplying a checked verdict and reading it again adds no attempts or model calls.

Python tests repeated cancellation of a synchronous callback and cancellation during the watcher's closing. The latter detected a handle that could stay BUSY; closing now waits for settlement and releases the store's entry even if cancelled during cleanup. The test fails with the earlier implementation and passes with the fix on both Python versions.

The evaluation `scripts/evaluate-verifiers.mjs` generates `evals/verifier-contract.json` with no keys or real models: the programmatic one matches 3/3 fixtures using 3 total worker calls; the simulated reviewer matches 1/3 using 6 total calls. The tokens are synthetic and do not prove quality, billing or savings of a remote model. Enabling production review is not justified by this report.

The verifiers delivery introduced objectives format 2; format 1 is read without returning a pending reservation. The triggers kernel described below extends it to format 3. Sessions linked to the objective use format 3 so that readers unaware of the root budget fail before executing. Unlinked sessions keep the earlier compatibility. See `docs/verification.md`.

## Rust triggers kernel — initial validation

- Rust: 163 tests passed, including 8 new ones on triggers.
- Bindings rebuilt with the objectives ledger format 3; Clippy with no warnings.
- Existing regression after rebuilding: 95 npm and 96 Python 3.15 passed. Objective/checkpoint/verifier parity Node → Python → Node still passes.
- The TypeScript contract is still checked with the strict compiler.

The kernel cases verify sources inactive by default, an overdue interval coalesced into a single claim with no burst, an anchor kept when registering again, an observation clock that goes backwards, a single date, event deduplication, keys with another input rejected, shared limits and zero new allocation per occurrence. Also deactivation without erasing uncertainty, old execution IDs, cancellation with a late known result and durable reopening without repeating the pending event. A confirmed JSON null is distinguished from an unknown response.

This initial validation covered the kernel and its storage without starting timers or LLM queries. The host integration was validated later, as described below.

## Trigger callbacks and watchers

Complete regression: 104 npm tests on Node 24.15.0 and 26.13.0; 105 Python tests on 3.10.22 and 3.15. The new trigger cases (9 per language) cover disabled sources with no consumption, isolated callback input, caching of JSON null, overdue intervals without bursts, a single date with no execution until the iterator is consumed, waiting until the date, a deadline during the wait, cancellation/deactivation of the watcher and release of the store. They also test delegation under the root balance, rejection of another event while there is uncertainty, resolution with a current ID, a late known result and preservation of the calendar on reopening.

`tests/objective-parity.py` adds Node → Python → Node for triggers: Node confirms an event and a calendar and really terminates the process inside another callback, after writing its test effect. Python reads the confirmed receipt and the calendar without restarting them, detects the pending occurrence without executing it and supplies its checked result. Node reads that reconciliation without a new attempt. Model and tool counters are kept. The test is already part of the existing workflow.

Local fixtures were used, with no paid providers. Timers are only activated when consuming `watch`; there is no background scheduler when opening the SDK. See `docs/triggers.md`.

## Framing, accumulated input and combined window

The engine and its bindings were rebuilt. 107 npm tests pass on Node 24.15.0 and 26.13.0, and 108 Python on 3.10.22 and 3.15. Clippy, formatting and strict TypeScript pass. The previous Rust suite of 167 tests and the three additional window/reopening/transport cases pass: 170 distinct cases in total.

The profiles are checked with BPE over the JSON produced by the same adapters, before and after a tool; not with invented usage figures. Windows are tested at the exact limit and one token less, without reducing the output cap. Also the selection of whole turns under bytes/window, preservation of active tool/result pairs and stopping without reserving another call.

The accumulated load is reconciled with the maximum of estimate and reported usage, keeps both values separate and does not increase through preflight. Missing usage or a real excess prevents later effects. An uncertain durable call keeps its reservation on reopening until its known response is supplied. A profile incompatible with the native adapter is rejected without opening a connection, checked with a local listener that receives no requests.

`tests/session-parity.py` now creates in Node an accumulated budget with framing and window, pauses after a known response, resumes the tool in Python and checks in Node that the stop is `input_limit`: one model, one tool and no new charge from reopening. The history contract and the Gemini signatures of the earlier tests are kept. These are contract fixtures; they do not prove monetary savings or the quality of a remote model.

## Local retrieval and context plans with a supplied summary

Complete regression after rebuilding: 181 Rust tests, 112 npm on Node 24.15.0/26.13.0 and 113 Python on 3.10.22/3.15. Clippy with warnings denied, formatting, strict TypeScript and actionlint correct. The parities of sessions and objectives/checkpoints/verifiers/triggers keep passing.

The 11 new Rust tests verify sources of closed turns, stale hashes, a lexical query bounded by exact bytes with recency tie-breaking, projection without modifying history, complete retrieved sources with calls/results, protected-data limits, invalid plans, CAS/reopening and fencing of format 4 sessions. BPE and bytes are checked against the real request containing the summary and retrieval, including their IDs and sources. The 5 cases per binding cover the public API, a defensive copy of the plan, rejection while busy, a stale-writer conflict and no auxiliary inference.

The hashes were checked against SHA-256 of the data in Node and Python. This detected a key-order difference between Rust structs and the JSON bridge; the hash now uses keys ordered per message and normalization of portable integers. The test `tests/memory-parity.py` later detected a false SESSION_CONFLICT when reopening in Node float arguments `1.0`/`-0.0` written by Python. The snapshot comparison admits that exact equivalence and keeps the conflict for different values or loss of precision in large integers. There is a specific Rust regression for those limits.

The new parity creates a summary and retrieval in Node, runs a turn with a tool in Python, installs an updated summary and retrieves that original turn from Node, without repeating the tool. Sources and plan are kept on reopening; the history remains complete. It is part of the regression workflow. No summaries are generated with models and their quality is not evaluated in this delivery: budgeted auxiliary callbacks and per-task evaluation remain in PLAN.md.

## Explicit summary generation kernel

188 Rust tests passed, including 7 new ones on the summaries ledger. Both bindings rebuilt with root format 4: existing regression correct, 112 npm on Node 24/26 and 113 Python on 3.10/3.15. The memory and objectives/verifiers/triggers parities pass, plus Clippy with warnings denied and strict TypeScript.

Tested: claims without models, cache, incompatible source and altered input, pending keys without replay, a stale ID and a second resolution rejected. Two summaries and a root call interleaved keep costs separate by permit ID. Quota and depth are global, with no new balance per summary. Also verified: pending output, missing measurement with no reservation refund, cancellation with a late known result and a receipt updated when known usage is settled later.

Durable reopening keeps source, execution and permits. The root document format 4 reads earlier versions without returning the existing reservation; the format 1 migration test checks the pending balance after upgrading. Validation rejects incompatible permit attributions or counters. `summary_costs` shows known, unmeasured and pending cost even before there is final text. The kernel calls no models: generation with callbacks and propagation of the scope through agents/npm/Python checkpoints remain pending. See `docs/summary-kernel.md`.

## Summary callbacks and durable attribution

190 tests of the complete Rust suite passed and one new test of schema rejections under attributed quota: 191 distinct cases. The summaries suite holds 10 cases. 122 npm tests pass on Node 24.15.0/26.13.0 and 123 Python on 3.10.22/3.15. Clippy with warnings denied, formatting, strict TypeScript and workflows with actionlint correct. Both bindings are rebuilt.

The callbacks receive an immutable source/messages for the ledger, return text and are queried by key without replay. Verified: resolution with a current ID, separate cost for two concurrent summaries and a foreign worker, nested delegation under global depth, cancellation/join of children not awaited, late known text and a real process close before confirming. Python also tests repeated cancellation of a synchronous callback, keeping text and the store's occupancy until it terminates.

Concurrency detected that npm cleanup could cancel other work that reused an already-finished child. A test failed with that implementation and passes after using an exclusive signal per delegation. Adopting an already busy agent is rejected; the Python callbacks also check that condition and keep finished children when cancelling. There are regressions in both languages for reuse and busy work.

Attributed checkpoints use format 5, with the summary's key and depth. Root reservation, attributed permit and claim are written in the same transaction; known usage is confirmed together with the response. Reopening keeps the scope and known tools are not repeated. Schema rejections consume the same quota; an exhausted maximum blocks continuation before another model. Readers without attribution are fenced off by the document's version.

`tests/summary-parity.py` starts a summary in Node, pauses its durable child after a tool, reopens and resumes in Python with a remaining cap of 7, resolves the summary and queries it from Node without another callback. The result keeps two models, two tool attempts, reported input 6 and output 5. The plan is installed explicitly after obtaining the receipt. This parity and the following evaluation are part of CI.

## Per-task context evaluation with fixtures

`node scripts/evaluate-context.mjs` generates `evals/context-contract.json` with no remote providers. Three tasks check an old fact, a recent one and an update that replaces a previous datum. The complete history stays intact in every strategy. Each task includes five historical ingestion calls, one response and the explicit auxiliary calls.

| Strategy | Correct facts | Models | Auxiliary | Synthetic input | Synthetic output |
| --- | ---: | ---: | ---: | ---: | ---: |
| Full context | 3/3 | 18 | 0 | 2736 | 36 |
| Turn dropping | 2/3 | 18 | 0 | 1350 | 36 |
| Explicit summary | 3/3 | 21 | 3 | 2312 | 42 |
| Local retrieval | 3/3 | 18 | 0 | 1306 | 36 |

The fixture providers extract facts deterministically; they report the local BPE as input and fix output at 2 per response. They are not billed tokens nor the quality of a remote model. The summary adds one call per task, recorded separately, and is not activated automatically. The report does not prove monetary savings; evaluation with remote models remains open in PLAN.md.

## Structured output without repair

199 Rust tests passed in the complete suite, including 8 new ones on structured output. Both bindings rebuilt; 131 npm tests pass on Node 24.15.0 and 128 Python on 3.10.22. The 9 new npm tests and 5 Python tests also pass on Node 26.13.0 and Python 3.15 respectively. Clippy with warnings denied, Rust formatting, strict TypeScript types and workflows validated with actionlint 1.7.12.

The local servers of the three providers check the native fields and the whole schema, JSON and SSE, still-incomplete text fragments, a valid Unicode response with preserved spaces and an incompatible response. An invalid final response consumes exactly one call and its reported usage, keeps the text in history and leaves zero reservation; there is no repair. An HTTP 400 also produces no fallback. Mutating the request copy from a custom provider does not change the policy the engine validates. Malformed configurations fail before callbacks.

Rust additionally checks constraints preserved without rewriting, external references rejected, intermediate tools, the exact byte limit and BPE with the four framings, the schema protected inside generationConfig and durable settlement under the root budget. Reopening an invalid response keeps the terminal state and known usage. Earlier records without the configuration remain readable.

`tests/structured-output-parity.py` starts the turn in Node, confirms a tool and pauses before the second call. Python rejects a changed policy and resumes with the original schema; Node recovers the whole final JSON and the counters of two models, one tool, input 7 and output 5, with no replay. It passes with Node 24/Python 3.10 as well as with Node 26/Python 3.15 and is in CI. All this validation uses local fixtures, with no calls or API keys of real models.

## In-memory agent handles

203 Rust tests pass in the complete suite; the 4 new handle tests are checked again after hardening the configuration to reject snapshots and unknown fields. Both bindings rebuilt. 135 npm tests pass on Node 24.15.0 and 132 Python on 3.10.22, including four new per language. Clippy with warnings denied, Rust formatting, strict TypeScript and actionlint correct. The parities of context, attributed summary and structured output pass with Node 24/Python 3.10.

The handle keeps actions equivalent to the earlier bridge without carrying state in the commands. Rust checks a double start, a partial commit, queries of the committed state while there is work in progress, context, a terminal stop on an invalid schema and rejection of host-supplied state. The bindings verify failure after a known tool, failure of the terminal observer, cancellation and closing of streaming. History is discarded correctly, the getters are defensive and a new explicit run is admitted without automatically repeating the previous tool. Discarding history does not undo external effects.

`scripts/measure-engine-bridge.mjs` compares actions after each transition and measures UTF-8 bytes of commands/responses for four fixtures without remote providers. It includes commit/abort of the handle; it separates historical preparation from the explicit getter. Node 24 and 26 produce the same report `evals/engine-bridge.json`. With 100 turns of 1 KiB per message and 12 tools, the exchange drops from 19,599,613 to 2,796,947 bytes. With a history of 8 KiB per message and a 64 KiB context, it drops from 87,758,436 to 664,856 bytes. The model actions keep and count their selected context; the savings do not correspond to tokens or billing. The timings are informative and are not published as a guarantee.

The measurement is in CI. The durable path keeps snapshots and synchronous store operations; durable handles, async I/O and measurement of event-loop blocking remain pending in PLAN.md. The production requirement is not declared finished for having optimized the in-memory path.

## Durable handles and loop workers

209 Rust tests passed in the complete suite, including 6 new ones on durable handles. Both bindings rebuilt. 139 npm tests pass on Node 24.15.0 and 136 Python on 3.10.22, with four new per binding. Clippy with warnings denied, formatting, strict TypeScript and workflows validated with actionlint correct. The five parities of session, objective, context, summary and structured output pass with Node 24/Python 3.10.

Rust checks reduced frames without history, commands without supplied state/revision, stale execution IDs, CAS between handles, an uncertain operation and resolution without replay, plan updates and closing of the store. One test holds the storage lock while another thread begins a transition; a query of the visible history finishes without waiting for that lock.

The bindings control the boundaries of begin, claim and advance to cancel with the worker pending. The store and the agent stay busy until they finish. After a cancelled claim the model is not invoked and the checkpoint keeps the operation uncertain. After a known response, cancellation keeps the text, settled usage and zero reservation under the same root objective; the terminal one is resumed without another model. Python receives repeated cancellations of the Task and waits for the worker before releasing guards. Cached history/context after closing the store and rejection of new writes are also checked.

`scripts/measure-durable-bridge.mjs` performs real CAS writes on two temporary databases and compares actions, revisions and history with the earlier bridge. `evals/durable-bridge.json` records deterministic bytes on Node 24: 1,443,146 → 350,461 for 20 turns and 3 tools; 7,733,209 → 419,262 for 60 turns and 12 tools with a 16 KiB context. It includes begin/claims/advances/commit and the model actions' context; it excludes historical preparation and the explicit getter. The timers advanced during the combined work; their counts and timings are informative and are left out of the report. It does not prove a blocking bound, the performance of the whole application or billed savings.

The durable measurement is in CI. The loop's checkpoints no longer cross the bridge as complete snapshots; HiveDB still serializes them inside Rust. Opening, inspect/recover/resolve, Objective and plan changes remain synchronous APIs. Migrating them and measuring latency under load/concurrency remain pending in PLAN.md; the production requirement is not marked finished.

## Public async alternatives

209 Rust tests passed, bindings rebuilt and Clippy with no warnings. 150 npm tests pass on Node 24.15.0 and 148 Python on 3.10.22, including 11 and 12 new ones respectively. Strict TypeScript, formatting and workflows with actionlint correct. The existing synchronous APIs keep their regression.

The tests cover factories ready on return, tenant scopes, inspection, resolution of models/tools with execution ID and CAS, recovery without replay, plan changes and reconciliation/cancellation of a durable or local Objective. npm tripwires replace the synchronous native entry points and check that the async alternatives do not invoke them. Python verifies that opening and the native calls run off the event loop's thread.

Worker gates check exclusion during maintenance/closing, retention of reads and loads, the agent's occupancy during a plan change and release only after finishing. The test of rejecting a turn during maintenance detected a negative counter: cleanup released the store when retain had failed. Both wrappers now mark the acquisition only after a successful retain, and the regression checks a later close. The synchronous plan setter also respects the maintenance guard.

Python adds repeated cancellations during inspection, agent load, plan change, closing and objective cancellation. It waits for the worker; a known plan is reflected before releasing and a known cancellation signals the callbacks even if its waiter was cancelled. A store created late after cancelling is closed in another worker before reporting the cancellation; reopening the same directory is checked.

`tests/async-storage-parity.py` opens store/objective/agent in Node, installs an async plan and leaves a verification pending. Python resolves with the execution ID, uses the plan and runs a turn. Node queries text, plan, verdict and usage again: two models, input 7 and output 5, with no other call. It passes with Node 24/Python 3.10 and is in CI.

The delivery incorporates public alternatives. Objective/Trigger's internal checks/inspections and claims/finalizations still use synchronous paths; migrating them and measuring the application's latency under load remain pending. These tests use local fixtures and do not prove token/billing savings or a bound on event-loop blocking.

## Internal async control of objectives and triggers

The 209 Rust tests, 155 npm on Node 24.15.0 and 153 Python on 3.10.22 passed. Five new tests per binding include parameterized scenarios of claims and finalizations of verification, summary and trigger. The 16 async storage/control cases also pass on Node 26.13.0 and the 17 equivalents on Python 3.15. Clippy, formatting, strict TypeScript and actionlint correct. The six parities between Node 24 and Python 3.10 pass.

A complete flow of delegation, verification, summary, events and watcher fails if it tries to use the synchronous dispatcher of Objective or the store. Python also contrasts the I/O thread with the event loop's. That flow requires exactly six models under the shared objective; no additional review/repair inferences appear. Delegation checks quota/depth in the child before effects and keeps its immediate validation of type/occupancy/scope.

Pending claims retain scope/store before the first await; closing or resolving meanwhile fails. Cancelling them does not invoke the callback, keeps an uncertain entry and does not allow replay. A stale ID and a correct resolution followed by a cached query without effects are checked. Known finalizations are saved even if the wait is cancelled; a confirmed result stays queryable with the root stopped, without spending another tool. Python receives repeated cancellations and waits for the worker/cleanup before releasing guards.

A test keeps an old inspection enabled=true while disable finishes, before registering the watcher's wait. The watcher checks again after registering it and finishes; it does not lose the wake. Python also cancels disable's waiter after writing: the known state wakes the watcher and the scopes are released. No performance thresholds are used to assert this property; the test's timeout only detects a lost wait.

`tests/async-storage-parity.py` now also registers an uncertain trigger from Node, opens and resolves it asynchronously in Python and queries its receipt from Node without repeating the callback. It keeps the earlier verification/plan/usage, with two root tool attempts, two models, input 7 and output 5. Trigger registration and controls have an async factory/variants; they do not change formats.

`scripts/measure-objective-runtime.mjs` and `.py` record observed latency with a temporary HiveDB, four concurrent branches per agent and a 16 KiB context. With one agent they require warmup 4 models and work 8 models/9 tools; with four, warmup 16 and work 32 models/36 tools. They include verifications, events and programmatic summaries without auxiliary inferences and require empty reservations. The tokens are fixture-synthetic.

In the local run with four agents, the 10 ms timer's excess had p95/maximum ≈0.59/1.05 ms on Node 24 and ≈1.25/2.15 ms on Python 3.10. The reports `evals/objective-runtime-node.json` and `evals/objective-runtime-python.json` include samples, duration, warmup and costs. They are variable observations of scripts run in parallel, with no earlier baseline or fair comparison between runtimes; they are neither production bounds nor billed savings. CI runs the workload and its budget assertions, with no latency threshold.

The first fixture tried to emit concurrent events on the same trigger and received the expected rejection because of a pending occurrence. The final fixture uses independent triggers and waits for all its tasks before closing, also on error. The rule that avoids repeating ambiguous work is kept. The requirement of async durable handles/paths and local measurement is covered in PLAN.md; multi-platform distribution and evaluation with remote models remain open.

## MSRV and notice evidence for distribution

Installed and explicitly selected for the Rust 1.95.0 check (59807616e, 2026-04-14), without changing the default toolchain. A workspace check with all-targets, lock and offline passes on Linux x64. With the same compiler the 6 durable-handle tests and the 8 structured-output tests pass: 14 existing cases, not an increase in the Rust total. CI has an MSRV job prepared with those commands. Other platforms remain uncertified. (The minimum is now Rust 1.100.)

The inventory collects 332 dependencies across all targets/build/dev, keeps declared expressions and deduplicates 224 documents. The .crate files are checked against Cargo.lock's checksums before reading notices; the supplements are bound to version, checksum, commit and SHA-256 of the text. It includes nested notices and AUTHORS. No SPDX branches are chosen and it is not inferred which code is linked into a specific binary.

7 Python 3.10 tests of the generator pass: deduplication, absence of local paths, explicit gaps, rejection of a modified .crate file/stale lock, wrong VCS/text, AUTHORS evidence bound to the file, path traversal and output drift. The real check passes offline on Python 3.10. `--require-complete` returns the expected code 2 because of five pending reviews, detailed in third_party/README.md; the review is not declared complete.

3 new tests of the native packager pass on Node 24 and the 2 existing ones of the selector/platforms. They check notices/provenance in previews, rejection of public packages with gaps and rejection of modified Cargo.lock/notices. The real tarballs of the facade and the debug native include aggregate and catalog; the facade does not include the development binding. A temporary npm consumer passes on Node 24.15.0 with a PATH without Rust/Bun.

Maturin 1.16.0 builds the local wheel cp310-abi3-linux_x86_64. Verified: LICENSE, THIRD_PARTY_NOTICES.txt and inventory under dist-info/licenses, the bytes of the aggregate and the async module `_storage.py`. Isolated installation and smoke test on Python 3.10 pass with a PATH without Rust/Bun. It is a local debug build, with no manylinux certification and without replacing the earlier portable artifacts. No packages were published and the remote matrix was not run. Actionlint correct for the regression and native workflows.

## Provenance of vendored tiktoken code

The catalog moves to 225 unique documents and keeps 332 dependencies/five pending packages. It incorporates OpenAI's MIT from commit 4e71bbe0c078468e00fefbf94b39849389f346e5. The offline chain checks an untruncated tree bound to the wrapper's VCS commit, the gitlink, the .gitmodules blob/the child's URL and the blob of the vendored code read from the verified .crate. Normal supplements keep their exact-commit rule. The tiktoken-rs pending item is narrowed to attribution of assets; the review was not closed and the public gate was not changed.

11 Python 3.10 tests of the generator pass, including four new ones for submodule provenance: preservation of both commits, rejection of a wrong parent/child/repository/source, altered or truncated evidence and a child notice that does not replace the wrapper's notice. The three packager tests pass with Node 24.15. The real offline check is correct; require-complete returns the expected code 2 and lists five reviews.

An npm tarball of the facade and a wheel of the Python project were generated under /tmp/hive-sdk-submodule-packages and /tmp/hive-sdk-submodule-wheels. The packaged notice/catalog bytes were compared with those of the workspace and the inclusion of the OpenAI document and the incomplete status were checked. The wheel is a local debug cp310-abi3-manylinux_2_39_x86_64; it does not replace the portable manylinux 2.28 validation or the matrix. The complete engine regression was not repeated: the runtime did not change. No packages were published.

## Independent SDK from scratch — 2026-11-10

The scope uses its own APIs and new databases, with no import or compatibility with data of the earlier SDK. The extractor/preparer, import of history and receipts, their engine commands, npm/Python methods, types, tests, reports and specific CI steps were removed. The README, plan, specification and publication-pending items were updated. The engine, its own persistence and budget control remain available.

Debug bindings rebuilt from the current code. The complete regression passes: 209 Rust tests, 158 npm on Node 24.15 and 153 Python on 3.10.22. Formatting, Clippy workspace/all-targets with -D warnings, strict TypeScript, actionlint and the offline notice check correct. The catalog keeps 332 dependencies/225 documents/five pending reviews; this change of scope neither enables publication nor certifies the platform matrix.


## Current GNU x64 previews — 2026-11-10

Both release bindings were rebuilt in the manylinux_2_28_x86_64 image with digest 9555ba6c479fa69a2aa80ad1dc57154a60d562b19df159361d9379a02beb1e36, Rust 1.99.1 and Maturin 1.16.0. The earlier builder/cache was reused, introducing a snapshot of the current sources; the SHA-256 of its 387 files was checked inside the container, as was the absence of additional Rust sources. The build finished correctly. The debug development libraries were not changed.

The three artifacts in dist/npm and dist/wheels replace their earlier previews. dist/build-info.json and evals/distribution-linux-x64-gnu.json pin hashes/sizes, the source manifest and the builder identity. The tarballs keep private:true, the coordinated version, exact notices/inventory and the release binding's hash; the facade excludes the development binding. The wheel cp310-abi3-manylinux_2_28_x86_64 keeps the three licence files under dist-info/licenses, current Python modules with no leftovers and a single binding of the package. Both bindings require GLIBC symbols of at most 2.28.

Seven installations pass: npm Node 24.15.0 and 26.13.0 locally; wheel Python 3.10.22 and 3.15.0 locally; npm Node 24.22.2 in a fresh Debian bookworm container; wheel Python 3.10.22 and 3.15.2 in a fresh manylinux container. npm installs offline without scripts and the wheel without indexes/dependencies. The consumer PATHs only contain the Node installation or the venv's bin; Python uses -I and removes PYTHONPATH.

The smoke tests now exercise the async factories of SessionStore/Agent/Objective, a sum tool, reopening of history and durable accounting (2 models, 1 tool, input 2, output 2), plus a local objective. They are synthetic callbacks/usage, with no paid models. The helpers and fixtures are bound by hash in the report. These are functional tests of installed packages, not a repetition of the complete regression against the portable binaries.

GNU x64 is updated with local evidence. The other five platforms, the remote matrix, publication/installation from registries and the five notice reviews remain pending. No packages were published; the incomplete notice review remains visible and private:true was not removed.

## musl x64 previews — 2026-11-10

Built from the same snapshot of 387 sources as GNU, verified inside a musllinux_1_2_x86_64 container with digest cf82db9d8dc8c5c2cb27f422208baf266ebc8ad70be4ab1bc79bcc8807a6432d. Alpine 3.22.8 builder, native Rust 1.99.1 x86_64-unknown-linux-musl, Maturin 1.16.0, RUSTFLAGS=-C target-feature=-crt-static and two Cargo jobs. Isolated temporary storage was used, without modifying the user's existing containers or their earlier sources. The cold compilation of both bindings finished correctly.

The linux-x64-musl tarball keeps private:true, correct architecture/libc, exact Cargo notices and inventory and the release hash; the shared facade matches GNU's. The wheel cp310-abi3-musllinux_1_2_x86_64 contains the current Python modules and the three expected licence/inventory files. Verified: ELF x64, libc.musl-x86_64.so.1 and no GLIBC symbol versions in the bindings and the included library.

Four clean installations pass: npm Node 24.22.2 and 26.13.0 on Alpine 3.24.4; wheel Python 3.10.22 and 3.15.2 on a fresh musllinux container. npm installs offline without scripts; Python without indexes/dependencies, -I and without PYTHONPATH. The consumers' PATHs hide Rust/Bun. The fixtures exercise async factories, tools, HiveDB reopening, a durable objective with 2 models/1 tool/input 2/output 2 and a local objective. There are no remote models or billed savings; they are installation/functional-flow tests and not the complete portable regression.

Maturin added libgcc_s.so.1 to the wheel. Its origin libgcc-14.2.0-r6 and its hash 0cd532bd6739a5419c5a14e8897ad4e9de0df77c9f4e8e6ba202e369a8c8b4e5 were identified; the repaired ELF in the wheel has hash 42b5f2c8ca13e5e173d837f5117a04b6c042437548112bde7879251ae8dcff8f. The pending review by file/notices is in third_party/runtime-review.json and adds to the five Cargo reviews. The Alpine package's expression was not interpreted as sufficient authorization and publication was not enabled.

Artifacts in dist/npm and dist/wheels, separate from GNU; evidence with hashes in dist/build-info-musl.json and evals/distribution-linux-x64-musl.json. Four platforms, the remote matrix, attributions and publication/installation from registries remain. No packages were published.

## Local project runbook — 2026-11-10

Progress, limits of the evidence and the pilot's stages were documented in docs/progress-2026-11-10.md and docs/local-project-validation.md, with the example examples/local-project-validation.mjs. The first two bash blocks of the runbook were executed literally under Node 24.15.0: they create an npm consumer outside Hive, install the GNU facade/binding offline and run offline mode. The test passes against @johpaz/hive-agents 1.1.4 reading only name/version from the manifest: completed, two model callbacks, one tool and reopening of the Agent without another inference. The hash of the installed binding matches the release artifact's manifest.

The evidence evals/local-project-validation.json pins version/binary, the hash of the example and tarballs, policies and result. The 2/2 tokens are synthetic; there were no paid calls, no opening of earlier databases, no UI changes and no actual adaptation of the backend. Reopening is in the same process/store. Live mode and the backend bridge remain pending execution/implementation. The example's syntax and local links were checked. The runtime did not change and its complete regression was not repeated for this documentation/example update.

## Real regression on Linux x64 — 2026-11-15

The complete regression was run on a machine that allows local sockets and network (the earlier sandbox did not): **Rust 437 tests, npm 191 and Python 3.10 186, all passed**; `cargo clippy --workspace --all-features --all-targets -- -D warnings` and `tsc --strict` clean. The browser (real Obscura 0.2.4, `OBSCURA_TEST_EXECUTABLE`) was validated afterwards in a separate run (see [obscura.md](obscura.md)). It did include the external Office validators (`HIVE_OFFICE_PYTHON` with python-docx, openpyxl and python-pptx; poppler for PDF). Without those variables the corresponding tests are skipped and do not count as passed. Scope: Linux x64 only (Rust 1.100, Node 26.13, Python 3.10); it does not cover Node 24, Python 3.15 or macOS/Windows/ARM64, nor real models or accounts. The notice inventory (431 dependencies, 286 documents) keeps its five pending reviews.

## Close of the local implementation — 2026-11-15

Linux x64 (Rust 1.100, Node 26.13, Python 3.10), with no network towards providers or real accounts. **Rust 525 tests, npm 205, Python 200**, all passed; `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo fmt --all -- --check`, `tsc --strict` and `cargo +1.95.0 check --workspace --all-targets --locked` clean. With `OBSCURA_TEST_EXECUTABLE` pointing to real Obscura **0.2.4 and 0.2.7**, the three `real_*` tests pass, and with `HIVE_TEST_NETWORK=1` the latest release (v0.2.7, published SHA-256) was really downloaded and verified ([obscura.md](obscura.md)). The external Office/PDF validators (poppler, python-docx/openpyxl/python-pptx) run only if installed; without them those tests are skipped and **do not count as passed**.

**What it covers and what it does not:** providers, models, channel accounts (Telegram, Discord, Slack, WhatsApp) and the real desktop did **not** take part: all of that was tested against fake protocol servers or scripted providers, and each document says so. macOS, Windows, ARM64, Node 24, Python 3.15, remote CI and six-platform distribution are not certified. The third-party notice inventory keeps its five reviews and that of `libgcc_s` ([release-readiness.md](release-readiness.md)).

# Implementation plan

## Agreed goal

November 15 update: complete **functional parity** with the local reference `../../hive-sdk`, keeping its own APIs and one Rust engine shared by npm/Python. Project management, its entities, tools, context and scaffolding are excluded. Import compatibility and data migration from the previous SDK are not included. Auxiliary Node/Bun processes are not allowed to implement the capabilities. The gateway and the integrations will be optional.

The [parity matrix](docs/parity.md) records the reference, the implementation and the pending validations. This expansion replaces the earlier exclusion of channels, browser, Office and gateway; the historical phases below keep their original evidence, but **do not certify complete parity**. Node >=24 and Python >=3.10 remain the minimums of the bindings.

### Expansion stages

1. Inventory pinned by hashes, capability matrix and early validation of the native browser/WhatsApp QR.
2. Shared embedded services, catalog, credentials, isolation and serverless administration.
3. Skills, unified context, opt-in oracles, providers/multimodality and complete MCP.
4. Durable harness with queue, leases, recovery, Rust pool, scheduler and acceptance tests.
5. Tool catalog, browser/computer use, Office, images, artifacts and media.
6. Native channels and an optional gateway, keeping Desktop Rune.
7. Bindings, native CLI, CI and distribution on the six planned platforms.

Each included row must have an implementation, a documented contract and test evidence. Partial or pending rows prevent declaring the expansion complete. Catalog records are not equivalent to installed executors.

**Close of Phase 1 (November 15).** Done and tested on Linux x64: file/command/web tools ([native-tools](docs/native-tools.md)); [multimodality](docs/multimodal.md); [provider presets and opt-in oracle](docs/providers.md), [oracle](docs/oracle.md); [artifacts](docs/artifacts.md); [Office](docs/office.md) (DOCX, XLSX, styled PPTX and PDF with styles: blocks, tables, links, header/footer with page number); the [Obscura browser](docs/obscura.md) (no Chromium or Playwright) that the SDK **downloads and verifies by itself** (latest release into `~/.hive/bin`, published SHA-256), tested against a fake MCP server and against the real binary (0.2.4 and 0.2.7); skills `obscura_browser`, `office_document_manager` and `pdf_report_writer` with rules validated by tests. **Not closed in Phase 1, and decided so:** desktop control (`computer_use`, with no OS backend and an authorization model still to be defined); image transformations (they require a codec); OCR and encrypted PDFs; and everything that requires accounts, budget or real models (cost/quality evaluation of providers, oracle against OpenRouter/Kev, live channels). No row of the matrix is complete: those of the phase remain `partial`, with their pending items written in `docs/parity/capabilities.json`.

**Close of Phase 2 of the implementation plan (goal runner and administration).** Done and tested on Linux x64 (Rust, npm and Python): [goal runner](docs/goals.md) with `runGoal`/`run_goal`; [queue administration](docs/durable-queue.md) (filters, explicit retry, bulk cancellation, atomic event log with cursor, purge); and the gateway's cron on the shared scheduler ([native-scheduler](docs/native-scheduler.md)), with `cronJobs` as the definition and `taskRuns` derived. **Pending and declared:** evaluating the goal runner with real models (there are only scripted providers), running the gateway's cron against a real desktop (fixture tests only) and ~~the cron triggers of the Objective API~~ (done later: [triggers.md](docs/triggers.md)). No row of the matrix is complete.

**Close of Phase 3 of the implementation plan (multi-user gateway and policies).** Done and tested on Linux x64: the gateway's [multi-user support](docs/gateway-multiuser.md) (per-user tokens, restricted surface, per-user store/queue/scheduler, tenant isolation including WebSocket); [policies and hooks](docs/policy.md) (native evaluator, hooks and human approval in npm/Python and policy with approval over WebSocket in the gateway); [provider resilience](docs/resilience.md); and task administration on the shared kernel with prior validation. **Per-user policies, a decision audit log and [rate limits](docs/rate-limits.md) (opt-in)** were added later. **Pending and declared:** ~~approval interface on the desktop~~ (done later in `hive-desktop-rune`, untested with a real gateway), per-user sign-in that hands over its token, and testing it with the desktop and real models. No row of the matrix is complete.

Services/tools progress: an [embedded encrypted vault](docs/embedded-secrets.md) with explicit keys, CAS, tombstones, atomic rotation and bindings; [Rust file, command and web tools](docs/native-tools.md) under optional policies. Reopening across Node/Python uses isolated databases. Still pending are authorized credential_ref resolution per integration, shared key provisioning, generic HTTP and HTML extraction; this progress does not complete stages 2 and 5.

Harness progress: the [durable queue and Rust pool](docs/durable-queue.md) now offer optional execution, per-lane/queue limits, fencing, root budget and recovery/reconciliation across processes and languages. [Groups and per-task tests](docs/durable-delegation.md), the [gateway's local integration](docs/gateway-durable-delegation.md) and the [embedded scheduler](docs/native-scheduler.md) extend that contract. Still pending are the goal runner, general proof packets, bus/administration and the complete migration of the gateway's cron; parity of the complete harness is not marked complete.

Historical evidence of the first delivery: [progress as of November 10](docs/progress-2026-11-10.md). Its original functional acceptance: [validation with the local project](docs/local-project-validation.md), with an executable offline example and a live procedure with an explicit budget. The first test only reads the project's manifest; connecting to the backend and evaluating with real models remain pending.

## Phase 1 — Vertical slice and spend control

- [x] Rust workspace and napi-rs / PyO3 bindings.
- [x] Shared loop of conversation, model, tools and response.
- [x] Rust HTTP client compatible with OpenAI and custom providers.
- [x] Synchronous/asynchronous tools in both languages.
- [x] Explicit events, usage metrics and stop results.
- [x] Call limits and a configurable repeated-results detector.
- [x] Tests of the engine and of both bindings, including local HTTP transport.
- [x] Validate JSON Schema through a shared Rust engine: schemas at registration and arguments before the callback; structured errors, included references, rejection with no external effects and attempt budget.
- [x] Reserve output before calls, reconcile usage and keep uncertain reservations. Add a persisted global deadline that prevents new dispatches and bounds active HTTP; cooperative callbacks.

Initial validation: 13 Rust tests, 7 npm and 7 Python; the latter run on Python 3.10 and 3.15. Build of both bindings and Clippy with no warnings on Linux x64. See `docs/validation.md`. This phase is not equivalent to the complete public SDK.

## Phase 2 — Streaming and providers

- [x] Expose incremental events through async iterators in npm and Python: text, tool fragments, usage and final result, with checkpoint resume.
- [x] Move the transport to async Rust I/O, reuse clients and abort active HTTP through a cancellation token; bounded queue and response limits.
- [x] Add native Anthropic Messages for text and client tools, JSON/SSE, cache usage and checkpoints, sharing the transport and budgets.
- [x] Add native Gemini GenerateContent for text and tools, JSON/SSE, durable signatures and thoughts/cache usage without duplication.
- [ ] Extend provider capabilities while keeping neutral contracts; do not simulate compatibility with APIs that have different semantics.
  - [x] Explicit structured output through JSON Schema, final Rust validation, native JSON/SSE mappings and persistence/parity; no schema rewriting and no repair requests. See `docs/structured-output.md`.
- [x] Test timeout/cancellation and socket closing, partial responses, fragmented UTF-8, tool assembly and protocol errors without retries.
- [x] Limit output per call/turn through the neutral contract and the modern or legacy parameters of the compatible adapter, with no fallback to another request.
- [x] Bound context in JSON bytes before inferring; stop or omit whole old turns with no auxiliary calls and without deleting history.
- [x] Add a local BPE budget with explicit encoding persisted alongside the model, margin and input estimate before inferring, with no auxiliary queries.
- [ ] Add per-provider framing profiles, an accumulated input budget and a combined input/output window; keep measuring cost/quality per task. The neutral count and the reported total are not yet a monetary ceiling.
  - [x] Explicit profiles with the adapters' JSON builders, conservative accumulated load, persisted reservation and combined window with an explicit cap; check before dispatch, reopening and npm/Python parity.
  - [ ] Extend per-task cost/quality evaluation of the selected context; do not attribute the savings or accuracy of a remote model to local fixtures.
    - [x] Deterministic harness for full context, dropping, summary and retrieval; 3 tasks, accumulated/auxiliary cost, expected answers and a reproducible report `evals/context-contract.json`.

Acceptance: equivalent event and cancellation contracts in Rust, npm and Python; measurement of calls/tokens per task and quality of result.

## Phase 3 — HiveDB, sessions and context

- [x] Integrate HiveDB directly as a Rust crate, pinned to a remote commit; no npm/Python bindings and no local paths. (HiveDB is now consumed from crates.io; see the changelog.)
- [x] Persist history, engine configuration, usage and stop reasons per tenant/agent/session. Callbacks and the provider's credential configuration are not serialized.
- [x] Claim sessions with a version comparison before external effects; mark interruptions and require explicit recovery, without repeating tools automatically.
- [x] Persist checkpoints and tool ledger within the turn, with execution and operation identity.
- [x] Resume explicitly without resetting usage or the repetition detector; block uncertain operations until reconciliation.
- [x] Rebuild the context selection under a byte budget on resume, preserving the system prompt, the active turn and tool/result pairs.
- [x] Add context summary and retrieval; make the cost of any auxiliary call explicit.
  - [x] Sources with SHA-256, bounded local search, supplied summary and retrieval of whole turns; projection under bytes/BPE, CAS installation between turns, reopening and npm/Python APIs.
  - [x] Explicit summary generation through callbacks and auxiliary agents with ledger, reconciliation and use of the same root budget; contract evaluation per task with fixtures. Quality/cost evaluation of remote models remains open in phase 2.
    - [x] Rust kernel of claims/results, source bound by hash and cost attributable by permissions, without using global snapshot differences; root persistence format 4 and uncertainty/reopening tests.
    - [x] npm/Python callbacks, scope propagation through delegation/checkpoints, cancellation and Node → Python → Node parity; attributed sessions format 5.
    - [x] Per-task contract evaluation with reproducible fixtures; quality/savings evaluation of remote models remains open in phase 2.
- [x] Expose the tool's durable ID as an idempotency key for integrations; save results and checkpoint atomically. The idempotency of the external system remains the responsibility of that integration.

Partial acceptance available: reopening, tenant scopes, conflicts, checkpoints, ledger, bounded context, local BPE, JSON profiles, accumulated input, combined window, local recovery, budgeted explicit summaries and resume. There is a reproducible per-task evaluation with fixtures. Evaluation with remote models remains open. Callbacks are registered again on reopening; no exactly-once guarantees are offered over external systems.

## Phase 4 — MCP and delegation

- [x] MCP stdio and Streamable HTTP for 2025 revisions, bounded catalog, shared validations, the same tool budgets and reconciliation of uncertain responses. See `docs/mcp.md`.
- [x] Delegation to agents in the same process, with a global budget shared between parent and children, bounded depth and propagated cancellation.
  - [x] Explicit in-process objective, atomic Rust counter/reservations, shared consumption of tools and models, inherited depth and cancellation, closing of the children's scope and binding parity.
  - [x] Durable root budget coordinated with checkpoints: reservation/claim and settlement/response in HiveDB transactions; persisted identity and depth, reopening and reconciliation without resetting balances.
- [x] Explicit verification through callbacks, strict verdicts, per-key cache and durable reconciliation without repeating effects. Opt-in reviewers consume the same budget and record an evaluation/justification reference; fixture evaluation in `evals/verifier-contract.json` with no paid models.
- [x] Recurring or proactive triggers separate from a turn's loop; disabled by default and without resetting an objective's budgets.
  - [x] Rust kernel for events, UTC date and intervals with coalescing, deduplication and durable claims/results under the root budget.
  - [x] Callback bindings, opt-in watcher and cancellation/parity tests of the triggers in npm/Python. Node → Python → Node reopening after a real process exit, without repeating the callback.

- [x] Gateway: tools found per turn (`search_knowledge` over HiveDB), specialists with a fixed list of tools, and one relay to a specialist when the coordinator is stuck. See `docs/gateway-agents.md`.
  - [ ] Rewrite the stored coordinator prompt, which still orders delegating first; add the code, API, audio and cron tools; choose «always delegate» from the app.

Acceptance: no delegation, MCP, review or retry path can bypass the root objective's limits.

## Phase 5 — Public distribution

- [x] Reduce copies through Rust handles, public alternatives and internal durable I/O in workers; measure exchange and local event-loop impact with history and concurrency. The explicit synchronous APIs are kept for compatibility; the measurement does not certify production performance.
  - [x] Owning handle for in-memory agents, turn rollback, context queries and explicit history export in npm/Python; reproducible measurement of bytes against the earlier bridge.
  - [x] Handles for durable sessions without full snapshots in the loop; workers for begin/resume/check/claim/advance/reject/commit, cancellation with join, guards and a reproducible measurement of the bridge with real HiveDB.
  - [x] Async factories of store/agent/objective and explicit alternatives for scopes, inspection, recovery, resolution, closing, plans and objective cancellation; guards and join with cleanup of late resources. See `docs/async-storage.md`.
  - [x] Migrate Objective/Trigger's internal checks/inspections and claims/finalizations to async paths, protect scopes from before the claim and measure a concurrent durable fixture with history in npm/Python. See `docs/objective-runtime.md`; the explicit synchronous constructors and methods may still block.
- Publish the engine crates and the npm/PyPI packages with coordinated versions. (Superseded: npm/Python and the crates are versioned independently; see the changelog.)
- Build and test Linux x64 GNU/musl and ARM64 GNU, macOS x64/ARM64 and Windows x64; produce optional npm packages and compatible wheels.
  - [x] npm selector and generator of optional per-platform packages, with no development binary inside the main package; coordinated version and build metadata.
  - [x] Local release build of both bindings and a first abi3 wheel installed in Python 3.10 and 3.15 environments without Rust/Bun on PATH.
  - [x] Current Linux x64 GNU rebuilt on November 10 on manylinux 2.28; seven isolated installations: Node 24/26 and Python 3.10/3.15 locally, Node 24 on Debian and Python 3.10/3.15 on clean manylinux. Async factories and durable accounting verified; source/artifact hashes in `evals/distribution-linux-x64-gnu.json`. It does not replace the matrix or installations from registries.
  - [x] Linux x64 musl built on musllinux 1.2 with a native musl compiler; four clean consumers pass (Node 24/26 on Alpine and Python 3.10/3.15 on musllinux). ELF, sources and Cargo notices verified; report `evals/distribution-linux-x64-musl.json`. The wheel includes libgcc_s and its attribution is pending separately.
  - [ ] Run the full matrix; GNU x64 does not certify musl, ARM64, macOS or Windows.
- Verify installation on clean machines without Rust or Bun; test Node >=24 and Python >=3.10 across the supported matrix.
- Add CI for build, parity, packaging and release; publish only artifacts that have passed their tests.
  - [x] Regression workflows and six-platform builds prepared and validated with actionlint; Node 24 minimum.
  - [x] Rust 1.95 verified on Linux x64 with a workspace/all-targets check and 14 handle/schema tests; a dedicated MSRV job prepared in CI. (The minimum is now Rust 1.100.)
  - [x] Offline inventory bound to Cargo.lock, texts with SHA-256/provenance and notices inside npm/wheel previews; reproducible check and blocking of generating incomplete public natives.
  - [ ] Close the five attribution/notice reviews recorded in `third_party/inventory.json`; the inventory is still marked incomplete.
    - OpenAI's MIT licence incorporated for the vendored tiktoken-rs code with an offline submodule/source chain; its pending review is narrowed to assets. 225 documents, without enabling publication.
  - [ ] Resolve the attribution and notices of the libgcc_s copied by Maturin into the musl wheel, with the APK package/hashes in `third_party/runtime-review.json`; this additional library is not covered by the Cargo inventory.
  - [ ] Run them in the target repository, complete licences and connect publication to the verified artifacts.
- Complete the getting-started guide for new installations and remove `private: true` from npm only when the binaries are ready. (Done with the 0.1.1 release.)

**Later close (the "finish the SDK" batch).** Done and tested on Linux x64: image transformations ([artifacts.md](docs/artifacts.md)); encrypted PDFs RC4/AES-128/AES-256 ([office.md](docs/office.md)); `Objective` cron triggers ([triggers.md](docs/triggers.md)); per-account login-failure limit ([rate-limits.md](docs/rate-limits.md)); opt-in WhatsApp QR, untested with a phone ([whatsapp-qr.md](docs/whatsapp-qr.md)); approvals through A2UI in the web chat, by text in the channels and with buttons in Slack ([policy.md](docs/policy.md), [channels.md](docs/channels.md)); login that hands its own token to non-owner users ([gateway-multiuser.md](docs/gateway-multiuser.md)); round-trip reasoning, NVIDIA switches, calls in text and orphan sanitizing ([providers.md](docs/providers.md)); `tools/list_changed` and refresh of MCP tools ([mcp.md](docs/mcp.md)); threads, slash commands and Slack buttons; and on the Rune desktop, approval, camera choice and hot-swapping of devices. **Still pending and declared:** everything that requires accounts, keys, models or decisions of yours (embeddable voice, `computer_use`, OCR, real WhatsApp QR), validation on six platforms and publication.

Acceptance: real installation of the built packages across the target matrix and all the criteria of the earlier phases. Do not replace or publish over the previous package implicitly.

# Functional parity with Hive TypeScript

The expansion is **incomplete**. The reference is the local SDK @johpaz/hive-sdk 0.7.3, pinned by hashes of 295 files and 33 entry points in [ts-reference.json](parity/ts-reference.json). The [capability matrix](parity/capabilities.json) distinguishes partial implementation, pending items and exclusions. No test count by itself is equivalent to completing a row.

## Scope decisions

One Rust engine and its own APIs in Rust, Node and Python are kept; import compatibility and migration of earlier data are not required. Project management, its entities, tools, context and project generation are excluded. Integrations and gateway are optional. Auxiliary Node/Bun processes will not be used to implement them; the bindings' runtimes and the Bun used to run the TS reference in tests are consumers/fixtures, not auxiliary implementations.

## Implemented in this expansion

- [Embedded secrets vault](embedded-secrets.md): authenticated encryption, CAS, tombstones and atomic rotation with host keys; only descriptive references in the catalog.
- [Native tools](native-tools.md): configurable files, allow-listed commands and web GET/search, with Rust executors and bindings. The web contracts that need sockets remain pending execution in an environment that allows loopback.
- [Multimodality](multimodal.md): image, audio and document attachments in user turns for OpenAI chat, Anthropic and Gemini, with explicit rejections, a fixed token allocation per attachment and durable history. Tested with deterministic providers; no execution against real APIs and no per-model capability check.
- [Providers](providers.md): a catalog of presets for the reference's 16 providers and wire profiles (tool-name normalization with an inverse map, schema adjustments, `tool_choice`, rejection of models without tools, session header). No retry without tools, by design; verified only with local servers.
- [Optional oracle](oracle.md): a client of the Jev/Kev decision protocol with strict validation, fail-open, cooldown and distrust, loaded as an auxiliary call into the root Objective. No loop planner; verified only with local servers.
- [Artifacts](artifacts.md): a per-tenant store with bytes on disk, SHA-256 verified on every read, explicit retention and `artifact_*` tools; image dimensions read from the header (PNG/JPEG/GIF/WebP). Image transformations (crop, rotate, mirror, fit, grayscale, PNG/JPEG/WebP, EXIF orientation; lossless WebP, no AVIF/HEIC). No delivery over HTTP/channels; verified only locally.
- [Office](office.md): reading and writing of DOCX, XLSX, PPTX and PDF text in the file sandbox (presentations with theme, master and layouts; PDF extracted and compared with poppler on PDFs from four producers), with a bounded ZIP container, strict XML and size/row/sheet/time limits; cross-checked with python-docx/openpyxl/python-pptx files and opened in LibreOffice. No comparison with the reference.
- [Queue administration, events and purge](durable-queue.md) and [the gateway's cron on the shared scheduler](native-scheduler.md): listing with filters, explicit retry, bulk cancellation, an atomic event log with cursor and purge of finished jobs; `cronJobs` remains the definition, the kernel the engine and `taskRuns` a derived view, with uncertain jobs that are never replayed.
- [Telegram, Discord, Slack and WhatsApp Cloud channels](channels.md) and [McpManager](mcp.md): native adapters with common rules (a mandatory allow list, at most once, secrets never exposed, generic errors to the chat, replies that cannot mention anyone on Discord/Slack) and a manager for several MCP servers with hot reload and explicit reconnection. **Only against fake / fixture servers**. [WhatsApp over QR](whatsapp-qr.md) (an unofficial client, a feature disabled by default) compiles and its filter is tested, but the real protocol has not been tested with a phone. **Tool approvals** through A2UI in the web chat, by text in the channels and with buttons in Slack, threads and slash commands in Slack, and per-user login ([policy.md](policy.md), [gateway-multiuser.md](gateway-multiuser.md)): against fake servers.
- [Policies and hooks](policy.md) and [multi-user gateway](gateway-multiuser.md): a native declarative policy (allow/deny/ask) with hooks and human approval (before the claim, fails closed), per-user tokens with a restricted surface, a per-user store/queue/scheduler and tenant isolation tested (REST, tasks, WebSocket); task administration with prior validation. Tested with scripted providers and users.
- [Provider resilience](resilience.md): opt-in retries only for requests that demonstrably were not processed (connection not opened, 429/503) with backoff and `Retry-After`, within the timeout and deadline, and a circuit breaker that fails without sending; nothing uncertain is repeated. Tested with scripted local servers, not real providers.
- [Objective cron triggers](triggers.md): a `Cron` variant of the shared calendar (IANA zone, six fields, DOM/DOW), a single claim of the most recent overdue occurrence with a bounded count of skipped ones, idempotency and durability of the other triggers; tested in Rust (with and without the feature), npm and Python.
- [Goal runner](goals.md): a durable plan → delegate → synthesize → review loop over the queue and the groups, with an idempotent and concurrent `tick`, bounded rounds, invalid plans/reviews that fail instead of being guessed, uncertain jobs that block without retry and cancellation; tested in Rust, npm and Python with hand-completed jobs, **with no real models**.
- [Obscura browser](obscura.md): the SDK's browser is Obscura (`obscura mcp` over stdio), with no Chromium or Playwright; 31 `obscura_*` tools (evaluate and cookies opt-in), `allowed_hosts` with a check of the final destination, session discard after timeout/cancellation/crash and skills that forbid other browsers. Tested against a fake MCP server **and against the real Obscura binary 0.2.4 and 0.2.7** (37 tools with identical schemas, real screenshots and PDF); **the SDK downloads the latest release** to `~/.hive/bin` if there is none, verifying its published SHA-256.

- [Durable queue and Rust pool](durable-queue.md): priority/FIFO, lanes, atomic idempotency, leases/fencing, safe retries, cancellation that waits for callbacks and a shared root budget. Bindings and an abrupt-exit Node → Python → Node test, without repeating the fixture's effect.

- [Specialist groups and durable synthesis](durable-delegation.md): stable sessions, atomic fan-out, a single fan-in, explicit uncertainty and tests tied to the exact result. Node/Python bindings and recovery across processes.
- [Gateway durable delegation](gateway-durable-delegation.md): individual and parallel queries with the Rust pool, a durable root per turn, narration and continuation of the parent checkpoint. A process crash without repeating inference validated with fixtures.
- [Embedded scheduler](native-scheduler.md): a Rust calendar shared with the gateway, dates/intervals/cron of five or six fields, atomic publishing, explicit misfires and optional Node/Python/Rust producers.
- An embedded catalog of ten entity types with shared schemas, tenant scopes, CAS, pagination, tombstones and recreation with an increasing revision. Async bindings over the existing store; it needs no HTTP.
- BM25 search for memory and capability discovery, with explicit limits and no inference.
- Native SKILL.md/YAML import, workflow metadata, file limits and rejection of duplicates/references to non-existent tools.
- Eight tools with Rust executors for memory and discovery. The Agent loop keeps control of budget/ledger.
- A Rust CDP client and bindings to navigate, evaluate scripts, click, type, extract and screenshot. It connects to an existing page; automatic launching and browser tools remain pending.
- MCP resources/prompts operations, also on servers without tools. The single-request policy, limits and absence of replay are kept.
- HiveAgents export in both bindings over the existing native adapter.
- A versioned patch primitive shared with the gateway's administration; the rest of its services still need extraction.
- Direct TS/Rust comparison tests for memory scenarios and skill parsing; a Node → Python → Node exchange test and CI checks of optional features.

Historical evidence of the first delivery, bound to its hashes: [parity-foundation.json](../evals/parity-foundation.json).

Evidence of the queue/pool expansion: [queue-extension.json](../evals/queue-extension.json).

Scheduler evidence: [scheduler-extension.json](../evals/scheduler-extension.json).

Vault and native tools evidence: [native-tools-secrets-extension.json](../evals/native-tools-secrets-extension.json). It includes web execution limits and Node/Python tests; it does not certify multimodality or complete the matrix.

Gateway/per-turn objectives evidence: [gateway-delegation-extension.json](../evals/gateway-delegation-extension.json).

Durable groups/tests evidence: [delegation-extension.json](../evals/delegation-extension.json).

Contracts and examples: [embedded services](embedded-services.md), [browser](native-browser.md).

## Validation and limits

The direct TS/Rust comparison passed for memory CRUD/upsert, isolation, whole-word search, deletion/recreation and metadata/body of a valid YAML skill. It does not compare timestamps, substring search, ranking, workflow execution, API compatibility or process shutdown. The TS memory fixture closes the database and exits explicitly because its import keeps native handles.

The new service tests and MCP stdio tests in Rust and the npm/Python binding tests pass with deterministic providers. The TypeScript declarations compile in strict mode. A workspace build, formatting and Clippy with all features/targets were run, with no warnings. The browser protocol tests passed in an initial run; repeating them depends on being able to open local sockets.

The complete regression is not certified in this sandbox. The Rust attempt stopped at anthropic_transport with EPERM when opening sockets. Node ran 164 tests with isolation disabled: 132 passed and 32 failed when listening on loopback; six new tests are among those that passed. The broad Python sweep hit socket restrictions and timed out; it is not counted as passed. The five new tests did pass on Python 3.10, with an external event-loop heartbeat to avoid the worker-notification blocking also observed with asyncio.to_thread without the SDK.

No tests have been made with remote accounts or providers and no real messages have been sent.

In the first delivery, regenerating the inventory was blocked by missing macOS archives and network restrictions. The current inventory check passes for Cargo.lock (429 dependencies and 282 unique documents), but keeps five packages pending review and the incomplete status. No publications have been enabled. (This is historical: see `third_party/` for the current state.)

## Reproduce

```bash
python3 scripts/build-dev.py
cargo test -p hive-agent-core --all-features --test services --test mcp --test browser --locked
node --test --test-isolation=none packages/npm/test/services.test.mjs packages/npm/test/mcp-catalog.test.mjs
PYTHONPATH=packages/python/python python3.10 -m unittest discover -s packages/python/tests -p test_services.py -v
PYTHONPATH=packages/python/python python3.10 -m unittest discover -s packages/python/tests -p test_mcp_catalog.py -v
PYTHONPATH=packages/python/python python3.10 tests/services-parity.py
python3 scripts/compare-ts-parity.py
python3 scripts/snapshot-ts-reference.py --check
```

The comparison requires the original TS checkout, Bun for that reference and its dependencies installed. --source lets you point to another checkout; --check requires it to match the agreed snapshot. Do not update the reference automatically on drift. The scenarios use temporary databases and read neither credentials nor the real profile.

## Work that remains pending

Complete the extraction of services, authorized resolution of secret references and key provisioning, an integrated compiler/context, adapted skill bundles, oracles (loop planner), remaining multimodality (per-model capabilities, media output, real execution; see multimodal.md), a complete provider catalog, the remaining MCP manager/hot reload/transports, a general bus and administration/reconciliation of groups/queue/pool, general proof packets and goal runner, complete scheduler administration/migration, the remaining tool catalog, Office, images/artifacts, native channels and a complete multi-tenant gateway, CLI and distribution validated on six platforms.

For WhatsApp QR, candidate Rust implementations were identified, among them [whatsapp-rust](https://docs.rs/whatsapp-rust/0.7.0/whatsapp_rust/). No dependency was added and linking/reconnection was not checked; WhatsApp Cloud will not be counted as a substitute. It is a pending capability, not a demonstrated impossibility.

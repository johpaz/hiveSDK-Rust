# How to test the SDK with the local project

## Goal and scope

Validate the new SDK with data/tasks of the local project, with new databases, a single coordinator and explicitly bounded spend. In this workspace the reference project is ../hive. Its UI, configuration, node_modules and existing databases are not modified.

There are three different stages:

1. **Installed consumer + local data, no spend:** available and tested with [the executable example](../examples/local-project-validation.mjs). It only reads name/version from the project's package.json and uses a deterministic provider.
2. **The same consumer with a real model:** ready to run once an endpoint/model/credentials and a budget are chosen. It has not been run here.
3. **Backend business flow:** needs a test adapter. Reading package.json does not prove that AgentService, channels or the whole application are integrated.

See [progress and pending items](progress-2026-11-10.md) for the delivery snapshot.

## 1. Prepare an independent consumer

Commands for bash on Linux x64, with node/npm of Node >=24 active. Use a new directory outside the project; do not run npm install inside Hive. There is no need to compile Rust or install Bun for this consumer.

```bash
export HIVE_SDK_ROOT='/home/johnpaez/Documentos/Agents/Hive/hiveSDK-Rust'
export HIVE_LOCAL_PROJECT='/home/johnpaez/Documentos/Agents/Hive/hive'
export HIVE_TEST_ROOT="$(mktemp -d /tmp/hive-sdk-local.XXXXXX)"
cd "$HIVE_TEST_ROOT"

node --version
node --input-type=module <<'JS'
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
assert.ok(Number(process.versions.node.split('.')[0]) >= 24);
assert.ok(process.platform === 'linux' && process.arch === 'x64');
writeFileSync('package.json', JSON.stringify({
  name: 'hive-sdk-local-validation', private: true, type: 'module'
}), { flag: 'wx' });
JS

export HIVE_NATIVE_SUFFIX="$(node -p "process.report.getReport().header.glibcVersionRuntime ? 'gnu' : 'musl'")"
npm install --offline --ignore-scripts --omit=optional --no-audit --no-fund \
  "$HIVE_SDK_ROOT/dist/npm/johpaz-hive-sdk-rust-0.1.0.tgz" \
  "$HIVE_SDK_ROOT/dist/npm/johpaz-hive-sdk-rust-linux-x64-$HIVE_NATIVE_SUFFIX-0.1.0.tgz"

cp "$HIVE_SDK_ROOT/examples/local-project-validation.mjs" "$HIVE_TEST_ROOT/validate.mjs"
```

The facade and the right binding are installed explicitly because they were not yet published when this procedure was written (the published packages can now be installed with `npm install @johpaz/hive-sdk-rust`). The import is resolved from the consumer's node_modules, without using the checkout's debug binding. On macOS, Windows or ARM64 this procedure is pending the binaries and validations of those platforms.

## 2. Run the first test with no spend

```bash
HIVE_VALIDATION_MODE=offline node "$HIVE_TEST_ROOT/validate.mjs"
```

Expected output:

```json
{"passed":true,"mode":"offline","report":"/tmp/hive-sdk-local.XXXXXX/run-XXXXXX/report.json"}
```

The real name of the directory varies. Each invocation creates a new run-*/db and report.json; it does not reuse or delete an earlier database. The tenant/agent/session identities belong to the test. The example rejects a HIVE_TEST_ROOT located inside the project being read.

The success criterion is:

- The installed package and native binding are loaded; version/path/hash are recorded.
- The tool leer_proyecto is executed exactly once, returning only the name/version of the configured manifest. It imports no modules and does not initialize Hive.
- Result completed, JSON equal to those fields and exactly two calls to the deterministic provider.
- A root budget with two calls/one tool; reopening of the Agent on the same store and keeping its response without another inference.
- passed=true and a process exit of 0. A failure produces a non-zero exit; if the flow got as far as opening its run directory, it saves its report.

In offline mode, input_tokens=2 and output_tokens=2 are synthetic values supplied by the fixture. They do not represent the project's tokens or a model's consumption. The reopening verified is that of the Agent within the same process; it is not a test of a crash/restart of the process or of recovery from uncertain effects.

Do not delete the indicated directory until you have reviewed the report. If you want to keep evidence after cleaning /tmp, copy report.json manually to a chosen results directory, together with the hashes of the artifacts used. The example also keeps its test database for diagnosis; there is no automatic cleanup of those results.

## 3. Test a real provider

The example supports an endpoint compatible with Chat Completions and tools. For native Anthropic/Gemini a case must be prepared using their specific classes and contracts; changing only the URL does not make them Chat Completions.

Configure in this shell or in a private file outside the project:

| Variable | Required value |
| --- | --- |
| HIVE_VALIDATION_MODEL | An explicit identifier of a model that supports tools and the chosen limits. |
| HIVE_PROVIDER_BASE_URL | HTTP(S) base of the compatible endpoint, including its /v1 prefix when applicable. |
| HIVE_PROVIDER_API_KEY | Only if that endpoint requires authentication. It is not retrieved from the existing Hive. |
| HIVE_OUTPUT_TOKEN_PARAMETER | max_completion_tokens by default; explicitly choose max_tokens if the endpoint requires that name. There is no fallback with another request. |

This stage sends the endpoint the test conversation, the tool definition and the name/version fields. Choose the model and endpoint first; there is no default model that could generate accidental spend. Credentials must not be put in the code, the reports or the command history. The example does not dump variables/headers and redacts the configured API key in the error message.

With the variables configured:

```bash
HIVE_VALIDATION_MODE=live node "$HIVE_TEST_ROOT/validate.mjs"
```

Optionally, Node 24 can read variables from a private file created by the operator:

```bash
HIVE_VALIDATION_MODE=live node --env-file=/private/path/hive-sdk-test.env "$HIVE_TEST_ROOT/validate.mjs"
```

The example's limits are:

| Control | Value |
| --- | --- |
| Model calls | 2, in Agent and Objective |
| Tool attempts | 1 |
| Output requested per call | 128 tokens |
| Aggregate output | 256 tokens |
| Reported input + output | 1024 tokens, checked according to the usage received |
| Time | 20 seconds per turn/objective; HTTP timeout of 10 seconds |
| Neutral context | 16384 bytes |

These are technical limits, not a guaranteed maximum in money. The provider must respect caps and report usage; input in bytes is not equivalent to its tokenizer. Choose an economic budget before calling and compare usage/cost with the provider. A model that does not follow the prompt, omits the tool, produces invalid JSON or exceeds limits fails acceptance; it is not asked to repair automatically and the endpoint/model is not changed to repeat.

Each command creates another objective with another budget. Repeating it manually may generate additional spend. The example does no test loops or provider retries. A network failure may leave consumption uncertain: keep its report/database and inspect before deciding on another call; see [checkpoints](checkpoints.md).

## 4. Connect a local backend flow

Hive declares Bun >=1.4.4 and its current service is in packages/core/src/agent/service.ts, with its agent-loop.ts. Direct compatibility of this SDK with Bun is not validated. For the pilot a separate Node >=24 process is proposed; this bridge is not yet implemented.

```mermaid
flowchart LR
  H[Hive backend test request] --> N[Node 24 process]
  N --> R[SDK and Rust engine]
  R --> P[Chosen provider]
  N --> T[Bounded business callback]
```

Procedure:

1. Choose a small, verifiable, read-only business operation. Prepare the inputs and expected result before invoking a model.
2. Create a backend/CLI test entry that sends a request to the Node consumer; stdout can return JSON with run_id, status, content, stop_reason, stats and elapsed_ms, leaving diagnostics on stderr. Credentials stay in the process configuration.
3. Register domain callbacks or local test endpoints as tools with an explicit JSON Schema. Their dependencies and data must be test ones; do not import Hive's global bootstrap/index to read an isolated datum.
4. Use a single Agent as coordinator, under one Objective per task. Avoid nesting the previous agent loop inside a tool: its calls would not automatically fall within the same Rust budget. Reviewers, summaries, delegation and triggers stay disabled in the first case.
5. Save the result with the same evidence structure and check it against the expected result. Enable other tasks only after that test passes.

This is not an import change or a migration of the previous database. Do not run bun run dev for this pilot: in the local project that script builds the UI and starts the whole flow. The actual incorporation into the backend will be done in a later change, with that concrete test entry.

## 5. Acceptance matrix before expanding use

The first row has been executed; the following ones describe the acceptance work still missing in the real integration.

| Case | What to check |
| --- | --- |
| Offline consumer of the manifest | completed; correct data; two simulated calls; one tool; reopened history. Executed on Node 24. |
| The same case with a real model | The same result/effect, measurable usage, latency and budget respected. Pending. |
| Read-only business task | Result validated with test data and without the UI/earlier databases. Adapter pending. |
| Intentional limit | Reduce the budget of a separate case; no call/effect outside the limit. Do not repair by automatically restarting another objective. |
| Cancellation/provider error | Stop new dispatches, keep known state and flag uncertainty. Do not retry by default. |
| Persistence after a real restart | Reopen a database created by the SDK, same IDs/configuration, callbacks registered again and durable usage preserved. The initial example does not implement this restart. |
| Tool with an external effect | Expose execution_id as an idempotency key in the integration and reconcile an uncertain result before continuing. Do not enable writes in the first case. |
| Concurrency | Distinct agents/sessions, the same root budget when they share a task and CAS rejection before duplicating effects. |

The SDK's tests already cover controls of this kind with fixtures; that does not replace testing the project's real callbacks and services. See [validation](validation.md), [budgets](budgets.md) and the [async API](async-storage.md).

## 6. Evidence we must keep

The example's report.json includes the SDK version, the hash/path of the installed binding, the Node version, mode/model, policies, lifecycle events, result/stats, Objective, tool effects, latency and reopening. In live mode it records the endpoint's origin without credentials, not its full URL.

If a step fails, the result or snapshot may be missing; keep the database for inspection. The example's IDs are tenant local-validation, Objective project-metadata, agent project-reader and session metadata. Do not resume by creating another objective for the same uncertain effect. A configuration error before creating run-* generates no report.

For each real task add: a case identifier, a controlled input, the expected criterion/result, the version of the data and of the model, the acceptance result, errors/stops and the estimated/billed cost when available. Distinguish reported, estimated and fictitious tokens. Also record any auxiliary summary/verification call and its effect on quality.

The baseline must be the minimal run that solves the task. Compare candidates on the same inputs/model, changing one policy at a time. Do not claim savings from lowering calls if the rate of correct tasks also drops. The criterion to extend the pilot is a correct result and observable/bounded spend, with no duplicated effects or unnecessary continuations.

## Python as an alternative consumer

The current Hive backend makes Node the pilot's initial path. To check the local wheel separately, from a shell with Python >=3.10 use exactly one file:

```bash
# Linux x64 GNU:
python3.10 "$HIVE_SDK_ROOT/scripts/test-python-install.py" \
  "$HIVE_SDK_ROOT/dist/wheels/johpaz_hive_sdk_rust-0.1.0-cp310-abi3-manylinux_2_28_x86_64.whl"

# Alpine/musl: run in that environment, with its specific wheel:
# python3.10 "$HIVE_SDK_ROOT/scripts/test-python-install.py" \
#   "$HIVE_SDK_ROOT/dist/wheels/johpaz_hive_sdk_rust-0.1.0-cp310-abi3-musllinux_1_2_x86_64.whl"
```

The helper creates a temporary venv and installs without indexes/dependencies; it runs the smoke test with -I and without PYTHONPATH. It verifies factories, tools, HiveDB and budgets, but it does not connect Python to the Hive backend or make real model calls. To use Python in a business task, its equivalent adapter with Agent/Tool and the same acceptance matrix will be needed.

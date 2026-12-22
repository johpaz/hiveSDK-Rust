# MCP tools

The MCP client lives in Rust and shares its implementation between npm and Python. It supports stdio and Streamable HTTP for the `2025-11-25` (default) and `2025-06-18` revisions. The revision is chosen explicitly; there is no fallback and no declared support for the 2026 revision.

## npm

```javascript
import { Agent, McpClient } from '../packages/npm/index.mjs';

const mcp = await McpClient.connect({
  command: 'my-mcp-server', args: [],
  env: { SERVICE_TOKEN: process.env.SERVICE_TOKEN },
});
// Alternative: McpClient.connect({ transport: 'http',
//   url: 'https://service.example/mcp', headers: { Authorization: 'Bearer …' } });
const agent = new Agent({ model: 'my-model', provider,
  tools: mcp.tools({ prefix: 'service_', names: ['search'] }) });
try { console.log(await agent.run('Find the document')); }
finally { agent.close(); await mcp.close(); }
```

`provider` is a provider configured by the application. `catalog` returns a copy of the remote definitions. `info` exposes the handshake result, including the server's instructions; these are not added to the prompt automatically.

## Python

```python
from hive_sdk import Agent, McpClient

async with await McpClient.connect(command='my-mcp-server') as mcp:
    agent = Agent(model='my-model', provider=provider,
                  tools=mcp.tools(prefix='service_', names=['search']))
    try:
        result = await agent.run('Find the document')
    finally:
        agent.close()
```

HTTP uses `await McpClient.connect(transport='http', url=..., headers=...)`. It does not install servers; stdio runs the command directly, without a shell. It only inherits basic environment variables; pass credentials explicitly in `env`. The process configuration, headers and credentials are not stored in the agent's checkpoint.

## Budget and uncertain results

Adapted tools go through the engine's validation and attempt budget, like any local tool. Paginated discovery happens once on connecting, not on every inference. Input and output schemas are compiled in Rust, without downloading references. The catalog stays fixed for the duration of the connection; changing it requires reconnecting and building another agent configuration.

An MCP `isError` result and a confirmed JSON-RPC error response are known errors. A result that violates `outputSchema` is returned as a structured error with the received result. These cases allow continuing within the remaining budget.

A timeout, cancellation, or a lost or malformed response after dispatch produces `McpOperationUncertain`, derived from `ToolOperationUncertain`. The agent keeps the tool's durable claim, closes the connection and does not call the model again. Reconnecting does not repeat the operation. Review the external effect and use [explicit reconciliation](checkpoints.md) before resuming. Closing a socket or process does not prove that a remote effect was undone.

The metadata `_meta["hive/context"]` includes `run_id`, `execution_id` and `tool_call_id` when they exist. The server can use it to implement idempotency. The SDK does not guarantee exactly one external execution.

## Limits and transport

Defaults: a 30-second timeout per operation, 8 MiB per message/response, 256 tools, 16 pages and 128 incoming messages per operation. npm options: `timeoutMs`, `maxMessageBytes`, `maxTools`, `maxPages`, `maxMessages`, `protocolVersion`; Python uses their snake_case equivalents. A connection allows one active call; another concurrent call fails before dispatching.

HTTP supports JSON and SSE, sessions through `Mcp-Session-Id`, a version header and a best-effort DELETE on close. It does not follow redirects, repeat requests, renew authentication or replace lost sessions. It does not open a background GET stream. Ping is answered; sampling, elicitation and roots are rejected. Linked resources are not retrieved and media content is not interpreted. Remote annotations grant no permissions.

Stdio closes and reaps the direct child process. It does not promise to terminate all its descendants. Server notifications do not alter the registered catalog.

The scope corresponds to [Streamable HTTP 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) and to the [initialization lifecycle](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle), with the limitations above.

## Several servers and hot reload: `McpManager`

`McpManager` (Rust, npm and Python) keeps a set of named servers and **reconciles** it with the desired set without restarting the application:

```javascript
const manager = new McpManager();
const report = await manager.apply({
  docs:   { command: 'docs-server', args: [] },
  search: { transport: 'http', url: 'https://service.example/mcp', headers: { Authorization: 'Bearer …' } },
  old:    { command: 'other', enabled: false },       // in the set, not connected
});
// report: { added, removed, restarted, unchanged, disabled, failed: { name: reason } }
const agent = new Agent({ model, provider, tools: manager.tools() });   // names <server>__<tool>
await manager.apply(newSet, { drainMs: 5000 });                          // reload
```

Python: `McpManager()` with `await manager.apply({'docs': {'command': ...}}, drain_ms=5000)`, `manager.tools()`, `manager.status`, `await manager.reconnect(name)` and `async with`.

- **`apply` receives the complete set.** Servers with the **same config and alive** are left as they are (same process); new or changed ones are connected **in parallel**; those no longer present are closed. The result is published **all at once**: whoever reads `status`/`catalog` never sees a half-applied set.
- **An invalid set changes nothing** (a name outside `1..64` letters, digits, `_`, `-` or containing `__`; a config that is not an object; an `enabled` that is not a boolean; more than 64 servers). **A server that fails to connect is reported in `failed`** and the others are unaffected; its state is `failed` with the reason.
- **Nothing reconnects or retries on its own.** A call that ends uncertain closes its server (the usual single-request policy): it becomes `closed`, later calls fail **without sending anything** with `MCP_SERVER_UNAVAILABLE … reconnect it`, and only `reconnect(name)` or the next `apply` (which restarts whatever is closed or failed even if its config did not change) opens a new session **for future calls**; the uncertain call is not repeated. The remaining servers are not touched.
- **`drainMs`**: before closing a removed client, it waits up to that deadline for the call in progress to finish; with no wait (0), that call is left uncertain as in any close.
- **Tools:** `tools()` returns those of the connected servers named `<server>__<tool>` (no collisions between servers). It is a snapshot: a tool that still exists keeps working after a reload (the call looks the server up when it runs and fails with a clear reason if it is gone), but **new tools require calling `tools()` again and a new Agent**; a running Agent is not updated.
- `status` lists `{name, state: connected|failed|disabled|closed, tools, error, config_hash, server}`; `catalog` lists the connected tools.

Validation: `tests/mcp_manager.rs` (6 tests with the stdio fixture server: a parallel set and names, a reload that keeps the process of what is unchanged and restarts what changed, an invalid set with no effects, a downed server that does not affect others and recovers when the config is fixed, an uncertain call with no resend plus `reconnect`/`apply`, disabled servers, and `drainMs` with a slow call that finishes versus one that is cut), and 2 tests in npm (including an Agent using the tools) and 2 in Python. **It was only tested with the fixture server over stdio**; with real MCP servers and HTTP, only what was already tested for `McpClient` applies. There is no observation of `tools/list_changed` and no reconnection with backoff: these are decisions, not hidden pending items (see above).

## Tool list changes (`tools/list_changed`)

An MCP server can change its tools while connected and announce it with `notifications/tools/list_changed`.

- **Detect.** The client has no background reader (it reads inside each exchange), so a notice is **seen with the next response**, not the instant it happens. `McpClient.toolsChanged` / `tools_changed` reports it, and the `McpManager` status carries `tools_changed` per server. It works over stdio and HTTP.
- **Refresh.** `client.refreshTools()` / `refresh_tools()` (and `manager.refreshTools(name)` / `refresh_tools`) lists all pages again with the same limits and validations of the connection and **adopts the new list**: it returns `{added, removed, changed}` by name (`changed`: another description or input schema). It can be called without a prior notice, to list now. It clears the indicator **before** listing, so a change announced during the listing is not lost. It cannot be refreshed with a call in progress (`client already has an active request`; it is not mixed with it on the same connection), with the client closed or with a disconnected server; a server without tools returns an empty diff. A protocol failure while listing closes the client like any other uncertain exchange.
- **What an Agent sees.** The catalog (`catalog`, `tools()`) uses the new list; **an `Agent` already created keeps the tools it was created with**: a run's tool set is part of what the policy and budgets evaluated, so it does not change midway. The next `Agent` or the next run to be created sees it. A call in progress continues with the tool it started with.

**Validation:** `tests/mcp.rs` (a notice seen with the response that carries it, a catalog that does not change by itself, the `added/removed/changed` diff, a new tool that can be invoked, a cleared indicator, no interleaving with a slow call, a closed client, a server without tools) with a `mutating` mode of the stdio test server, and the same through npm and Python, with client and with manager. **Not tested:** the notice over HTTP against a real server and several servers changing at once.

## Classic SSE transport (`transport: 'sse'`)

This is the HTTP+SSE transport that predates Streamable HTTP; n8n's *MCP Server Trigger*, for example, speaks it.
A `GET` is opened that returns a `text/event-stream` flow whose first event (`endpoint`) tells which URL to
`POST` to; responses arrive over that same flow as `message` events.

- `McpClient.connect({ transport: 'sse', url, headers })` / `McpClient.connect(transport='sse', url=...)`, and the same in `McpManager.apply`. The default revision is `2025-03-26`; `2024-11-05`, `2025-03-26`, `2025-06-18` and `2025-11-25` are accepted and the server may answer with any of them.
- The message endpoint must be at the **same origin** (scheme, host and port) as the flow and carry no credentials in the URL; otherwise it is rejected before anything is sent (not even headers). No redirects.
- The response must be 2xx with `text/event-stream`, and the `endpoint` event must arrive within `timeout_ms`.
- Keep-alive comments, unknown events, multi-line `data:`, LF and CRLF are handled, with the same byte and message limits as the other transports.
- A server `ping` is answered by `POST`; other server requests receive `-32601`; `tools/list_changed` is detected as on the other transports.
- No retries: a rejected `POST` or a flow that ends while a call is in progress leaves the result **uncertain** and closes the client.

Verified with fake servers (Rust, npm, Python) and, read-only (connection + `tools/list`), against two real n8n servers.

## Gateway: HiveDB servers (`mcpServers`)

`hive-gateway-rust` connects the enabled rows of `mcpServers` (`{id, name, enabled, transport, url, headers?}`)
with an `McpManager` and keeps them up to date every few seconds: a change in the rows is applied on its own, and a
downed or closed server is retried every 30 s (the manager alone does not reconnect).

- `GET /api/mcp/servers` shows the real state (`connected`, `connecting`, `disconnected`, `error`) and the listed tools. URLs are shown without secrets.
- Only `sse` and `http` are connected. A `stdio` row is marked as an error: connecting it would run a command chosen by whoever can write the row.
- Tools are offered **only to the coordinator** (depth 0) as `mcp_<server>__<tool>`; specialists do not receive MCP tools (theirs is the fixed list described in [gateway agents](gateway-agents.md)). Names that cannot be a safe function name (spaces, more than 64 characters) are omitted.
- Each call goes through the same tool policy and approvals as any other (`docs/policy.md`). The default policy is *allow*; for tools with effects (sending email, creating or cancelling events) an `ask` rule is recommended, for example on `mcp_email__sendEmail`.
- A call runs only once. If the connection drops while it runs, the model receives `MCP_OPERATION_UNCERTAIN` (it does not repeat it without checking) even if the server reconnects afterwards.

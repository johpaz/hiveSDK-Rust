# Provider catalog and wire profiles

A **preset** names a hosted provider and fills in its protocol, base URL and profile; a **profile** (`OpenAiProfile`) groups the few body settings an OpenAI-compatible provider needs. Everything is optional: the earlier configuration (`openai_compatible`, `anthropic`, `gemini`, `hiveagents` with `base_url`) keeps working the same and, without a profile, produces exactly the same body as before.

```js
new PresetProvider('deepseek', { apiKey })                      // the preset's URL and profile
new PresetProvider('openrouter', { apiKey, baseUrl: proxyUrl })  // whatever you pass wins over the preset
```

```python
PresetProvider('kimi', api_key=key, profile={'parallel_tool_calls': False, 'tool_choice': 'auto'})
```

In Rust: `NativeProvider::from_json(r#"{"preset":"groq","api_key":"…"}"#)`; `OpenAiCompatible::with_profile(config, profile)` without a preset. `provider::presets()` lists the catalog. A configuration key that already exists wins over the preset (for example `base_url` towards a proxy); a `kind` incompatible with the preset fails.

## Presets

| id | protocol | base URL | profile |
| --- | --- | --- | --- |
| `openai` | OpenAI chat | `https://api.openai.com/v1` | common |
| `anthropic` | Anthropic Messages | `https://api.anthropic.com/v1` | — |
| `gemini` | Gemini | `https://generativelanguage.googleapis.com/v1beta` | — |
| `groq` | OpenAI chat | `https://api.groq.com/openai/v1` | common |
| `mistral` | OpenAI chat | `https://api.mistral.ai/v1` | common + remove `additionalProperties:false` |
| `openrouter` | OpenAI chat | `https://openrouter.ai/api/v1` | common + no tools: `deepseek/deepseek-r1:free` and `-r1`/`/r1` models |
| `deepseek` | OpenAI chat | `https://api.deepseek.com/v1` | common + no tools: `deepseek-reasoner`, `deepseek/deepseek-r1:free` and `-r1`/`/r1` |
| `kimi` | OpenAI chat | `https://api.moonshot.ai/v1` | common + `parallel_tool_calls:false` |
| `nvidia` | OpenAI chat | `https://integrate.api.nvidia.com/v1` | common |
| `qwen` | OpenAI chat | `https://dashscope-intl.aliyuncs.com/compatible-mode/v1` | common |
| `minimax` | OpenAI chat | `https://api.minimaxi.com/v1` | common |
| `opencode-go` | OpenAI chat | `https://opencode.ai/zen/go/v1` | common + session header `x-opencode-session` and `User-Agent` |
| `hiveagents` | OpenAI chat | `https://llm.hiveagents.io/v1` | `ensure_array_items`, `tool_choice:auto` (no name normalization) |
| `z-ai` | OpenAI chat | `https://api.z.ai/api/paas/v4` | common |
| `modelscope` | OpenAI chat | `https://api-inference.modelscope.ai/v1` | common |
| `ollama` | OpenAI chat, or native `/api/chat` (`kind: ollama`) | `http://localhost:11434/v1` | common |

*Common* = `normalize_tool_names`, `ensure_array_items`, `tool_choice:"auto"`. `modelscope` uses `.ai`, not `.cn`: they are platforms with different accounts and tokens.

## What each setting does

- **`normalize_tool_names`**: names that do not satisfy `[a-zA-Z0-9_-]{1,64}` are rewritten (each invalid character becomes `__`, runs of `__` are collapsed, `_` is prepended if it does not start with a letter or `_`, and it is cut to 64). The tools, the history's calls and the final response use the inverse map, so the engine always sees the original name. Two distinct names that collide after normalizing fail **before** sending. When streaming, the `tool_call_delta` fragments keep the wire name; only the complete response is returned already with the original name.
- **`ensure_array_items`**: adds `items: {}` to every `{"type":"array"}` schema lacking it (some validators require it).
- **`strip_additional_properties`**: removes `additionalProperties:false` at any depth (a *property* named that is kept).
- **`parallel_tool_calls`, `tool_choice`**: sent only if the request carries tools.
- **`no_tool_models`, `no_tool_r1_models`**: a model without tool support is **rejected** with `INVALID_INPUT` before anything is sent if the request carries tools; without tools there is no restriction.
- **`session_header`, `user_agent`**: the header carries a 32-hex identifier generated per provider instance (stable across calls, different between instances, never derived from user data). Headers the host sets with `with_headers` take priority.

## Deliberate divergences from the TypeScript reference

- **No retry without tools** (`retryWithoutToolsOnCodes`): resending with another request changes the semantics and contradicts the SDK's policy of not retrying with another request. A 400/422 is returned as an error.
- **Models without tools**: the reference silently omits the tools; here the request is rejected.
- **Ollama** has two paths: its OpenAI-compatible endpoint (`/v1`, the preset above) and the **native protocol** `kind: "ollama"` (see "Native Ollama"). The gateway uses the native one.
- **`hiveagents`** as a preset is the OpenAI-compatible HiveAgents cloud; the existing `kind: "hiveagents"` remains the managed local backend.
- The SDK does not send `temperature`, so there is no fixed-temperature rule for Kimi.

## Reasoning, text calls and orphaned history

- **Round-trip `reasoning_content`.** The response of a reasoning model (`reasoning_content`, also when streaming) is kept in `provider_state` (`{"provider":"reasoning","content":…}`, persisted with the message). **`round_trip_reasoning`** resends it with the assistant message and its calls: active on `deepseek` and `kimi`. In every other profile it is **removed** from the body (they never see it). It only travels through OpenAI-compatible providers: Anthropic and Gemini still reject another provider's state.
- **Thinking switches (NVIDIA).** `thinking: true` + `thinking_kwargs` (the `nvidia` preset carries the reference's verified table: `glm` → `enable_thinking`+`clear_thinking:false`; `minimax` → `thinking_mode:"enabled"`; `kimi`/`deepseek` → `thinking:true`; `qwen`/`qwq` → `enable_thinking`) add `chat_template_kwargs` according to the model (case-insensitive; the first rule wins). **Off by default** and families not in the table (Nemotron already reasons) **receive nothing**, because a key its template does not accept breaks the call. `{"preset":"nvidia","profile":{"thinking":true}}` is enough: the caller's profile now **merges** key by key with the preset's (before it replaced it whole; its keys still win).
- **Tool calls written as text** (`text_tool_calls`, active on `ollama`, off elsewhere). If the response carries no real calls, `<tool_call>{…}</tool_call>` blocks or a response that is just that JSON (in a code fence or as a list) are read. Only a call to **a tool of that request** with arguments shaped as an object (or a JSON string) counts; everything else, including JSON that is not a call, stays as text. What was converted is removed from the text. It is optional because a model that only *quotes* a call must not execute it.
- **Orphaned history.** Before sending, the OpenAI body is cleaned: a `tool` message without its preceding call is dropped (a window or compaction may leave it loose), a call without a response is removed (and the message, if no text remains) and a repeated response is sent once. **Only the request**: the stored history does not change, and a complete one comes out identical.

## Not implemented (still pending)

Retry without tools remains unimplemented on purpose.

## Evidence

`crates/hive-core/tests/provider_profiles.rs` (10 tests against a local server: catalog and configuration validation, normalization and inverse map with the reference's rules, collisions, schema adjustments, `tool_choice`/parallelism, rejection of models without tools, session header, streaming) and one test per binding. **It was not run against any real provider**: the URLs and quirks come from the local reference and have not been verified live.

## Native Ollama (`kind: "ollama"`)

`POST {base_url}/chat` (`base_url` ends in `/api`, for example `http://localhost:11434/api`), with NDJSON when streaming. It exists because it is the path that gives what the compatible endpoint does not: **`num_ctx`** (without it Ollama trims the prompt to its default window, which is very small, and does not warn), `keep_alive`, `think` and structured output as a simple schema.

```json
{ "kind": "ollama", "base_url": "http://localhost:11434/api", "num_ctx": 16384, "keep_alive": "10m", "think": false }
```

- **Images** as base64 in the user message; URLs, audio and documents are **rejected** rather than dropped. The model's `thinking` text is neither kept nor resent.
- **Tool calls** complete (not in fragments); servers that give them no id get one here, unique within the conversation. A tool's result is sent with `tool_name`.
- **A cut-off response** (`done_reason: length`), a stream that ends before `done`, an error line or broken JSON is an error, never a partial response; the server's error text is not reproduced.
- `api_key` is optional (only for hosted Ollama); it accepts `resilience`; the input budget uses the same framing as OpenAI.
- **Gateway:** an `ollama` provider in HiveDB uses the native protocol. `http://host:11434`, `…/v1` and `…/api` name the same server, and the model's context window (`context_window` or the provider's `num_ctx`) is explicitly requested as `num_ctx`.
- **Verified** with a fake server (6 tests), through the gateway, and against a **real Ollama (0.40) with a local model**: a response, streaming and a tool call with its result (`crates/hive-core/tests/ollama_live.rs`, opt-in with `HIVE_TEST_OLLAMA_MODEL`; use it with a local model, not a `:cloud` one, which would send the prompts to a remote service). It was not tested with hosted Ollama or with images.

## Output cap derived from the context window

If a request does not set `max_output_tokens`, the provider uses: the configured `default_max_output_tokens`; otherwise **15% of `context_window`** (the part Hive reserves for the answer), between 1 and 32,768 (`derive_output_cap`); with no window, the usual value (4096 on Anthropic, Gemini and Ollama; on OpenAI-compatible none is sent). It is a `context_window` field of the provider configuration (on Ollama, the window actually requested, `num_ctx`, takes priority over `context_window`, because an output cannot exceed it); the core ships no window catalog, so the host supplies it. A limit set by the request, or the configured value, always wins, and a window or limit of 0 is rejected when the provider is created. The gateway already set the cap on each request; this is for those who use the SDK directly. Tested with fake servers on the four protocols (`tests/derived_output.rs`).

### Where the window comes from in the gateway

The gateway takes the context from the **model's row in HiveDB** (`models.context_window`) and passes it to the provider, of whatever type (Anthropic, Gemini, OpenAI-compatible, Ollama or HiveAgents); so the derived output cap and Ollama's `num_ctx` come from what is stored, not from a fixed value. A `num_ctx` on the *provider's* row is an explicit operator limit: never above what the model supports. For **Ollama** the model's window is requested **up to 32,768** tokens: a model may support 262,144, but requesting it whole reserves memory for a cache of that size, which a local machine usually lacks; whoever wants more sets it in the provider's `num_ctx`. A model row without `context_window` (many in the catalog lack it) requests nothing: Ollama would use its default window and the other providers, the usual cap. Tested with fake servers for the four types and the four Ollama cases.

### How `context_window` is filled in HiveDB

1. **Reviewed catalog** (`catalog-2026-11.json`): each model the SDK knows carries its window, and it is merged at start-up **without overwriting** a value the row already has (what the operator chose rules). The five active NVIDIA models that lacked it were filled with values found in documentation and model cards: Nemotron 3 Nano Omni 262,144 (NVIDIA), MiniMax M3.1 Flash 1,000,000 (Alibaba Cloud), and Nemotron 3.5 Super VL and GLM-5.3 Flash 1,000,000 (aggregators only: no official document at hand). **Nemotron 3.5 Bolt E4B has sources that disagree (64K and 130K): 65,536 was stored, the safe value (it never requests more than it supports), with a note; it should be confirmed.**
2. **Synchronization** (`POST /api/providers/{id}/sync-models`): reads the window from the provider's listing when it carries it (`context_window`, `context_length` or `inputTokenLimit`: OpenRouter, Gemini…). **Ollama** does not give it in `/api/tags`, so `/api/show` is now requested for each model (up to 200) and the first `*.context_length` of `model_info` is taken; a model that cannot be shown is left as is and the synchronization does not fail.
3. What no listing or catalog carries (NVIDIA, for example) must be written by hand in the model's row.

State in the real database after applying it (with a prior backup): **all 94 enabled or active chat models have a window** (before it was missing on Ollama, Gemini and five NVIDIA ones).

## Update the models from the provider itself

`POST /api/providers/{id}/sync-models` queries the active provider's listing and stores what it **declares** for each model, inventing nothing:

- **Context window:** `context_window`, `context_length`, `inputTokenLimit`, `max_input_tokens`, `max_context_length`, `max_model_len` or `top_provider.context_length`. A `0` stored earlier (the TypeScript Hive writes it for what it does not know) is treated as unknown and filled in; an already-set window is not overwritten.
- **Capabilities:** those the provider declares (Anthropic, Mistral, OpenRouter's supported parameters) are **added** to those already there; none is ever removed.
- **Type:** on Gemini it comes from the generation methods (`bidiGenerateContent` = realtime, `embedContent` = embedding, `predict` = image, a name with `tts` = voice).
- **Price:** only if the provider publishes it (OpenRouter); it never replaces the owner's.
- **Retired:** a model the provider no longer lists is marked `unlisted: true`; it is not deleted or turned off (agents may point at it) and it is unmarked if it returns. An empty list, or that of a provider that mounts models on demand (`hiveagents`, `kitten`), marks nothing.
- **Hive Agents:** it offers one chat model, the one in the bundled catalog (`only_these_chat_models`). The others are removed on start and a sync does not bring them back; agents that used one move to it. Voices stay. A model in a provider's `retired` list goes the same way.
- New models from a synchronization stay as `source: "discovered"`: the TypeScript Hive does not delete them at start-up (it does delete the `catalog` ones).

Checked against the real active providers (listings only, without calling any model): on NVIDIA it marked `unlisted` exactly the retired models we already knew (`kimi-k3`, `deepseek-v4-flash-0731`, `nemotron-3-super-120b-a12b`, `glm-5.3`). **A provider listing a model does not guarantee it works**: of 23 LLMs listed by NVIDIA, 11 answered a real call and several returned 404 "Function not found for account", 500 or timed out.

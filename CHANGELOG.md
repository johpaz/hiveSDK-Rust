# Changelog

## Unreleased

## npm and Python 0.1.6 (2026-12-29)

- **Gateway, connectors: 49 more remote MCP connectors** (78 in total), among them Windsor.ai, Klaviyo, Brevo, Metricool, Typeform, WordPress.com, GitLab, Square and Make, with a new category «ventas» (Attio, Close, Apollo). Payments, databases, feature flags and Buildkite always ask for confirmation.
- **Gateway, connectors: the OAuth `resource` is the one the server declares** (RFC 9728) when it covers the MCP URL, instead of always the URL.

## Crate hive-gateway-rust 0.1.12 (2026-12-29)

- **Gateway, video studio: the script tells the topic whole.** The writer plans the story first (question, answer, points with how to do them, example, conclusion) following a guide, `src/video/guion.md`, which the chat agent also gets when it creates a reel. If sentences do not fit, scenes are left over or the words fill less than 80 % of the time, the model is asked once to correct it. A long sentence takes seconds from scenes that have them to spare, and the last scene is never the one dropped.
- **Gateway: WhatsApp by QR is included by default** (feature `whatsapp-qr`; `--no-default-features` leaves it out). It is still an unofficial client that may get a number suspended: the person decides, and a client must tell them before linking (`docs/whatsapp-qr.md`). Its `wacore-libsignal` dependency declares MIT but carries AGPL-3.0-only file headers: who redistributes a binary should weigh it, or build with `--no-default-features`.
- **Gateway, video studio: the person's voice follows the lips sound by sound.** In «sync» the voice is compared with Gemini's speech in the same clip and stretched continuously, without cuts, to go with it. It needs no «Forced Alignment» permission in the ElevenLabs key; fitting by phrases is only the fallback.
- **Gateway, video studio: only the character speaks.** The clip and its picture are told who speaks, and that anybody else is a silent extra: a script about «the teacher» no longer makes Gemini invent a person who says the line with the voice of another. The script writer names the characters by their name, and the same character added twice counts as one.
- **Gateway, video studio: the subtitles of an ElevenLabs narration use the times that come with the voice,** and the last one of a scene no longer piles up with the first one of the next.

## Crate hive-gateway-rust 0.1.11 (2026-12-28)

- **Gateway, video studio: a slow model can finish the script.** Writing was cut at 3 minutes with `TIMEOUT`, although the model was still working. Now it is only given up after 3 minutes without a word (20 minutes in all), and the person is told in plain words.

## Crate hive-gateway-rust 0.1.10 (2026-12-28)

- **Gateway, video studio: the person's voice is no longer cut word by word.** In «sync» it is fitted to the lips by whole phrases, cut only in its own pauses, at one speed per phrase (0.88x–1.12x). The subtitles follow the voice that is heard.
- **Gateway, video studio: «voice first» (`voice_settings.mode: "lips"`).** The voice is generated whole and HeyGen redoes the mouth of the clip through the HyperFrames CLI, on the person's own sign-in (7 credits of their plan per second; `cost.lips_credits`). If it cannot, the same voice is fitted by phrases.
- **Gateway, video studio: the log says when ElevenLabs could not time the words,** and why. A key without «Forced Alignment» left the voice on guessed times with no notice.
- **Gateway, video studio: a character created with its own voice settings keeps them.** They were replaced by the default ones.
- **Gateway, video studio: the loudness of a reel is one gain, measured first,** instead of two passes that rode the level of the voice.

## Crate hive-gateway-rust 0.1.9 (2026-12-28)

- **Gateway: an attachment of more than about 750 KB no longer cuts the app's chat.** The connection took messages of up to 1 MB while the app lets a person attach 10 MB; both now agree.

## Crates hive-agent-core 0.1.6 and hive-gateway-rust 0.1.8 (2026-12-28)

- **HiveAgents: one chat model, Qwen4 35B (Q6), with a 500,000 context and pictures.** The other chat models leave the list on start and a sync does not bring them back; agents that used one move to it. Voices stay. Its row is switched on once: later changes by the person are kept.
- **A model that calls a tool it was not given no longer ends the turn.** The tool never runs; the model gets `UNKNOWN_TOOL` as its result and can correct itself. Before, it was a protocol error (`SPEC.md`).
- **Gateway: a specialist can use the exact sums it is offered.** `calculate`, `fs_query_table` and `fs_extract_text` were offered to specialists that do not name them in their list, but calling one ended the turn.
- **`retry_bad_gateway`:** an opt-in to also repeat an HTTP 502 (`docs/resilience.md`). The gateway uses it for every provider but HiveAgents.
- **NVIDIA models checked again.** The four it retired (Muse Glimmer 30B, Mistral Large 4, Gemma 4 31B, GPT-OSS 20B) leave the list and their agents move to Nemotron 3.5 Super VL. Inkling 2 Mini is added; Nemotron 3 Ultra and 3.5 Bolt, which did not answer, are switched off once unless an agent uses them.
- **HiveAgents: a model is mounted with its picture reader.** When Hive loads a model it also asks for the projector in the model's own folder; before, it was mounted for text only.

## npm and Python 0.1.5 (2026-12-28)

- **Gateway binaries 0.1.7.** The ones attached to this release are `hive-gateway-rust` 0.1.7: pictures in the app's chat, the channel's vision model and retries when a provider is down. The details are in the next section.
- **npm and Python: same engine, no API changes.** They are now built with Rust 1.101.0.

## Crate hive-gateway-rust 0.1.7 (2026-12-28)

- **Gateway: the vision model chosen in a channel always reads its pictures,** also when the chat model can see. If it fails, a chat model that can see gets the picture itself. With none chosen, nothing changes.
- **Gateway: a provider that is down for a moment is tried again.** With a 503, a 429 or no connection, which ran nothing, the request is repeated up to twice, a few seconds apart (HiveAgents keeps its own handling). If it still fails the person is told in plain words, and the output limit is only named when the request itself was refused.
- **Gateway: pictures attached in the app's chat are seen.** They were only saved as a file with no reader; now they go to the chat model if it can see, or are described by the channel's vision model (`vision_model_id`), as in the other channels. Up to 5 MB, and with no need for a work folder.

## Crates hive-agent-core 0.1.5 and hive-gateway-rust 0.1.6 (2026-12-23)

The rules of the relay to a specialist move from the gateway to `hive-agent-core` (`relay`), so that other hosts can use them. The gateway behaves as before.

## npm and Python 0.1.4 (2026-12-23)

- **`relayState` (npm).** The rules the gateway uses to let an agent work alone and offer a specialist only when it is stuck, for hosts that delegate by themselves: from the steps of the turn it says whether to show the delegation tool, what to tell the model and what goes with the specialist's task. The gateway behaves as before; the rules now live in `hive-agent-core` (`relay`). See `docs/gateway-agents.md`.

## Crates hive-agent-core 0.1.4 and hive-gateway-rust 0.1.5 (2026-12-23)

The security changes and fixes listed under npm and Python 0.1.3 below: the tool policy, `fs_*` and `command_run` ones are in `hive-agent-core`; the ones about the gateway are in `hive-gateway-rust`.

## npm and Python 0.1.3 (2026-12-23)

### Security

- **Tool policy: paths are compared as the tools resolve them.** A `deny` or `ask` rule about `secret/` could be dodged with `./secret/k`. It now also covers `fs_grep` searches that start above the path. See `docs/policy.md`.
- **Gateway without a password: only this computer is served.** Requests with a non-loopback `Host` or through a proxy get a 403 (DNS rebinding); webhooks and OAuth callbacks are not affected. Set a password before publishing it behind a proxy.

### Fixed

- **The gateway no longer exits when it cannot accept a connection** (for example, with no file descriptors left), and serves at most 512 at once.
- **`fs_write`, `fs_edit` and the other tools that replace files keep their permissions** (Unix).
- **`command_run` keeps the output already read** when a descendant holds the pipes open; before, it came back empty. On Unix, a timeout or cancellation ends the program's whole process group.

## npm and Python 0.1.2 (2026-12-23)

- **Engine 0.1.3.** The packages carry `hive-agent-core` 0.1.3; its changes are in the next section. The gateway binaries attached to this release are `hive-gateway-rust` 0.1.4.
- **Third-party notices** brought up to date with the new dependencies.

## Crates hive-agent-core 0.1.3 and hive-gateway-rust 0.1.4 (2026-12-23)

**When upgrading from 0.1.2:** `ToolsConfig` has a new `browser` field and `ComputerPolicy` a new `screen` field, so code that builds them listing every field must add them. `ScriptedDesktop` (test desktop) replaces `size` and `screenshot` with `monitors` and `capture`. `hive-gateway-rust` 0.1.3 compiles unchanged with this engine.

### Agents that find their tools, and specialists as a relay

See `docs/gateway-agents.md`.

- **Tools per turn.** The coordinator starts each turn with the basic tools and finds the rest with `search_knowledge`, over an index in HiveDB. What it finds is available at once, for that turn only. With 8 tools or fewer all of them are shown.
- **Specialists with tools.** Catalog specialists work with the fixed list of their record (`fs_*`, `web_*`, `browser_*`, `office_*`, `a2ui_*`, Google); before, all but the Google ones could only answer with text. Those with none of their tools in this version are not offered.
- **A specialist takes over when the coordinator is stuck.** The gateway detects it from the steps of the turn (repeated failures, the same action with the same result, empty searches, too many steps) and offers a specialist, who receives what was already done. One relay per request. Calls the person refused do not count. The earlier behaviour stays available with `"mode": "always"` on `task_delegate`.
- **A specialist that reaches its limit no longer ends the coordinator's turn.**
- **Exact sums.** `calculate` (always at hand), `fs_query_table` (filter, remove repeats, group and total CSV, TSV, Excel and JSON) and `fs_extract_text` (join pieces of files), with exact decimals and no model calls. What they cannot read with certainty is said in `notes`.
- **New instructions for the coordinator** (`coordinator.md`), five times shorter and only about tools that exist. They replace those shipped by the first Hive, recognised by their hash, at startup; the previous ones are kept in `system_prompt_previous` and instructions edited by the person are never touched.
- **Excel headers that do not match the data are an error.** `office_write_xlsx` used to leave the column empty and report success. With rows given as arrays it ignored `headers`; now they are the first row.
- **New tools:** files in the agent's folder (`fs_*`), web search and reading (`web_search`, `web_fetch`), creating Word, Excel, PowerPoint and PDF (`office_write_*`) and notes of the conversation (`save_note`).

### Conversations

- **Context per turn.** Each turn carries the latest 15 texts, up to 3 older messages that HiveDB finds relevant and the notes. Earlier tool results are not sent again.
- **Changing the settings no longer blocks a conversation:** it goes on with the current model, tools and prompt (`SessionStore::reconfigure`, `DurableEngineHandle::reconfigure`).
- **A refusal by the provider no longer blocks it either**, and the chat shows the reason.

### Guides

- **Rust guide** (`docs/getting-started-rust.md`, in Spanish) with two runnable examples: `agent` and `durable_agent`.

### Computer and browser

- **The person's own browser** (`browser_*`), in a visible window with a Hive profile. See `docs/user-browser.md`.
- **Computer use:** choice of monitor at its native resolution, taking and giving back control, and an automatic pause when the person uses the mouse or keyboard. See `docs/computer-use.md`.

## npm and Python 0.1.1 (2026-12-16)

- **HiveDB from crates.io.** The engine uses the published `hivedb-core` and `hivedb-index` 0.7.3 instead of a git commit.
- **Rust 1.100 as the minimum** to build from source (those crates require it). The prebuilt npm and PyPI packages do not need it.
- **Third-party notices** brought up to date with the new dependencies (`THIRD_PARTY_NOTICES.txt` and inventory in the packages).
- The npm and Python packages are versioned separately from the Rust crates: from now on their versions do not have to match.

## 0.1.3

### Voice and images per channel

Only `hive-gateway-rust` changes; `hive-agent-core` stays at 0.1.2.

- **Voice on channels.** Telegram, Discord, Slack and WhatsApp (Cloud and QR) transcribe the voice notes and audio they receive and, depending on the channel, answer with audio. Providers with an adapter: OpenAI, Groq, HiveAgents (and custom providers with `base_url`), Gemini, ElevenLabs and Kitten (voice only). With no model chosen, the system default is used and, if there is none either, the first enabled one that works.
- **Per-channel configuration.** Each channel stores `stt_model_id`, `tts_model_id`, `tts_voice_id`, `voice_reply` (`when_voice`, `always`, `off`), `vision_model_id` and `image_model_id` in its `channel:<id>:config` secret; `"none"` turns that use off. `GET /api/channels` returns those choices under `voice`, and `POST /api/channels/<id>/reconnect` with only those keys merges them without asking for the credentials again.
- **App chat.** `POST /api/voice/transcribe` (`{audio, mime}` in base64 → `{ok, text}`) and `POST /api/voice/speak` (`{text}` → `{ok, audio, mime}`), with the `webchat` channel.
- **Playable audio.** WAV replies (HiveAgents, Groq) are converted to MP3 with `ffmpeg` before being sent to the channels; Telegram receives them as a voice note. Without `ffmpeg` the WAV is sent.
- **Clean text for speech.** Markdown formatting, tables, links, images, code, emojis and symbols are not read aloud; `%` is spoken as "percent".
- **HiveAgents.** Voices are read from the root and from `engines` (kokoro and qwen3-tts) with language, accent and gender; a chosen voice is spoken with its own engine and, if it cannot be generated, the user is told instead of another voice being used.
- **Images.** `image_generate` now also works with OpenAI, HiveAgents and Gemini (besides NVIDIA); a channel can choose its image model and its image-reading (vision) model.
- **Documentation:** "Voice and images per channel" in `docs/channels.md`.

## 0.1.2

### Connectors, runs and language

Ported from the `hive` app 1.2.6 and 1.2.7.

- **Connectors.** A catalog of 29 remote MCP connectors with OAuth (RFC 9728/8414 discovery, dynamic registration as a public client and PKCE S256) plus the 3 Google ones. Routes `GET /api/connectors`, `POST /api/connectors/<id>/connect|disconnect`, `PUT /api/connectors/<id>/confirm` and the public `GET /api/connectors/oauth/callback|ticket`. Tokens are encrypted in the secrets store; the connector is created disabled and enabled when authorization finishes. Confirmation of write tools (`writes`, `always`, `never`; `always` by default for money and infrastructure). The coordinator uses them through `connector_search` and `connector_call`.
- **Runs.** `GET /api/runs`, `/api/runs/stats` and `/api/runs/<id>`, with the same JSON as the TypeScript gateway. The gateway stores every turn in `agentRuns`, `traces` and `tasks`. `running` runs from a previous start-up become `interrupted`. For now all are stored as `chat` and `tokens_used` stays at 0.
- **Language.** The coordinator's and the specialists' prompts include the profile's name, language and time zone, with the rule to reply in that language.

## 0.1.1

### Images, local voice with Kitten and visible files

Ported from the `hive` app 1.2.0.

- **Create images.** An `image_generate` tool for the coordinator only, while an image model is chosen and ready (type `image`, a provider with an adapter — today NVIDIA, FLUX.2 Klein 4B and FLUX.1 Schnell — and its key stored). The image is delivered to the app chat (a message with `image` and `imageMimeType`) or to the channel as a file, and is saved with the reply. It only creates new images: NVIDIA's hosted endpoint does not edit your own photos. Global setting `system_settings/image_model` (the same document the TypeScript gateway uses): `GET`/`PUT /api/multimodal/image-model` and `POST /api/models/<id>/default` with `purpose:"image"`.
- **Visible folder.** What Hive creates for the person is saved in the agent's working folder or, without one, in `~/Hive` (`HIVE_OUTPUT_DIR`): `imagenes/`, with readable names that never overwrite a file. The record goes in the `artifacts` collection with the same shape the TypeScript gateway uses. `GET /api/artifacts/<id>/download` delivers the bytes (non-admin users can only reach their own) and the server can now answer with binary bodies.
- **History with images.** `images_json` is stored with the reply; `GET /api/chat/history` returns `image` and `imageMimeType`, and on the next turn the model sees the `artifact_id` of what was already delivered (so "send it to me" does not regenerate the image).
- **Local voice: Kitten TTS 2 Mini replaces Piper.** A persistent Python worker (`127.0.0.1`, token through the environment, exits when its input closes) that installs in the background with a SHA-256 check, or from the official sources with `uv` if the release does not yet carry the package. Routes: `GET status|voices`, `POST start|install|stop|speak`; `speak` returns `{ok, audio, mime}` with the WAV in base64. It starts on its own if already installed. `models`, `models/download`, `logs` and `config` are removed.
- **Migration.** When the profile is opened, whatever is missing is added (the `kitten` provider, its model, the `image_generate` row) without overwriting anything, and Piper is retired: its models, provider and setting disappear and channels that spoke through it move to Kitten.
- **Catalog:** NVIDIA image models, `scribe_v2` and the `kitten` provider.

### Native Google

Ported from the `hive` app 1.2.0.

- **Google account.** With `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` (optional: `GOOGLE_SCOPES=gmail,calendar`, `GOOGLE_REDIRECT_URI`; use an OAuth client of type "Desktop app", which accepts any loopback port) the gateway offers "Continue with Google" and the connection of Gmail, Calendar and Drive. One flow (code with PKCE) and one redirect (`/api/google/oauth/callback`); the purpose travels in the `state`. Signing in with Google only accepts the already-linked account (`google_sub`) from an authenticated session: it never registers anyone. Linking Google does not enable sign-in: only a password does, so an open installation keeps opening the same way; the app that asked for it receives its token.
- **Routes.** `GET /api/google/status`, `POST /api/google/connect` (`{services?, external?}` → `{url, ticket}`) and `POST /api/google/disconnect`, with a session. Public: `GET /api/google/oauth/callback` (called by the browser; shows a closing page), `GET /api/google/ticket?id=` and `POST /api/auth/google/start-external` (loopback only). `GET /api/auth/status` adds `hasPassword`, `googleConfigured` and `googleLogin`. The gateway **does not open the browser**: it returns the URL and the app opens it.
- **Tokens** are encrypted in HiveDB's secrets store (`google:tokens:<user>`), refreshed automatically (one refresh at a time; a revoked refresh token disconnects the account) and revoked at Google on disconnect.
- **21 tools** (Gmail 13, Calendar 5 with `gcal_freebusy`, Drive 3) **for the coordinator**, only those of the connected services (this gateway's specialists only answer in text, so there are no Google specialists to enable). Sending, replying, forwarding, deleting drafts or labels, and creating, moving or deleting events with guests return `needs_confirmation` until repeated with `confirmed=true`; organizing mail is reversible and does not ask for it; permanent deletion of mail does not exist. Downloads go to `descargas/` (visible folder) and attachments are sent from own artifacts.
- **Tool rows.** All 21 exist in the tool list (category `google`) and are enabled or disabled with the connection; enabling a `google_*` agent without a connection returns 409.

**Limits:** tested with simulated servers and workers (Google, NVIDIA, Kitten); no tests against the real services. Gmail and Drive permissions are restricted: in production they require Google's app verification.

### Attachments: read them, edit them and return them

Ported from the `hive` app 1.1.6, adapted to the gateway's security model (opt-in, with sandbox and approvals).

- **Agent folder.** A document received on any channel is saved in `adjuntos/<date>/` inside the working folder the user configures for the agent. The agent gets a notice with name, type, path and the tool that opens it. Without a configured folder, the gateway explains it in the chat and does not offer the document tools.
- **Input channels:** Telegram (20 MB cap of the bot API), Discord, Slack (download with the bot token), WhatsApp Cloud API and the app chat (up to 10 MB inline over the WebSocket). General limit of 50 MB. If the download fails, the person is told why and the model is not run.
- **`send_file`:** returns the corrected file over the same channel: Telegram (`sendDocument`), Discord, Slack (external upload), WhatsApp Cloud (media upload and document message) and the app chat (a downloadable card through `GET /api/documents/download`, 25 MB cap). It only sends to chats and numbers on the allow list. WhatsApp over QR does not support it yet.
- **In-place editing** (`office_edit_docx`, `office_edit_xlsx`, `office_edit_pptx`): they change the XML without rebuilding the file, keep styles, tables, images and charts, and save a `_corregido` copy without overwriting the original. In Excel `<dimension>` is extended, `calcChain` is removed and a recalculation is requested on opening.
- **Reading:** `office_read_pdf` with a 40,000-character cap and `next_page` to continue (a scanned PDF is flagged as such, without OCR); `office_read_pptx` reads in the presentation's real order, with notes.
- **Live reasoning:** `ModelEvent::ReasoningDelta` reaches the client as a `reasoning` frame (OpenAI-compatible providers only for now).
- **Image analyzer model**, global and independent of the chat model: when the conversation's model cannot see images, the chosen one describes them (what they are, visible text and what is relevant) and the agent receives that text; up to 4 per message. Routes `GET`/`PUT /api/multimodal/analyzer` (empty ids turn it off); it only accepts models with vision, a key and an active provider. Choosing it is the authorization to send it images. Without an analyzer the usual notice stays. If an image cannot be analyzed, the agent receives the reason.
- **Live reasoning** also on Ollama (`thinking`) and Gemini (`thought` summaries, when the model sends them).
- **2024 edition** of the workspace.

### Known limits

- One attachment per message; no OCR for scanned PDFs. The Rust apps do not yet have an analyzer selector (only the route).
- WhatsApp over QR neither receives nor sends documents.
- Live reasoning is pending on Anthropic; Gemini does not send it until the request asks for `includeThoughts`.
- Tested with simulated servers; no tests against real Telegram, Discord, Slack or Meta.

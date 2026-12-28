# Native gateway channels

The gateway connects one channel for each active `channels` row whose configuration (secret, `channel:{id}:config`) is complete; channels start, restart or stop on their own when the row or the secret changes (or when calling `POST /api/channels/{id}/reconnect`, which applies it instantly). **There are adapters for Telegram, Discord, Slack and WhatsApp Cloud**; WhatsApp QR is still pending (see below).

> Messages quoted in «guillemets» are the gateway's literal user-facing strings, which are in Spanish; the English gloss follows in parentheses where it helps.

## Common rules (`channels.rs`)

They are shared by all the channels, because a bot can be reached by anyone who finds it:

- **A mandatory allow list.** Only the listed chats/channels are answered; a channel without a list **does not start** (and never opens a connection) and its status says why. Everything else is dropped without a reply and without reaching the model, as are messages from other bots and from the bot itself.
- **At most once.** No user message is run twice (with its tools): Telegram saves the offset before handling messages, Slack acknowledges each envelope before handling it and discards those already seen, and Discord does not resume sessions (what was sent while the connection was down is lost, not repeated).
- **Secrets never appear** in statuses, errors or logs; network errors are reported without a URL. **Error text does not reach the chat**: the chat only receives «No pude completar la respuesta. Inténtalo de nuevo.» ("I couldn't complete the answer. Try again.")
- **Turns run as the channel's owner** (`channels.user_id`, or the owner) through the same durable controller as the web chat: the budget, isolation between users and the tool policy all apply (with nobody to ask for approval, an `ask` is denied when the time limit expires). The conversation is `{user}/{channel}/{chat}`; the web chat's history and list do **not** show them (they only see `webchat` threads).
- A message while there is an active turn in that chat receives «Sigo trabajando en tu mensaje anterior» ("I'm still working on your previous message"); long replies are split (max. 8 messages), preferably at line breaks and without cutting characters.
- Retries with backoff (2 s up to 30 s) on network failures; authentication failures are **fatal**: they are shown in the status and not retried until the configuration changes. Live status: `{status: connecting|connected|error|disconnected, error}`.
- Configurable URLs (`api_base`, `gateway_url`) only if safe (https/wss; http/ws only towards localhost) and without credentials.

## Approvals by text

When the policy asks for approval (`ask`) during a channel's turn, the chat receives the question as text and its next exact «sí»/«no» ("yes"/"no") resolves it (see [policy.md](policy.md)). Tested end to end with a fake Telegram (a question with reason and arguments, a reminder on any other phrase, a stranger who does not decide, approve and deny, cleanup) and with the common logic (`ask_agent`) for Discord, Slack, WhatsApp Cloud and WhatsApp QR, whose adapters only pass their send function.

## Scheduled tasks towards the channels

A scheduled task runs with nobody in front of it, so its result ended up in a conversation nobody reads. With `channel` in the task's definition, **the result is delivered in addition to the active channels** so the run is not lost:

| `channel` | Destination |
|---|---|
| `all` | **All active channels** of the task's owner (Telegram, Discord, Slack and WhatsApp) |
| `telegram` · `discord` · `slack` · `whatsapp` · `whatsapp_qr` | Only the active channels of that type |
| `auto` · `webchat` · absent | Only the task's conversation (as before) |

- **What counts as "active":** the `channels` row of the task's **same owner**, `enabled` and `active`, with a usable configuration. A disabled channel, or one belonging to another user, **never receives anything**.
- **Who is written to:** each destination on its allow list (Telegram chats, Discord/Slack channels, WhatsApp numbers), **up to 50 per channel and delivery**. The same destinations that can already talk to the agent; Discord and Slack with mentions neutralized.
- **What is sent:** `⏰ <task name>` and the agent's reply. **If the run fails or ends uncertain, a notice is also sent** («La tarea programada «X» no se pudo completar. Revisa su historial antes de repetirla.» — "The scheduled task 'X' could not be completed. Check its history before repeating it."), with no internal error text.
- **A channel that fails does not stop the others, and nothing is retried** (a retry could deliver twice). The run is **always saved** (result, conversation and history); `taskRuns` includes `delivery: {target, sent: [{channel, type, destinations}], failed: [{channel, type, error}]}`, without secrets. With no active channel of the requested type the run completes and the report says so.
- It is chosen when **creating or editing** the task (`POST/PATCH /api/cron`, which validates the value).
- **WhatsApp:** outside the 24 h customer-service window it only accepts approved templates, so a send started by a task may be rejected; it is recorded as a failure of that channel. There are no templates.

## Voice and images per channel

Each channel (Telegram, Discord, Slack, WhatsApp Cloud) understands voice notes, replies with audio and reads and creates images with **the models the person enabled**, whatever the provider. A model is only used while it is enabled, its provider is enabled and active and it has a key (local Kitten voice needs no key, but it must be running). Otherwise the channel says so in words («El proveedor X de la transcripción no está activo…» — "Transcription provider X is not active…") and keeps working with text.

**Which model a channel uses**, in this order: the channel's own configuration (secret `channel:{id}:config`) and, if it says nothing, the system default (`POST /api/models/{id}/default` with `stt`, `tts`, `vision` or `image`).

| Channel key | Effect |
|---|---|
| `stt_model_id` | Model that transcribes incoming voice notes (`"none"` turns it off in that channel) |
| `tts_model_id`, `tts_voice_id` | Model and voice used to reply with audio (`"none"` turns it off) |
| `voice_reply` | `"when_voice"` (default: replies with audio only to a voice note), `"always"` or `"off"` |
| `vision_model_id` | The model that reads the pictures of this channel, even if the chat model can see too. If it fails, a chat model that can see gets the picture itself |
| `image_model_id` | Model `image_generate` uses to create images in that channel (`"none"` disables them) |

**Adapters** (`speech.rs`, `images.rs`):

| Provider | Transcribe | Speak | Create images |
|---|---|---|---|
| OpenAI, Groq, HiveAgents and custom providers with `base_url` | `/audio/transcriptions` | `/audio/speech` (MP3; WAV on Groq and HiveAgents) | OpenAI and HiveAgents: `/images/generations` |
| Gemini | `generateContent` with audio | `generateContent` with audio output (PCM → WAV) | `generateContent` with image output and aspect ratio |
| ElevenLabs | Scribe (`/v1/speech-to-text`) | `text-to-speech` (MP3) | — |
| Kitten (local) | — | WAV | — |
| NVIDIA | — | — | FLUX (earlier adapter) |
| Qwen, MiniMax, Mistral, Anthropic | **no adapter**: the channel says Hive does not support it yet | | |

- **Incoming voice notes:** Telegram (`voice` and `audio`), WhatsApp (`audio`), and Discord and Slack audio files. They are downloaded with the same controls as images (trusted hosts, a maximum size of 20 MB), transcribed, and the agent receives the text marked as «(nota de voz)» ("(voice note)"). If it is not understood or there is no model, the person is told and the agent is not called.
- **Spoken reply:** the **text always goes out too**. Only a reply of up to 1,500 characters is spoken (without code or Markdown symbols); a longer one is sent only in writing, because a half-spoken reply is of no use. Telegram and WhatsApp send it as a voice note when the format is MP3 and as a file when it is WAV (they do not play it as a note); Discord and Slack upload it as an audio file.
- **Images:** the ones that arrive were already read (the conversation's model sees them or the analyzer describes them); `image_generate` now works with any provider in the table and is offered while there is a system or channel model that works.
- **Declared limits:** WhatsApp QR does not use voice yet (only the official API). Image editing still does not exist. The adapters are checked against fake local servers with each API's documented format, **not against the real services** (there are no keys in the tests): the first real voice note per provider is the pending validation.

## Telegram

A bot using *long polling* (`getUpdates` / `sendMessage`). Configuration (stored as a secret, never in the row):

```json
{ "bot_token": "123456:ABC…", "allowed_chat_ids": [42, -1001234567890], "poll_timeout_s": 25, "api_base": "https://api.telegram.org" }
```

`bot_token` and `allowed_chat_ids` are mandatory; `poll_timeout_s` 1–50 (25 by default); `api_base` only for bridges or tests (https, or http only towards localhost, without credentials).

**Security rules, because a bot can be reached by anyone who finds it:**

- **Only the chats in `allowed_chat_ids` are answered.** The list is mandatory: a channel without it **does not start** and its status says why. The other chats —and messages from other bots— are dropped without a reply and without reaching the model.
- **At most once.** The `getUpdates` offset is saved **before** handling the messages (`channelState/{channel}`): a failure may lose a message, but it **never runs the same user message twice** (and its tools). On restart it continues from the saved offset.
- **The token never appears** in statuses, errors or logs: network errors are reported without its URL and a 401 is shown as «Telegram rechazó el bot_token» ("Telegram rejected the bot_token").
- **Error text is not sent to the chat.** If the model or the gateway fails, the chat receives «No pude completar la respuesta. Inténtalo de nuevo.»; the detail is left for the operator.
- Network retries with backoff (2 s up to 30 s); a 409 (another process using the bot) is shown as an error status.

**How it replies:** each allowed chat is a conversation `{user}/telegram/{chat}` of the channel's owner (`channels.user_id`, or the owner), with channel `telegram` (the web chat's history and list do **not** show them: they only see `webchat` threads); the turn runs through the same durable controller as the web chat, so **the budget, isolation between users and the tool policy apply**. A chat's messages are handled one at a time (if another arrives while there is an active turn, the reply is «Sigo trabajando en tu mensaje anterior»). Long replies are split into messages of up to 4096 characters (max. 8), preferably at line breaks, without cutting characters. With nobody connected to ask for approval, an `ask` of the tool policy is denied when the time limit expires.

**Status:** `GET /api/channels/…/status` returns `{status: connecting|connected|error|disconnected, error}` live.

### Validation

`telegram.rs` (configuration validation with 11 invalid cases, splitting of replies) and, with a **fake Telegram API server** plus the model's fake provider, three gateway tests: only the allowed chat reaches the model and receives the reply (a stranger and a bot do not); the thread stays under the user with channel `telegram`; the offset advances and is saved; a second message is a second turn; disabling the channel stops the polling; a channel without an allow list never polls; a model failure gives a generic apology with no 429 or token; it resumes from the saved offset; and a rejected token is reported without showing it.

**Honest scope:** tested **only against a fake server**, never against real Telegram or with a bot account; real behaviour (Telegram's rate limits, message formatting, edited messages, media, groups with mentions, commands) is not verified. Text only: photos, audio and documents are ignored. There is no webhook (only long polling). One bot per process: if two processes poll the same bot, Telegram answers 409.

## Discord

A bot on the WebSocket gateway (`wss://gateway.discord.gg`). Configuration:

```json
{ "bot_token": "…", "allowed_channel_ids": ["123456789012345678"] }
```

The ids go **as text** (they are too large for JSON numbers). It works with server channels and direct messages. The bot's **privileged "Message Content" intent** must be enabled in the developer portal; without it Discord sends empty content in server channels and the bot has nothing to answer (close code 4014 is shown as an error with that hint).

Connection: Hello → Identify (intents `GUILD_MESSAGES | DIRECT_MESSAGES | MESSAGE_CONTENT`) → heartbeats with the last sequence number; **if the server does not acknowledge a heartbeat, the connection is considered a zombie and is replaced**; it also reconnects if Discord asks (op 7/9) or the connection is lost. Close codes **4004** (token rejected), **4013/4014** (intents) and 4010–4012 are fatal. Only normal messages from people (not from bots, webhooks, itself, or system messages). **Replies carry `allowed_mentions: {parse: []}`: nothing the model writes can mention `@everyone`, a role or a person.** A 429 when replying is waited out once (up to 5 s). Messages of up to 2000 characters.

## Slack

Socket Mode: the app opens the WebSocket itself (no webhook needs to be exposed). Configuration:

```json
{ "bot_token": "xoxb-…", "app_token": "xapp-…", "allowed_channel_ids": ["D0123ABCD", "C0456EFGH"] }
```

`app_token` (with `connections:write`) opens the connection (`apps.connections.open`); `bot_token` sends (`chat.postMessage`). Each envelope is **acknowledged before handling it**, including the ones that are ignored, and `event_id`s already seen are discarded, so a redelivery does not run the same message twice. Only messages from people (`message` without a subtype: bots, edits, deletions and other events are ignored). Slack asks to reconnect regularly (`disconnect`): it just does so. Authentication errors (`invalid_auth`, `token_revoked`, `account_inactive`, `missing_scope`…) are fatal; the rest are retried. **Markers that notify (`<!channel>`, `<!here>`, `<@user>`, `<#channel>`) are neutralized before sending**, so a reply cannot alert anyone; links keep working.

### Validation (all three)

Per channel: configuration validation (11, 11 and 9 invalid cases) and gateway tests against **fake protocol servers** plus the model's fake provider. Telegram: see above. Discord (fake WebSocket + REST): identify with token and intents, heartbeats, only the allowed channel reaches the model and is answered with an empty `allowed_mentions` (strangers, other bots, itself, system messages and empty content do not), thread under the user with channel `discord` and 404 in the web history, reconnection after a lost connection, replacement of a connection with no heartbeat acknowledgement, a 429 retried once (a single reply arrives), fatal closes 4004 and 4014 without retry, and with no allow list it never connects. Slack (fake Socket Mode + Web API): app token to open and bot token to send, **all 7 envelopes acknowledged** (including the ignored ones), redelivery discarded, only the allowed DM is answered, reconnection on request, `invalid_auth` and `token_revoked` without retry or token in the status, a transient error retried and recovered, and with no list it never connects.

**Delivery of scheduled tasks** (above): tested against the four fake servers at once, with a disabled channel and another belonging to another user that never receive anything, the failure notice without internals, an unreachable channel not preventing the others, and with no active channels.

**Honest scope:** **only against fake servers**, never against real Discord, Slack or Telegram or with bot accounts; real behaviour (rate limits, formats, Slack threads, commands, media, Discord session resumption, delivery retries) is not verified. Text only. Slack replies in the channel (not in threads) and Discord does not write "is typing…".


### Threads, slash commands and approval buttons

- **Threads.** A message written inside a thread is answered **in that thread** (`thread_ts`); one outside a thread, in the channel. The thread identifier is only forwarded if it is a Slack timestamp (digits and a dot, max. 32); anything else is ignored. The conversation remains the channel's.
- **Slash command** (`/hive <question>`, the one you configure in the Slack app with Socket Mode). The `slash_commands` envelope is **acknowledged before processing it**, repeats are discarded by `envelope_id`, and the reply goes through its `response_url` (`response_type: in_channel`, in chunks). Only channels on the allow list (a stranger gets no reply at all, as with messages); an empty command receives, only for whoever wrote it, a usage hint. **It only posts to `https://hooks.slack.com/…`** (or to this machine, for tests): a `response_url` of another host is ignored without touching the network or the model.
- **Approval buttons.** If a policy asks to approve a tool (see [policy.md](policy.md)), the question arrives with **Aprobar** and **Denegar** ("Approve" and "Deny") (Block Kit; the text goes as `plain_text`, never as markup, and the buttons only carry the approval's id). The `interactive` envelope is acknowledged and resolved in the gateway: only the button of **the question that channel has pending** counts, from an allowed channel; an old, foreign or repeated one decides nothing. On deciding, the message is **replaced** (`replace_original`) with «Aprobado. Continúo.» / «Denegado.» ("Approved. Continuing." / "Denied.") so it cannot be pressed twice. Typing «sí»/«no» still works. As with text, **anyone in an allowed channel can press them**: the channel is the trust boundary.

**Validation:** a fake Slack with Socket Mode, `response_url` and buttons: threads (with and without `thread_ts`, and an invalid identifier), command (reply, repeated, empty, stranger, foreign `response_url`, no url) with all envelopes acknowledged, and buttons (approve and deny, an old button/from another channel/unknown action, message replacement and a second press). **Not tested:** with a real Slack app, nor Block Kit size limits beyond the trimming to 2900 characters.

## WhatsApp Cloud

The official WhatsApp Business API, through a **webhook**: Meta calls `GET/POST /webhook/whatsapp/{channel id}`. A `channels` row of type `whatsapp` and a secret configuration:

```json
{ "access_token": "EAAB…", "phone_number_id": "1055…", "app_secret": "…", "verify_token": "…", "allowed_numbers": ["+57 300 111 2222"] }
```

The first four and `allowed_numbers` are mandatory (numbers are normalized to digits with the country prefix). That URL in Meta, with the `verify_token`, completes the subscription; replies go out through `POST {api_base}/{phone_number_id}/messages`.

**The gateway listens only on localhost**, so the operator must expose **that single route** over HTTPS (reverse proxy or tunnel); nothing else needs to be opened. It is the **only route served before the bearer token** and therefore carries its own protection:

- **Every POST request must be signed.** `X-Hub-Signature-256` is verified as an HMAC-SHA256 of the exact body with the `app_secret`, in constant time; without a signature or with a wrong one (a different secret, an altered body, a broken format) it is a **401 and the body is not even interpreted**. That is why `app_secret` is mandatory: without it unsigned webhooks would be accepted.
- The verification (`hub.verify_token`) is also compared in constant time and returns the `hub.challenge` **as is, as plain text**.
- A channel that is **unknown, disabled, of another type or badly configured is a plain 404**: Meta (or an attacker) learns nothing.
- Only **text from the allowed numbers** and from this `phone_number_id` is answered; images, audio, delivery receipts and empty text are ignored.
- **At most once.** WhatsApp resends a webhook it believes failed, so message ids are **saved** (the last 200, `channelState/whatsapp:{id}`) **before** anything runs and an id already seen is discarded; if it could not be saved, it does not run. A 200 is returned immediately and the turn runs afterwards.
- Status: `listening` if the configuration is usable (it is a webhook, there is no connection to watch) or the configuration error, never a secret.

**Validation** (real HTTP against the gateway, a fake Graph API and a fake model): Meta's verification with the exact challenge in plain text and 403 with a wrong token, mode or challenge; the rest of the gateway still requires the bearer with the public webhook; a signed message from an allowed number answered to that number with the access token; redelivery discarded and ids persisted; a forged, absent, broken signature and one from another body (401); a stranger, another phone, an image, blank text and receipts without reaching the model; an unknown channel, a Telegram one, a disabled one, and one without numbers or without a secret (404); status without secrets. **Honest scope:** only against a fake Graph API; it was not tested with real Meta, nor WhatsApp's 24 h window, templates, media, groups or the rate limit. Deduplication persists, but it was not tested by restarting a real process. Text only.

## Pending (no adapter)

**WhatsApp QR** (linking with a device and persistent sessions) requires a prior spike of the linking library (real pairing and reconnection) before adding the dependency, and a real account; WhatsApp Cloud does not replace it. It follows the same rules and no real message will be sent without your authorization.

### Slack: images and webhook mode

**Images.** A message with files (`subtype: file_share`) from an allowed channel is answered, and its **images** (png, jpeg, gif, webp, up to 4 per message and 5 MB each) reach the model as attachments. It needs the bot's `files:read` permission. Each file is downloaded with the bot's token, but **only from Slack's servers (https) or the `api_base` host**, without following redirects, and it is checked that the **bytes** really are that image (an HTML login page or a disguised file is discarded). A PDF or another type is not downloaded. A message with only an image is answered as «Mira la imagen adjunta.» ("Look at the attached image."); one with files and nothing usable or text receives a notice and does not call the model. **If the model cannot see images** (it lacks the `vision` capability in HiveDB) they are not sent to it, and it is told that the person attached N. The mechanism (`ask_agent_with`, and the download and verification in `channels::fetch_image`) is common to all channels (see below).

**Webhook mode (Events API over HTTP).** For those who do not want Socket Mode:

```json
{ "mode": "webhook", "bot_token": "xoxb-…", "signing_secret": "…", "allowed_channel_ids": ["D0123ABCD"] }
```

Slack calls `POST /webhook/slack/{channel id}` (JSON events; slash commands and interactivity with a form), at a public HTTPS address that you put in front of the gateway. It is the **second public route**, so it is protected like WhatsApp's: **every request must be signed** (`X-Slack-Signature`, `v0=` + HMAC-SHA256 of `v0:{timestamp}:{body}` with the `signing_secret`, in constant time) and with `X-Slack-Request-Timestamp` **less than 5 minutes** from now (an old replay is a 401); without a signature, with a broken one, of another body, of another secret or of another version it is a **401 and the body is not even interpreted**. An unknown, disabled or badly configured channel (without `signing_secret`, for example) is a plain 404. The `url_verification` challenge is answered with the `challenge`. Events are **saved by their `event_id` before anything runs** (the last 200, `channelState/slack:{id}`), so Slack resending an event, or a restart, does not run it twice; an event without an id does not run. A 200 is returned immediately and the turn runs afterwards; replies still go out with `chat.postMessage` and the bot's token. The status is `listening` (there is no connection to watch) and never includes secrets. The rest of the gateway still requires the bearer.

**Validation:** fake Slack servers (API, files, Socket Mode) and model; the webhook over **real HTTP** against the gateway. It covers a real image among files from another host, HTML, fake bytes, PDF and a huge declared size (only the good one is requested and the token only travels to Slack's host), the no-vision edge, the challenge, six variants of an invalid signature, replay, persistence of the id, strangers, bots and edits, a slash command and 404/405. The Approve/Deny buttons were also tested **through the webhook**: signed presses as a form (`payload=`), without a signature or with another secret's signature (401), and those of another question, another channel or another action decide nothing. **Not tested against real Slack**, nor the download of private files with real permissions. Sending files from the agent to Slack (uploads) is not implemented.

### Images on Telegram, Discord and WhatsApp

The four channels accept **incoming images** under the same rules (`channels::fetch_image` and `trusted_file_url`): at most 4 per message and 5 MB each; only png, jpeg, gif and webp; **the bytes decide the type** (an HTML page or a disguised file is discarded, whatever the sender says); **redirects are not followed**; the token only travels where it should. They reach the model only if it has the `vision` capability in HiveDB (otherwise it is told there were N images); a message with files and nothing usable or text receives «Solo puedo leer imágenes…» ("I can only read images…") and does not call the model; a lone image is answered as «Mira la imagen adjunta.».

- **Telegram:** a photo (the largest size that fits is used) or an image sent as a document, with its caption as text. `getFile` is requested and it is downloaded from `…/file/bot<token>/<path>`; the path must be relative and of simple characters (nothing that leaves the file server).
- **Discord:** message attachments; they are only downloaded from Discord's hosts (`discordapp.com`, `discordapp.net`, `discord.com`) over https or from the `api_base` host, and **without credentials** (its files are public). A URL from another site is never requested.
- **WhatsApp Cloud:** messages of type `image` (with their `caption`); the media id (of safe characters) yields a temporary URL through the Graph API and both requests carry the access token; the URL must be Meta's (`fbsbx.com`, `facebook.com`, `whatsapp.net`, `fbcdn.net`) or the `api_base` host. **Behaviour change:** before, an image was ignored; now it is processed or the person is told it could not be used.

**Validation:** fake servers with their own files and the fake vision model: the real image among others from another host, HTML, fake bytes, PDF and huge sizes; the no-vision edge; no text; chats or channels not allowed that do not reach the model; and the token only where it belongs. **None was tested with real accounts**; the Telegram, Discord and Meta formats are those of their documentation, not observed.

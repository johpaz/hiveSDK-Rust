# Changelog

## Sin publicar

## npm y Python 0.1.1 (2026-12-16)

- **HiveDB desde crates.io.** El motor usa `hivedb-core` y `hivedb-index` 0.7.3 publicados, en lugar de un commit de git.
- **Rust 1.100 como mínimo** para compilar desde el código fuente (lo exigen esos crates). Los paquetes ya compilados de npm y PyPI no lo necesitan.
- **Avisos de terceros** al día con las dependencias nuevas (`THIRD_PARTY_NOTICES.txt` e inventario en los paquetes).
- Los paquetes npm y Python se versionan aparte de los crates de Rust: de ahora en adelante sus versiones no tienen por qué coincidir.

## 0.1.3

### Voz y imágenes por canal

Solo cambia `hive-gateway-rust`; `hive-agent-core` sigue en 0.1.2.

- **Voz en los canales.** Telegram, Discord, Slack, WhatsApp (Cloud y por QR) transcriben las notas de voz y audios que reciben y, según el canal, contestan con audio. Proveedores con adaptador: OpenAI, Groq, HiveAgents (y proveedores propios con `base_url`), Gemini, ElevenLabs y Kitten (solo voz). Sin modelo elegido se usa el predeterminado del sistema y, si tampoco hay, el primero habilitado que funcione.
- **Configuración por canal.** Cada canal guarda en su secreto `channel:<id>:config` `stt_model_id`, `tts_model_id`, `tts_voice_id`, `voice_reply` (`when_voice`, `always`, `off`), `vision_model_id` e `image_model_id`; `"none"` apaga ese uso. `GET /api/channels` devuelve esas elecciones en `voice`, y `POST /api/channels/<id>/reconnect` con solo esas claves las fusiona sin pedir las credenciales de nuevo.
- **Chat de la app.** `POST /api/voice/transcribe` (`{audio, mime}` en base64 → `{ok, text}`) y `POST /api/voice/speak` (`{text}` → `{ok, audio, mime}`), con el canal `webchat`.
- **Audio reproducible.** Las respuestas en WAV (HiveAgents, Groq) se convierten a MP3 con `ffmpeg` antes de enviarlas a los canales; Telegram las recibe como nota de voz. Sin `ffmpeg` se envía el WAV.
- **Texto limpio para la voz.** No se leen formato Markdown, tablas, enlaces, imágenes, código, emojis ni símbolos; `%` se dice «por ciento».
- **HiveAgents.** Las voces se leen de la raíz y de `engines` (kokoro y qwen3-tts) con idioma, acento y género; una voz elegida se habla con su propio motor y, si no se puede generar, se avisa en vez de usar otra.
- **Imágenes.** `image_generate` ahora también con OpenAI, HiveAgents y Gemini (además de NVIDIA); el canal puede elegir su modelo de imágenes y el de lectura de imágenes (visión).
- **Documentación:** «Voz e imágenes por canal» en `docs/channels.md`.

## 0.1.2

### Conectores, ejecuciones e idioma

Llevado desde la app `hive` 1.2.6 y 1.2.7.

- **Conectores.** Catálogo de 29 conectores MCP remotos con OAuth (descubrimiento RFC 9728/8414, registro dinámico como cliente público y PKCE S256) más los 3 de Google. Rutas `GET /api/connectors`, `POST /api/connectors/<id>/connect|disconnect`, `PUT /api/connectors/<id>/confirm` y las públicas `GET /api/connectors/oauth/callback|ticket`. Tokens cifrados en el almacén de secretos; el conector se crea deshabilitado y se habilita al terminar la autorización. Confirmación de tools de escritura (`writes`, `always`, `never`; `always` por defecto en dinero e infraestructura). El coordinador los usa con `connector_search` y `connector_call`.
- **Ejecuciones.** `GET /api/runs`, `/api/runs/stats` y `/api/runs/<id>`, con el mismo JSON que el gateway TypeScript. El gateway guarda cada turno en `agentRuns`, `traces` y `tasks`. Las corridas `running` de un arranque anterior pasan a `interrupted`. Por ahora todas se guardan como `chat` y `tokens_used` queda en 0.
- **Idioma.** El prompt del coordinador y de los especialistas incluye nombre, idioma y zona horaria del perfil, con la regla de responder en ese idioma.

## 0.1.1

### Imágenes, voz local con Kitten y archivos visibles

Llevado desde la app `hive` 1.2.0.

- **Crear imágenes.** Herramienta `image_generate` solo para el coordinador, mientras haya un modelo de imágenes elegido y listo (tipo `image`, proveedor con adaptador —hoy NVIDIA, FLUX.2 Klein 4B y FLUX.1 Schnell— y su clave guardada). La imagen se entrega al chat de la app (mensaje con `image` e `imageMimeType`) o al canal como archivo, y se guarda con la respuesta. Solo crea imágenes nuevas: el endpoint alojado de NVIDIA no edita fotos propias. Ajuste global `system_settings/image_model` (el mismo documento que usa el gateway TypeScript): `GET`/`PUT /api/multimodal/image-model` y `POST /api/models/<id>/default` con `purpose:"image"`.
- **Carpeta visible.** Lo que Hive crea para la persona se guarda en la carpeta de trabajo del agente o, sin ella, en `~/Hive` (`HIVE_OUTPUT_DIR`): `imagenes/`, con nombres legibles que nunca pisan un archivo. El registro va en la colección `artifacts` con la misma forma que usa el gateway TypeScript. `GET /api/artifacts/<id>/download` entrega los bytes (los usuarios no administradores solo alcanzan los suyos) y el servidor ya sabe responder con cuerpos binarios.
- **Historial con imágenes.** `images_json` se guarda con la respuesta; `GET /api/chat/history` devuelve `image` e `imageMimeType`, y el modelo ve en el turno siguiente el `artifact_id` de lo ya entregado (así «envíamela» no regenera la imagen).
- **Voz local: Kitten TTS 2 Mini reemplaza a Piper.** Worker Python persistente (`127.0.0.1`, token por entorno, termina al cerrarse su entrada) que se instala en segundo plano con comprobación de SHA-256, o desde las fuentes oficiales con `uv` si el release aún no trae el paquete. Rutas: `GET status|voices`, `POST start|install|stop|speak`; `speak` devuelve `{ok, audio, mime}` con el WAV en base64. Arranca solo si ya está instalado. Se retiran `models`, `models/download`, `logs` y `config`.
- **Migración.** Al abrir el perfil se añade lo que falte (proveedor `kitten`, su modelo, la fila `image_generate`) sin pisar nada, y Piper se retira: sus modelos, su proveedor y su ajuste desaparecen y los canales que hablaban con él pasan a Kitten.
- **Catálogo:** modelos de imagen de NVIDIA, `scribe_v2` y el proveedor `kitten`.

### Google nativo

Llevado desde la app `hive` 1.2.0.

- **Cuenta de Google.** Con `GOOGLE_CLIENT_ID` y `GOOGLE_CLIENT_SECRET` (opcionales: `GOOGLE_SCOPES=gmail,calendar`, `GOOGLE_REDIRECT_URI`; usa un cliente OAuth de tipo «Aplicación de escritorio», que acepta cualquier puerto de loopback) el gateway ofrece «Continuar con Google» y la conexión de Gmail, Calendar y Drive. Un solo flujo (código con PKCE) y un solo redirect (`/api/google/oauth/callback`); el propósito viaja en el `state`. Iniciar sesión con Google solo admite la cuenta ya vinculada (`google_sub`) desde una sesión autenticada: nunca registra a nadie. Vincular Google no activa el inicio de sesión: solo una contraseña lo hace, así que una instalación abierta sigue abriendo igual; la app que lo pidió recibe su token.
- **Rutas.** `GET /api/google/status`, `POST /api/google/connect` (`{services?, external?}` → `{url, ticket}`) y `POST /api/google/disconnect`, con sesión. Públicas: `GET /api/google/oauth/callback` (la llama el navegador; muestra una página de cierre), `GET /api/google/ticket?id=` y `POST /api/auth/google/start-external` (solo loopback). `GET /api/auth/status` añade `hasPassword`, `googleConfigured` y `googleLogin`. El gateway **no abre el navegador**: devuelve la URL y la app la abre.
- **Tokens** cifrados en el almacén de secretos de HiveDB (`google:tokens:<usuario>`), renovados solos (una renovación a la vez; un refresh token revocado desconecta la cuenta) y revocados en Google al desconectar.
- **21 herramientas** (Gmail 13, Calendar 5 con `gcal_freebusy`, Drive 3) **para el coordinador**, solo las de los servicios conectados (los especialistas de este gateway solo contestan texto, así que no hay especialistas de Google que activar). Enviar, responder, reenviar, borrar borradores o etiquetas y crear, mover o borrar eventos con invitados devuelven `needs_confirmation` hasta repetir con `confirmed=true`; organizar el correo es reversible y no la pide; no existe el borrado permanente de correos. Las descargas van a `descargas/` (carpeta visible) y los adjuntos salen de artefactos propios.
- **Filas de herramientas.** Las 21 existen en la lista de herramientas (categoría `google`) y se activan o apagan con la conexión; activar un agente `google_*` sin conexión devuelve 409.

**Límites:** probado con servidores y workers simulados (Google, NVIDIA, Kitten); sin pruebas contra los servicios reales. Los permisos de Gmail y Drive son restringidos: en producción exigen la verificación de la app de Google.

### Archivos adjuntos: leerlos, editarlos y devolverlos

Llevado desde la app `hive` 1.1.6, adaptado al modelo de seguridad del gateway (opt-in, con sandbox y aprobaciones).

- **Carpeta del agente.** Un documento recibido por cualquier canal se guarda en `adjuntos/<fecha>/` dentro de la carpeta de trabajo que el usuario configura para el agente. El agente recibe un aviso con nombre, tipo, ruta y la herramienta que lo abre. Sin carpeta configurada, el gateway lo explica en el chat y no ofrece las herramientas de documentos.
- **Canales de entrada:** Telegram (tope de 20 MB de la API de bots), Discord, Slack (descarga con el token del bot), WhatsApp Cloud API y el chat de la app (hasta 10 MB inline por el WebSocket). Límite general de 50 MB. Si la descarga falla, la persona recibe el motivo y no se ejecuta el modelo.
- **`send_file`:** devuelve el archivo corregido por el mismo canal: Telegram (`sendDocument`), Discord, Slack (subida externa), WhatsApp Cloud (subida de media y mensaje de documento) y el chat de la app (tarjeta descargable vía `GET /api/documents/download`, tope de 25 MB). Solo envía a chats y números de la lista permitida. WhatsApp por QR todavía no lo admite.
- **Edición en el lugar** (`office_edit_docx`, `office_edit_xlsx`, `office_edit_pptx`): cambian el XML sin rehacer el archivo, conservan estilos, tablas, imágenes y gráficos, y guardan una copia `_corregido` sin pisar el original. En Excel se amplía `<dimension>`, se retira `calcChain` y se pide recalcular al abrir.
- **Lectura:** `office_read_pdf` con tope de 40 000 caracteres y `next_page` para continuar (un PDF escaneado se avisa como tal, sin OCR); `office_read_pptx` lee en el orden real de la presentación, con notas.
- **Razonamiento en vivo:** `ModelEvent::ReasoningDelta` llega al cliente como frame `reasoning` (solo proveedores compatibles con OpenAI por ahora).
- **Modelo analizador de imágenes**, global e independiente del modelo del chat: cuando el modelo de la conversación no ve imágenes, el elegido las describe (qué son, texto visible y lo relevante) y el agente recibe ese texto; hasta 4 por mensaje. Rutas `GET`/`PUT /api/multimodal/analyzer` (ids vacíos lo desactivan); solo acepta modelos con visión, clave y proveedor activo. Elegirlo es la autorización para enviarle imágenes. Sin analizador sigue el aviso de siempre. Si una imagen no se puede analizar, el agente recibe el motivo.
- **Razonamiento en vivo** también en Ollama (`thinking`) y Gemini (resúmenes `thought`, cuando el modelo los envía).
- **Edición 2024** del workspace.

### Límites conocidos

- Un adjunto por mensaje; sin OCR para PDF escaneados. Las apps de Rust aún no tienen selector del analizador (solo la ruta).
- WhatsApp por QR no recibe ni envía documentos.
- Razonamiento en vivo pendiente en Anthropic; Gemini no lo envía hasta que la petición pida `includeThoughts`.
- Probado con servidores simulados; sin pruebas contra Telegram, Discord, Slack o Meta reales.

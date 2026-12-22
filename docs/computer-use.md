# Computer use: pantalla, puntero y teclado

Herramientas `computer_*` para que un modelo vea el escritorio y lo maneje. Controlar el escritorio actúa
sobre **todas** las aplicaciones y cuentas abiertas, así que el diseño gira en torno a la autorización.
Feature Cargo `computer-use` (activada en los paquetes npm y Python). Linux (probado), Windows y macOS (**teóricos**: ver abajo).

## Autorización

- **Apagado por defecto.** Sin `computer` en la configuración de `NativeTools` no se anuncia ninguna herramienta.
- **Dos permisos explícitos.** `allow_screenshot` (por defecto `true`) y `allow_input` (por defecto **`false`**). Una herramienta de un permiso no concedido ni se anuncia ni se puede ejecutar aunque se la llame por nombre.
- **Presupuesto.** `max_actions` (200) acciones hasta que el host llame a `computerReset()` / `computer_reset()`. Se cobra al empezar la acción: una acción que falla a medias pudo tener efectos.
- **Parada de emergencia del host.** `computerStop()` / `computer_stop()` interrumpe la acción en curso, suelta lo que esté pulsado y rechaza todo lo siguiente hasta `computerResume()`. Solo el host puede reanudar; el modelo no tiene herramienta para ello.
- **Nada se repite.** Una acción de entrada interrumpida (tiempo agotado, cancelación o parada) se informa como `COMPUTER_ACTION_UNCERTAIN`: pudo haberse hecho en parte. Se sueltan teclas y botones y no se reintenta.
- **Aprobación por acción.** La pide la política de herramientas del host (por ejemplo `ask` sobre `computer_click`, `computer_type` y `computer_key`); para el motor son herramientas normales llamadas `computer_*`. En el gateway, ver más abajo.

```js
const tools = new NativeTools({ root, computer: { allow_input: true, max_actions: 100, restore_token_path: '/home/yo/.hive/portal-token' } });
```

## Herramientas

| Herramienta | Permiso | Qué hace |
|---|---|---|
| `computer_screenshot` | captura | Captura la pantalla. `region` {x,y,width,height} (píxeles de la captura anterior) devuelve esa zona con más detalle; `path` la guarda dentro de la raíz del sandbox |
| `computer_mouse_move` | entrada | Mueve el puntero a (x, y) |
| `computer_click` | entrada | Clic (izquierdo, medio, derecho; 1 a 3 veces) en (x, y) o donde esté el puntero |
| `computer_drag` | entrada | Pulsa en el origen, mueve y suelta en el destino |
| `computer_scroll` | entrada | Rueda en muescas (`dy` positivo baja, `dx` positivo va a la derecha) |
| `computer_type` | entrada | Escribe texto (hasta `max_text_chars`) en la ventana con foco |
| `computer_key` | entrada | Tecla o combinación: `Return`, `ctrl+c`, `alt+Tab`, `ctrl+shift+t`, `F5`… |
| `computer_wait` | — | Espera hasta 10 s |

**Coordenadas.** Son las de la captura que recibió el modelo: la pantalla reducida para que su lado mayor no
pase de `max_dimension` (1280 por defecto, nunca se amplía). Así una captura y los clics que le siguen siempre
coinciden, también en pantallas HiDPI (la captura se lleva al espacio del puntero antes de reducirla). Un punto
fuera de la captura se rechaza.

**Captura inline.** PNG primero (texto y bordes exactos); si no cabe en `max_output_bytes`, JPEG más pequeño
y, si aún no cabe, con menos tamaño. Si ni así, se pide `path`. El resultado es JSON con `data` en base64,
`mime_type`, `width`, `height` y `screen` (el tamaño del espacio de coordenadas). Llevar esa imagen al modelo
como imagen (y no como texto) es cosa del host, igual que con `obscura_screenshot`.

## Monitores

Todo ocurre en **un monitor**, el que elige la persona, y nunca fuera de él:

- Cada backend lista los monitores del equipo (`Monitor`: `id`, `name`, posición y tamaño en el espacio del puntero, `pixel_width`/`pixel_height` nativos y `primary`). X11 usa RandR (`GetMonitors`; sin RandR, la raíz es un único monitor). Windows usa `EnumDisplayMonitors`, en píxeles físicos porque el proceso es *DPI aware*. macOS usa `CGGetActiveDisplayList`, en puntos y con los píxeles Retina aparte. Wayland usa el monitor que la persona compartió en el diálogo del portal.
- `computer.screen` (id del monitor) elige uno; sin él, el principal, y si no hay principal, el primero. **Si el monitor elegido no está conectado, la acción falla** con la lista de los conectados; nunca se pasa a otra pantalla. En Wayland `screen` no se usa, porque manda el diálogo del sistema.
- La captura es la de ese monitor a **su resolución nativa**, reducida para el modelo a `max_dimension`. Un `region` (zoom) se recorta de los píxeles nativos, así que en HiDPI/Retina muestra detalle real. Las coordenadas que usa el modelo son las de esa captura, y se trasladan al monitor elegido.
- En Wayland el portal `Screenshot` captura **todo** el escritorio, y la imagen se recorta al monitor compartido con la posición que da el flujo. Si hay varios monitores y no se puede localizar, es un error y no una imagen desalineada.
- El host lista los monitores con `NativeTools.computer_screens()` (`{backend, chosen_in_dialog, screens, selected}`; también `dispatch {"op":"computer_screens"}`). En Wayland no abre el diálogo: devuelve `screens: []` y `chosen_in_dialog: true`.
- Ejemplo: `computer_demo -- screens` y `computer_demo -- --screen DP-1 screenshot shot.png`.

## Quién tiene el control: la persona primero

El agente nunca se pelea con la persona por el ratón:

- **Tomar el control:** `computer_take_control()` interrumpe la acción en curso (y suelta lo que tuviera pulsado), y a partir de ahí toda acción salvo `computer_wait` devuelve `CONTROL_TAKEN…`: el modelo debe decir que espera y no actuar. No consume presupuesto. **Devolver el control:** `computer_give_control()`. No es lo mismo que parar: las aprobaciones, el presupuesto y la parada no cambian.
- **Pausa automática:** si la persona usa el ratón **o el teclado** mientras el agente trabaja, el agente se pausa (`reason: "auto"`). Se detecta con el reloj de inactividad del sistema: si hubo entrada después del último evento que mandó el agente, esa entrada fue de la persona. Funciona tanto si la entrada inyectada reinicia ese reloj como si no. Fuentes: XScreenSaver (`QueryInfo`) en X11; `org.gnome.Mutter.IdleMonitor` en Wayland con GNOME (otros escritorios no ofrecen reloj a las aplicaciones, y ahí solo pausan los botones); `GetLastInputInfo` en Windows; `CGEventSourceSecondsSinceLastEventType` en macOS. Se mira antes de cada acción de entrada y en cada `computer_control()`.
- **`computer_control()`** devuelve `{holder: "agent"|"person"|"none", reason, since_ms, last_action, last_action_ms}`. `agent` significa que actuó en los últimos 45 s; nunca conecta con el escritorio. El host lo consulta más o menos cada segundo para mostrar «Hive tiene el control de tu PC».
- **Gateway:** `GET /api/computer/control` y `POST /api/computer/take` / `give` (administrador). La guía del modelo explica `CONTROL_TAKEN`.
- **App de escritorio:** franja fija arriba en todas las pantallas. Muestra «Hive tiene el control de tu PC» con *Tomar el control* y *Parar*, o «Tienes el control» con *Devolver el control* y *Parar*. En Linux, además, una notificación del sistema crítica y residente (no se va sola) con los mismos botones, que se reemplaza o se cierra según el estado. En Windows y macOS, de momento solo la franja.

## Backends

- **X11** (`x11rb`): `GetImage` para capturar y la extensión XTEST para la entrada. Resuelve la distribución del teclado, el Shift de las mayúsculas y los caracteres que ninguna tecla produce (toma prestado un keycode libre). Ve el servidor al que se conecta: en una sesión Wayland eso es XWayland, que solo contiene las aplicaciones X11, por lo que ahí se usa el backend de portales.
- **Portales xdg** (`zbus`, Wayland/GNOME/KDE): `RemoteDesktop` + `ScreenCast` para la entrada y `Screenshot` para capturar. **El escritorio pide permiso a la persona** al empezar la sesión; si lo rechaza, es un error claro y no se reintenta. Con `restore_token_path` el consentimiento se recuerda (archivo con permisos `0600`) y el siguiente arranque no vuelve a preguntar. La captura no es interactiva y el archivo temporal que crea el portal se borra tras leerlo.
- `backend: "auto"` (por defecto) usa portales si hay `WAYLAND_DISPLAY` y X11 si no.

## Que el modelo vea la pantalla: `image_tools`

Un resultado de herramienta es texto, así que una captura en base64 no le sirve a un modelo. La política del
bucle tiene `image_tools: ['computer_screenshot']` (y `max_tool_images`, por defecto 2): el motor saca la imagen
del resultado y se la muestra al modelo como imagen en un mensaje de usuario justo después de **todos** los
resultados del lote (los proveedores exigen ese orden). Detalles:

- Solo las herramientas declaradas pueden hacerlo, y solo con `mime_type: image/*` y `data` en base64 válido; cualquier otro resultado sigue siendo texto, de modo que una herramienta MCP no puede colar imágenes.
- El resultado de texto conserva sus campos y dice `image_attached: true`; el base64 no se repite en él.
- Solo se conservan las `max_tool_images` capturas más recientes; las anteriores se sustituyen por una nota breve, para no reenviar cientos de KB en cada turno.
- Si hay un presupuesto de tokens de entrada sin `attachment_tokens`, la imagen no se adjunta y el resultado dice `image_omitted` (la ejecución sigue).
- Probado en el cuerpo de petición de los tres adaptadores (OpenAI-compatible, Anthropic y Gemini): el resultado de la herramienta va primero y la imagen después.
- Las herramientas `computer_*` se anuncian con `allow_repeated_results`: un clic devuelve siempre `{"ok":true}` y una pantalla quieta se ve igual dos veces.

## En el gateway de Hive

Desactivado por defecto; solo el coordinador (profundidad 0) y solo si su modelo ve imágenes.

- **Ajustes** (administrador): `GET/PUT /api/computer` con `{enabled, allow_input, backend, screen, max_dimension, max_actions, session_minutes}` (`screen` vacío: el monitor principal). `GET` incluye `monitors`, con los monitores detectados y el que se usa, incluso con el control apagado, para poder elegirlo antes de activarlo. `enabled` y `allow_input` son interruptores separados; un ajuste desconocido o fuera de rango se rechaza con 400 y no cambia nada. `GET` incluye `model_has_vision`.
- **Aprobación una vez por conversación:** la primera acción de puntero o teclado pide aprobación (WebSocket y superficie A2UI, igual que las demás); si se acepta, vale para esa conversación y esa persona durante `session_minutes` (10 por defecto). Mirar (`computer_screenshot`, `computer_wait`) no pide nada. Una regla `deny` de la política de herramientas sigue ganando, y una regla `ask` queda satisfecha por la aprobación de la sesión. Un rechazo no concede nada: la siguiente acción vuelve a preguntar.
- **Parada:** `POST /api/computer/stop` interrumpe la acción en curso, anula todas las aprobaciones y bloquea todo hasta `POST /api/computer/resume`; `POST /api/computer/reset` rellena el presupuesto de acciones. Solo con el token de administrador.
- El presupuesto de herramientas y de llamadas al modelo del turno crece en `max_actions`, y el consentimiento del portal se recuerda en `<home>/computer-portal-token`.
- Cada decisión queda en el registro de auditoría (`ask_approved`, `allow`, `deny`…) sin los argumentos.

## Qué está probado y qué no

- Lógica común (permisos, presupuesto, parada, mapeo de coordenadas, teclas, capturas grandes, interrupciones): pruebas unitarias con un escritorio simulado.
- **X11 real:** `crates/hive-core/tests/computer_x11.rs` contra un servidor X desechable (se activa con `HIVE_TEST_X11_DISPLAY`, por ejemplo un `Xwayland :9` anidado; sin la variable no hace nada). Comprueba captura, posición del puntero, clic, rueda, `a`, `B`, `€` y `ctrl+a` recibidos por una ventana real.
- **Portales:** `crates/hive-core/tests/computer_portal.rs` contra un portal falso en un `dbus-daemon` privado (se omite si no hay `dbus-daemon`). Comprueba el orden de las llamadas, el mapeo al flujo, los códigos de botón, la rueda, las teclas, el token de restauración, la captura no interactiva y el rechazo del diálogo.
- **Motor y gateway:** pruebas del motor (imagen tras el resultado, orden en un lote, retención, límites, estado persistido), de los tres adaptadores y del gateway con un escritorio simulado: apagado por defecto, requisito de visión, interruptores, una sola aprobación por conversación, rechazo, regla `deny`, parada/reanudación, caducidad y aislamiento por conversación y persona.
- **Monitores:** pruebas con un escritorio simulado de dos monitores de distinto tamaño: se usa el principal por defecto o el elegido, los clics caen solo en él, un monitor desconectado detiene la acción, y en HiDPI la captura y el zoom usan píxeles nativos. El recorte del portal se prueba con capturas sintéticas, y el gateway y la pestaña del escritorio, con monitores simulados.
- **Real (Fedora, GNOME, Wayland, dos monitores de 1600×900 y 1360×768):** el diálogo del portal aparece, el permiso se recuerda y la captura sale del monitor compartido (antes salía el escritorio entero aplastado y los clics habrían quedado desalineados; ya está corregido). RandR, vía XWayland, detecta los dos monitores con su posición y cuál es el principal. Con la pantalla bloqueada, GNOME rechaza la sesión (`Session creation inhibited`). X11 bajo Wayland no puede capturar (XWayland no tiene imagen de la raíz) y lo dice.
- **Traspaso de control:** pruebas con el escritorio simulado (tomar y devolver; nada se envía ni se cobra mientras tanto; la pausa automática por la entrada de la persona, también entre acciones; sin reloj de inactividad no hay falsas pausas; tomar el control interrumpe una acción en curso y suelta lo pulsado), en el gateway (rutas y que la parada no se toca) y en la franja de la app. El reloj de GNOME (`GetIdletime`) responde en este equipo; la pausa automática real no se ha probado porque falta un permiso de entrada (ver abajo).
- **Portal sin interacción remota:** en el equipo real (GNOME 51), el diálogo concedió `devices: 0`, es decir, solo pantalla. Ahora, si se pidió entrada y no se concedió, la sesión falla con un error claro (con el valor concedido) y se borra el permiso guardado para que el diálogo vuelva a salir. Antes fallaba cada clic con `Session is not allowed to call NotifyPointer methods`.
- **Puntero real por el portal (GNOME 51):** activando «Permitir interacción remota» en el diálogo, `computer_mouse_move` a tres puntos del monitor compartido mueve el puntero de verdad (comprobado a la vista por la persona; 12 s incluido el diálogo). En GNOME 51 ese interruptor viene apagado por defecto: si se comparte sin activarlo, Hive lo explica y vuelve a preguntar.
- **Pausa automática real (GNOME 51, Wayland):** con el agente moviendo el puntero cada 0,5 s y la persona usando su equipo, a los 2,6 s la acción siguiente se rechazó con `CONTROL_TAKEN` y `computer_control()` dio `holder: person, reason: auto`. No se ha medido la falsa alarma con la persona quieta.
- **Pendiente:** clic y teclado con el portal real; confirmar que no hay pausas falsas sin tocar nada; X11 en una sesión X11 de verdad con varios monitores; un bucle completo con un modelo real viendo y manejando un escritorio; macOS (Quartz) y Windows (Win32); HiDPI fraccional en Wayland con varios monitores (el recorte supone escala 1 entre la captura y el flujo; si no cuadra, da error); atajos globales de parada (en Wayland una aplicación no puede capturar una tecla global, por eso la parada es una llamada del host).

## Windows y macOS (teórico)

Hay backends para ambos sistemas (`win.rs`: `SendInput`, GDI y `EnumDisplayMonitors`; `mac.rs`: eventos de Quartz y `CGDisplay` por pantalla), escritos desde la documentación de cada API y **comprobados solo de tipos y con clippy para `x86_64-pc-windows-msvc` y `aarch64-apple-darwin`; nunca se han ejecutado**. No hay ninguna prueba de comportamiento y es probable que aparezcan diferencias (distribuciones de teclado, escalado, permisos). macOS exige los permisos de **Grabación de pantalla** (capturas) y **Accesibilidad** (ratón y teclado) para la aplicación anfitriona, y sin ellos descarta los eventos o devuelve una imagen vacía sin error: el backend lo comprueba antes y lo dice. Windows ignora la entrada hacia ventanas con más privilegios (UIPI) y no puede capturar el escritorio seguro (UAC, bloqueo). Cómo probarlos: `docs/external-testing.md` (ejemplo `computer_demo`).

**Varios monitores:** ver «Monitores». En todos los sistemas se trabaja en un único monitor (el principal o el elegido); en Wayland, en el que la persona comparte en el diálogo del portal.

## Pestaña «Control del equipo» (escritorio)
Ajustes → **Control del equipo** edita `GET/PUT /api/computer`: ver la pantalla y, aparte, mover el ratón y escribir; el **monitor** (chips con los detectados, su resolución y ★ el principal; «Principal» sigue al del sistema; en Wayland explica que se elige en el diálogo); backend (auto/x11/portal), tamaño de captura, acciones por sesión y vigencia de la aprobación. El botón **PARAR YA** (`POST /api/computer/stop`) está siempre visible, y tras parar aparece «Reanudar»; «Reiniciar contador» pone a cero las acciones. Avisa si el modelo del coordinador no ve imágenes. Probado contra un servidor falso (pruebas de interfaz del escritorio); no con una sesión real.

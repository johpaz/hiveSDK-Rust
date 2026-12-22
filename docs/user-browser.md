# El navegador de la persona (`browser_*`)

El coordinador navega en **el Brave, Chrome, Chromium o Edge de la persona**, en una **ventana visible**: ella ve cada paso y puede intervenir en cualquier momento. Feature `user-browser` de `hive-agent-core` (`tools` + `browser`), activada en el gateway.

Es distinto de [Obscura](obscura.md), el navegador headless e invisible del SDK. Obscura sirve para leer la web sin sesiones; este navegador sirve cuando la tarea necesita las sesiones de la persona o que ella vea lo que se hace. La regla de las skills de Obscura («nunca Chromium ni Chrome») sigue valiendo para ese camino: aquí no se descarga ni se instala ningún navegador, se usa el que la persona ya tiene.

## Cómo funciona

- **Encontrar el navegador:**
  - **Linux:** binarios nativos en el `PATH` o apps Flatpak (`com.brave.Browser`, `com.google.Chrome`, `org.chromium.Chromium`, `com.microsoft.Edge`).
  - **macOS:** `/Applications` y `~/Applications`.
  - **Windows:** `Program Files` y `LOCALAPPDATA`.
  - **Orden y elección:** se prueba Brave, luego Chrome, Chromium y Edge, salvo que `browser` o `executable` digan otro.
- **Un perfil propio de Hive:** `~/.hive/browser-profile/<navegador>`. En Flatpak va dentro de la carpeta de la app (`~/.var/app/<id>/data/hive-browser-profile`), que es lo único que la app ve.
  - **Las sesiones las decide la persona:** inicia sesión en esa ventana solo en lo que quiere que el agente use; su perfil de siempre (pestañas, contraseñas, cookies) queda fuera de alcance.
  - **Usar el perfil de siempre no funciona:** Chrome 136+ y sus derivados rechazan la depuración remota en el perfil predeterminado. Para usar otra carpeta, `profile_dir`.
  - **Iniciar sesión en Google:** Google (y los sitios que entran con «Acceder con Google») rechaza el inicio de sesión en un navegador con depuración remota: «No puedes acceder. Es posible que no sean seguros este navegador o la app». `NativeTools::browser_login` cierra la ventana con depuración (`Browser.close`, como su botón de cerrar) y abre el mismo perfil como una ventana normal en `accounts.google.com`. La persona entra en sus cuentas y la cierra; la sesión queda en el perfil y la siguiente acción del agente reabre la ventana con depuración.
  - **Mientras esa ventana está abierta**, el agente no puede abrir la suya (el navegador le pasaría los argumentos a la que ya está abierta, sin puerto). En Linux se detecta por las líneas de órdenes de `/proc` (incluidas las de Flatpak) y la acción falla al momento con `BROWSER_SIGNING_IN`; en macOS y Windows espera el puerto y, al no llegar, dice que se cierre la ventana.
- **Una sola ventana, reutilizada:** se lanza con `--remote-debugging-port=0` y el puerto se lee de `DevToolsActivePort`. Si el perfil ya está abierto con depuración, se reconecta en lugar de abrir otra ventana. La ventana es de la persona: sobrevive a las herramientas y al gateway.
- **Entrada real:**
  - **Clics:** `Input.dispatchMouseEvent` en el centro del elemento, tras traerlo a la vista.
  - **Escritura:** `Input.insertText`.
  - **Teclas:** `Input.dispatchKeyEvent`.
  - **Resultado:** la página ve lo mismo que con una persona, y la persona lo ve pasar.
- **Nada se repite a ciegas:**
  - **Interrupción:** un timeout, una cancelación o una conexión perdida descartan la conexión, y la siguiente llamada se reconecta a la misma ventana.
  - **Acciones a medias:** un clic, una escritura o una tecla interrumpidos devuelven `BROWSER_ACTION_UNCERTAIN`.
- **Dominios permitidos** (`allowed_hosts`, con subdominios):
  - **Al navegar:** se rechaza abrir otro sitio.
  - **Tras cada acción:** si la página acabó en otro sitio, se deja en `about:blank` y se devuelve `BROWSER_HOST_NOT_ALLOWED`.
  - **Esquemas:** el modelo solo puede abrir http(s), sin credenciales en la URL.
- **Vista en vivo:** tras cada acción se guarda una miniatura JPEG de la página (≤720 px de ancho), su dirección, su título y la acción en palabras («Escribiendo en e3»). `NativeTools::browser_live` la entrega al host. El modelo nunca la recibe por su cuenta.

## Herramientas

| Herramienta | Qué hace |
|---|---|
| `browser_navigate` | Abre una dirección http(s) y espera a que cargue. |
| `browser_snapshot` | Dirección, título, texto visible (hasta `max_text_chars`) y elementos interactivos con `ref` (`e3`). |
| `browser_click` | Clic por `ref` o `selector`, y espera a que la página se asiente. |
| `browser_type` | Enfoca, vacía (salvo `clear: false`) y escribe; con `submit` pulsa Enter. |
| `browser_press_key` | Una tecla de una lista cerrada (Enter, Tab, Escape, flechas…). |
| `browser_scroll` | Desplaza la página por píxeles. |
| `browser_back` | Vuelve atrás. |
| `browser_screenshot` | La parte visible de la página como imagen. |
| `browser_wait` | Espera hasta 10 s. |

Los `ref` son atributos `data-hive-ref` que pone `browser_snapshot`. Valen hasta que la página cambia. Un `ref` solo puede ser alfanumérico, así que no puede inyectar script.

API del host: `browser_stop` y `browser_resume`, `browser_live(with_image)`, `browser_open()` (abre la ventana sin que el agente haga nada, para iniciar sesión) y `NativeTools::browsers_available()`.

## Gateway

- **Ajustes** (`GET/PUT /api/browser`, solo administradores): `{enabled, browser: auto|brave|chrome|chromium|edge, allowed_hosts, max_actions, session_minutes}`.
  - **Respuesta:** el `GET` añade `available` (los navegadores instalados) y `live`.
  - **Estado inicial:** apagado por defecto.
- **Aprobación:** las acciones que cambian la página (abrir, clic, escribir, teclas, atrás, desplazar) piden aprobación **una vez por conversación**, válida `session_minutes`. Leer la página no la pide. Las reglas `deny` de la política de herramientas siguen mandando.
- **Rutas:**
  - **Parar:** `POST /api/browser/stop` interrumpe la acción en curso, rechaza las siguientes y borra las aprobaciones.
  - **Reanudar:** `POST /api/browser/resume`.
  - **Abrir la ventana:** `POST /api/browser/open` abre la ventana o la trae al frente.
  - **Iniciar sesión:** `POST /api/browser/login` la reabre sin depuración (ver arriba).
  - **Respuesta de las dos:** el estado completo, como el `GET`, más `opened`.
  - **Vista en vivo:** `GET /api/browser/live` devuelve la vista con su imagen.
- **Qué se ofrece al modelo:** al coordinador, que lo encuentra con `search_knowledge`, y a los especialistas que lo tienen en su lista (`browser_operator`). Ver [Cómo trabaja Bee](gateway-agents.md). Con un modelo sin visión se ofrece todo menos `browser_screenshot`, porque la página se lee como texto. La guía le pide confirmar antes de algo difícil de deshacer y no escribir contraseñas ni datos de pago.

## App de escritorio

- **Pestaña Ajustes → Navegador:**
  - **Configuración:** permiso, el navegador elegido entre los instalados (Flatpak indicado), dominios permitidos y límites.
  - **Botones:** PARAR YA, Reanudar, «Abrir el navegador» y «Iniciar sesión en tus cuentas» (la ventana sin control del agente, con una nota que explica por qué).
  - **Vista grande en vivo:** la página y su dirección.
- **Franja en todas las pantallas:** sale mientras el agente navega (actuó en los últimos 45 s). Muestra la miniatura, la acción, el título y la dirección, con «Ver la ventana» y «Parar».

## Qué está probado

- **Real (Fedora, GNOME 51 Wayland, Brave Flatpak):**
  - **Detección:** se detectaron Brave y Chrome (Flatpak).
  - **Ventana:** se abrió una ventana visible con el perfil de Hive (1,7 s hasta la primera página).
  - **Recorrido de prueba** en una página local:
    - `snapshot` con 3 elementos.
    - `type` en el campo y `click` en el botón; la página respondió «Hola, John».
    - `click` en un enlace por `ref`, `back` y `screenshot`.
  - **Tiempos:** entre 180 y 440 ms por acción.
  - **Vista en vivo:** quedó con la última acción y su miniatura.
- **Recorrido completo real** (app y gateway arrancados, coordinador con Gemini 3.8 Flash):
  - **Pedido en el chat:** abrir Wikipedia en español, buscar «abeja» y dar la primera frase del artículo.
  - **Qué pasó:** se aprobó la tarjeta del navegador, y el agente abrió la portada, escribió en el buscador y leyó el artículo «Anthophila».
  - **La app:** mostró arriba la franja NAVEGANDO con la miniatura, la acción, el título y la URL.
  - **Primer intento fallido:** la respuesta citaba el artículo y Gemini le añadió `citationMetadata`, que el proveedor rechazaba («citations and grounding are not supported»).
  - **Arreglo:** ahora la cita se acepta y el grounding se sigue rechazando. Con eso el agente respondió con la frase.
- **Tests:**
  - **SDK:** dominios y subdominios, validación de la política, `ref` sin inyección y la carpeta del perfil (nativo y Flatpak).
  - **Gateway:**
    - **Oferta:** apagado por defecto, qué se ofrece con y sin visión, y la imagen de `browser_screenshot`.
    - **Aprobación y límites:** qué acciones piden aprobación, PARAR y dominio no permitido (sin abrir el navegador), ajustes inválidos y solo administradores.
  - **App:** la elección del navegador y el guardado; la franja en vivo con su miniatura.
- **Pendiente:**
  - **Tests CDP:** no hay tests con un servidor CDP falso de las herramientas (el cliente CDP sí los tiene).
  - **Otros sistemas:** Windows y macOS no están probados.
  - **Navegadores sin probar:** Edge, Chromium nativo y Chrome (detectado, pero no abierto).

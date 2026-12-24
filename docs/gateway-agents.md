# Cómo trabaja Bee en el gateway: herramientas por turno y especialistas

El coordinador (Bee) hace el trabajo él solo y busca las herramientas que necesita. Los especialistas son un relevo para cuando se atasca. En HiveDB se guarda todo, pero en cada turno el modelo solo recibe lo que hace falta.

Código: `crates/hive-gateway/src/` (`capabilities.rs`, `stuck.rs`, `work.rs`, `exact.rs`, `notes.rs`, `coordinator.rs`, `turn_context.rs` y `App::select` en `config.rs`).

## Herramientas por turno (`search_knowledge`)

- **Al empezar un turno** el coordinador solo ve las básicas: `search_knowledge`, `save_note`, `calculate` y, si tiene carpeta, `send_file`.
- **El resto se busca.** `search_knowledge` consulta un índice de HiveDB (texto, con palabras en español e inglés) y devuelve hasta 3 grupos de herramientas con sus instrucciones, y hasta 8 herramientas MCP sueltas. Lo encontrado se puede usar en ese mismo turno; el siguiente empieza otra vez con las básicas.
- **Grupos:** panel, MCP, conectores, OCR, imágenes, video, Gmail, Calendar, Drive, documentos de Office y PDF, archivos, web, escritorio, navegador y especialistas. Solo están los que se pueden usar: servicio conectado, ajuste encendido, carpeta elegida.
- **Con 8 herramientas o menos** no se busca: se muestran todas, porque buscar costaría una llamada más.
- **El motor conoce siempre el catálogo entero** y valida cada llamada. Solo cambia lo que se le muestra al modelo.
- **Si el mensaje nombra una herramienta** (el de un documento adjunto lo hace), su grupo aparece sin buscar.

## Especialistas

Cada uno tiene la **lista fija** de su ficha (`tool_allowlist_json`, o `tools_json`; admite `fs_*`). No buscan herramientas y solo se ejecuta lo que su lista permite. Trabajan en su carpeta o, si no tienen, en la del coordinador.

- **Sin lista** (los que crea la persona): solo responden texto.
- **Con lista, pero sin ninguna de sus herramientas en esta versión:** no se ofrecen. Hoy les pasa al Operador de APIs (`api_request`) y al de cron (`cron.*`).
- **Con parte de sus herramientas:** el coordinador ve lo que pueden hacer de verdad. El Ingeniero de software, por ejemplo, trabaja con archivos, pero aún no tiene `cli_exec`.

## Cuándo entra un especialista

| Situación | Qué pasa |
|---|---|
| Turno normal | La delegación no se muestra. El coordinador puede buscarla («especialista»). |
| La persona lo pide («especialista», «delega» o su nombre) | Se muestra desde el principio, sin límite de relevos. |
| Hive detecta un atasco | Se muestra con el motivo y la lista de especialistas. Aparece un aviso en la actividad. |
| Ya hubo un relevo en el turno | No hay otro (`RELAY_USED`): el coordinador termina o explica qué falta. |

**Un atasco** se mide leyendo los pasos del turno, sin llamadas al modelo:

- 3 fallos seguidos, o 5 en total;
- la misma acción repetida con el mismo resultado;
- 2 búsquedas de herramientas sin resultado;
- 25 pasos.

Lo que la persona o la política no autorizan (`refused`) no cuenta como fallo: un «no» de la persona no se rodea delegando.

**El relevo lleva lo ya hecho:** la petición original y los últimos 12 pasos, con su resultado y si salieron bien, fallaron o no se autorizaron. Así el especialista no empieza de cero ni repite un envío.

**En tu propio gateway (npm):** `relayState({ request, steps, specialists, delegateTool })` aplica estas mismas reglas. Devuelve si hay que ofrecer la delegación (`offer`), qué decirle al modelo (`instructions`) y lo que acompaña el encargo (`handoff`). El anfitrión clasifica cada paso y decide cómo delegar. Si el relevo ocurrió en otro turno, pasa `used: true`.

**Si el especialista llega a su límite**, el coordinador recibe el motivo y continúa. Un corte a mitad de una operación sigue siendo incierto y detiene el turno, como explica [Gateway con delegación durable](gateway-durable-delegation.md).

### Delegar siempre

Se conserva el modo anterior, en el que el coordinador reparte de entrada. Aún no tiene botón en la app:

```
POST /api/tools/task_delegate/toggle   {"active": true, "mode": "always"}
```

`"mode": "backup"` vuelve al relevo, que es lo habitual. `"active": false` apaga la delegación.

## Contexto de cada turno

- Los últimos 15 textos de la conversación y hasta 3 mensajes más antiguos que HiveDB encuentra relacionados con lo que se pregunta.
- Los resultados de herramientas pertenecen a su turno y no viajan al siguiente. Dentro del turno, los 3 últimos pasos van enteros y los anteriores, recortados.
- **Notas:** `save_note` guarda `clave: valor` en la colección `scratchpad` de esa conversación, y las notas van en todos sus turnos (hasta 30, y 6000 caracteres). Se leen en `GET /api/notes`. No pasan a otras conversaciones.
- Si aun así no cabe en la ventana del modelo, se recorta lo más antiguo de la petición; lo guardado no cambia.

**Cambiar ajustes no bloquea las conversaciones:** siguen con el modelo, las herramientas y el prompt actuales, y conservan sus mensajes. Un turno en marcha termina con los que empezó.

## Archivos y web

- `fs_*` trabaja solo dentro de la carpeta del agente. Sin carpeta elegida no se ofrece.
- `web_search` usa DuckDuckGo y `web_fetch` lee una página como texto (hasta 12 000 caracteres). No abren direcciones de este equipo ni de la red local; `HIVE_WEB_ALLOW_LOCAL=1` lo permite y es solo para pruebas.
- `office_write_*` crea Word, Excel, PowerPoint y PDF desde cero.

## Cálculo exacto

Los modelos se equivocan al sumar o al juntar datos de cabeza, y esos fallos no los ve nadie porque ninguna herramienta falla. Estas tres lo hacen con decimales exactos y sin llamadas al modelo:

| Herramienta | Para qué | Cuándo se ve |
|---|---|---|
| `calculate` | Operaciones, porcentajes, `sum`, `avg`, `min`, `max`, `count`, `abs`, `round` | Siempre |
| `fs_query_table` | Filtrar (`where`), quitar repetidas (`unique_by`), agrupar (`group_by`) y totalizar varias tablas CSV, TSV, Excel o JSON a la vez | Con archivos o documentos |
| `fs_extract_text` | Sacar con una expresión regular trozos de varios archivos y unirlos en el orden pedido | Con archivos o documentos |

- **El orden es** `where`, después `unique_by` y después los totales.
- **Los números se leen como los escribe cada columna de cada archivo:** `1.234,50`, `1,234.50`, `12 €` o `(40.25)`. Si no se puede saber si `1.234` lleva miles o decimales, lo avisa y se decide con `decimal`.
- **Nada se omite en silencio.** `notes` dice qué celdas no eran números, qué claves se repiten con datos distintos y qué hoja se usó; `counted`, cuántas filas se leyeron, cumplieron y se quitaron por repetidas.
- **Límites:** 200 archivos, 16 MB por archivo de texto y 500 000 filas. No cruza dos tablas entre sí.
- Un especialista que puede usar `fs_read` tiene también las dos de archivos.

## Las instrucciones del coordinador

Están en `crates/hive-gateway/src/coordinator.md`. Un perfil nuevo las recibe al crear su primer agente. Al arrancar, el gateway también las pone a un coordinador que tenga vacías las suyas o una versión publicada por el Hive original, reconocida por su huella, y guarda la anterior en `system_prompt_previous`. **Unas instrucciones escritas o retocadas por la persona no se tocan nunca.**

## Qué midió la comparación (21/12/2026)

Mismas tareas con comprobación automática, en una copia de prueba: Bee solo, modo inteligente (`backup`) y delegar siempre (`always`). 5 tareas difíciles, dos veces por modo, y 6 fáciles, una vez.

| Modelo | Tareas | Bee solo | Inteligente | Delegar siempre |
|---|---|---|---|---|
| Qwen4 35B | difíciles | 8/10 · 61 s | 9/10 · 65 s | 6/10 · 221 s |
| Qwen4 35B | fáciles | 6/6 · 41 s | 5/6 · 30 s | 6/6 · 83 s |
| Gemini 3.8 Flash | difíciles | 9/10 · 56 s · 0,94 $ | 9/10 · 64 s · 1,18 $ | 10/10 · 156 s · 2,57 $ |
| Gemini 3.8 Flash | fáciles | 6/6 · 49 s · 0,39 $ | 6/6 · 24 s · 0,22 $ | 5/6 · 85 s · 0,91 $ |

Aciertos, segundos de media por tarea y coste total del grupo.

- **Delegar siempre** tarda entre 2 y 4 veces más y no acierta más en conjunto (27 de 32, frente a 29 de 32 en los otros dos).
- **El relevo no llegó a usarse.** El atasco se detectó en 5 de las 32 pruebas del modo inteligente y Bee terminó bien las 5 sin especialista. No hay datos de que el relevo rescate tareas.
- **Bee solo y el modo inteligente empatan.** Su diferencia no viene del relevo: el modo inteligente tolera 4 resultados idénticos y Bee solo, 2.
- **Fallos de cálculo:** en las pistas (los dos modelos) y en una suma de pedidos (Qwen4), el modelo leyó los archivos y se equivocó al juntar o sumar los datos. La detección de atasco no ve estos fallos, porque ninguna herramienta falla.
- El fallo del Excel era de la herramienta: con encabezados distintos de las claves dejaba la columna vacía. Ahora devuelve un error.

Son pocas pruebas: una diferencia de uno o dos aciertos puede ser azar. Las fáciles de Qwen4 en modo inteligente se midieron en otra tanda, y durante parte de las de Gemini el equipo estaba compilando, así que los tiempos son orientativos.

### Con cálculo exacto e instrucciones nuevas (22/12/2026)

Modo inteligente, mismas tareas más dos nuevas: una factura con descuento e IVA y una encuesta en JSON.

- **Primera pasada:** Qwen4, 24 de 24; Gemini 3.8 Flash, 15 de 16 (falló una de pistas por unir las letras de cabeza).
- **Tras corregir lo que se vio en los pasos:** Gemini, 6 de 6 en pistas y pedidos, y usó `fs_extract_text` en las tres de pistas. Qwen4 falló una de cuatro citas: se detuvo por repetir la misma acción.
- **El relevo ya se ha usado:** en dos citas con Qwen4 un especialista terminó el formulario en el que el coordinador se había atascado.
- **Lo que se corrigió:** en la primera de esas citas el coordinador volvió a enviar el formulario para comprobarlo y creó una reserva doble. Desde entonces el aviso del relevo y las instrucciones dicen que comprobar es mirar; en las cuatro citas siguientes no hubo ninguna repetida. Es una instrucción al modelo, no un bloqueo.

## Pendiente

- Cruzar dos tablas (por ejemplo, horas con tarifas) en `fs_query_table`.
- Faltan las herramientas de código, API, audio y cron, y elegir «delegar siempre» desde la app.

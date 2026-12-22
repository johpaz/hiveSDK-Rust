# Implementar un agente con el SDK en Rust

Guía para usar `hive-agent-core` desde tu propio programa en Rust. Para JavaScript y Python, empieza por el [README](../README.es.md).

Los dos ejemplos de esta guía están en el repositorio y compilan con él:

- [`examples/agent.rs`](../crates/hive-core/examples/agent.rs): un agente en memoria con una herramienta propia y texto en vivo.
- [`examples/durable_agent.rs`](../crates/hive-core/examples/durable_agent.rs): una conversación guardada en HiveDB.

## Instalar

Necesitas Rust 1.100 o posterior.

```toml
[dependencies]
hive-agent-core = "0.1"
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

`SessionStore::reconfigure_to` (cambiar los ajustes de una conversación guardada) es posterior a la 0.1.2 publicada: hasta la próxima versión, usa el repositorio como dependencia `path`.

| Feature | Qué añade |
|---|---|
| (ninguna) | Motor, proveedores, sesiones en HiveDB, MCP, objetivos y política |
| `tools` | Archivos, comandos, web, Office y Obscura ([herramientas nativas](native-tools.md)) |
| `images` | Convertir y reducir imágenes |
| `harness` | Cola durable y [delegación a especialistas](durable-delegation.md) |
| `scheduler` | [Fechas, intervalos y cron](native-scheduler.md) |
| `services` | [Catálogo, memoria y secretos](embedded-services.md) |
| `user-browser` | [El navegador de la persona](user-browser.md) |
| `computer-use` | [Pantalla, ratón y teclado](computer-use.md) |

## La idea: el motor decide, tu programa ejecuta

`Engine` no llama a nadie. Dice cuál es el siguiente paso (`Action`), tu programa lo hace y le devuelve el resultado:

| `Action` | Qué haces | Qué le devuelves |
|---|---|---|
| `Model { request }` | Llamar al modelo con `NativeProvider::start` | `accept_reply(reply)` |
| `Tool { call }` | Ejecutar tu herramienta | `accept_tool(&call.id, resultado)` |
| `ToolRejected { .. }` | Nada: los argumentos no cumplen el esquema | `accept_rejection()` |
| `Complete { content, .. }` | Mostrar la respuesta | — |
| `Stopped { reason, .. }` | Explicar qué límite se alcanzó | — |

Por eso puedes pedir permiso antes de una herramienta, cancelar o registrar cada paso sin cambiar el motor.

## 1. Un agente en memoria

```bash
HIVE_BASE_URL=https://api.openai.com/v1 HIVE_MODEL=<modelo> HIVE_API_KEY=<clave> \
  cargo run -p hive-agent-core --example agent -- "Suma 2 y 3 con la herramienta"
```

Lo esencial de [`agent.rs`](../crates/hive-core/examples/agent.rs):

```rust
let mut engine = Engine::with_policy(modelo, Some(sistema), vec![add], 8, policy)?;
engine.start(prompt)?;
loop {
    match engine.action().clone() {
        Action::Model { request } => { /* stream de NativeProvider */ engine.accept_reply(reply)?; }
        Action::Tool { call } => engine.accept_tool(&call.id, run_tool(&call))?,
        Action::ToolRejected { .. } => engine.accept_rejection()?,
        Action::Complete { .. } => break,
        Action::Stopped { reason, .. } => return Err(format!("{reason:?}").into()),
        Action::Idle => unreachable!(),
    }
}
```

- **Tu herramienta falló:** devuelve `{"ok": false, "error": "…"}` como resultado. El modelo lo lee y puede corregirse.
- **Otra pregunta en la misma conversación:** vuelve a llamar a `engine.start` tras `Complete`.
- **Cancelar una respuesta:** `stream.cancel()`, o suelta el `stream`.

### Proveedores

`NativeProvider::from_json` elige el protocolo con `kind`: `openai_compatible`, `anthropic`, `gemini`, `ollama` o `hiveagents`. Cada uno se explica en [proveedores](providers.md). La clave se pasa en `api_key`; léela del entorno o de un almacén de secretos, no del código.

## 2. Una conversación que no se pierde

```bash
cargo run -p hive-agent-core --example durable_agent -- ./datos "Me llamo Ana"
cargo run -p hive-agent-core --example durable_agent -- ./datos "¿Cómo me llamo?"
```

[`durable_agent.rs`](../crates/hive-core/examples/durable_agent.rs) usa `SessionStore` (la base de datos) y `DurableEngineHandle` (una conversación, identificada por inquilino, agente y sesión). El ciclo es el mismo, pero se guarda cada paso:

`begin_run` → (`claim` → hacer el paso → `advance`) … → `commit`

- **`claim` antes de actuar** deja escrito que algo iba a ocurrir. Si el programa muere ahí, al reabrir se sabe que pudo ejecutarse y no se repite a ciegas.
- **Un solo proceso por carpeta.** Comparte el `SessionStore` entre todas las conversaciones.
- **`dispatch` escribe en disco:** en un servidor asíncrono, llámalo dentro de `tokio::task::spawn_blocking`.

### Al reabrir

| Error | Qué significa | Qué hacer |
|---|---|---|
| `SessionConfigMismatch` | Cambiaron el modelo, el prompt, las herramientas o la política | `store.reconfigure_to(agente, sesión, &config)` conserva los mensajes |
| `SessionInterrupted` | El programa terminó a mitad de un turno | Continuar con `resume: true` y `resume_run`, cerrarlo con lo hecho (`settle_run`) o descartarlo (`recover`) |
| `SessionOperationUncertain` | Una llamada empezó y no consta su resultado | Comprobar qué pasó fuera antes de resolverla; ver [checkpoints](checkpoints.md) |

`settle_run` se niega si había una herramienta en curso, porque pudo tener efecto.

### Si el proveedor rechaza la petición

`Error::ProviderRefused` significa que contestó que no y no ejecutó nada. Con `{"op":"abandon_refused","execution_id":…}` la conversación vuelve a admitir mensajes, siempre que el turno no haya ejecutado herramientas. Un corte o un timeout son distintos: no se sabe qué pasó.

## 3. Herramientas ya hechas

Con la feature `tools`:

```rust
use hive_agent_core::{provider::CancellationToken, tools::{NativeTools, ToolsConfig}};

let tools = NativeTools::new(ToolsConfig::new("./carpeta-de-trabajo"))?;
let definitions = tools.tool_definitions(); // dáselas a Engine
// En Action::Tool:
let result = tools.execute_tool(&call.name, call.arguments, &CancellationToken::new()).await;
```

Los archivos no salen de esa carpeta. Los comandos, la web, Office, el navegador y el escritorio están apagados hasta que los configuras.

## 4. Límites

`LoopPolicy` acota cada turno. Lo habitual es fijar:

- `max_output_tokens`: lo máximo que se pide en cada respuesta;
- `max_tool_calls` (16 si no se indica) y el número de llamadas al modelo que recibe `Engine`;
- `max_run_ms`: tiempo total del turno;
- `max_identical_tool_results` (2 si no se indica): para el turno si repite lo mismo sin avanzar. En una herramienta que se consulta a propósito varias veces, usa `allow_repeated_results: true`.

El detalle está en [presupuestos](budgets.md) y [política de herramientas](policy.md).

## 5. Muchas herramientas y especialistas

Con decenas de herramientas, mandarlas todas en cada llamada gasta contexto. El gateway de Hive resuelve esto con el motor tal cual: `Engine` conoce el catálogo entero y, antes de llamar al proveedor, se filtra `request.tools` para mostrar solo las básicas y las que el agente ha buscado. Los especialistas entran como relevo cuando se atasca.

Cómo se hace: [Cómo trabaja Bee](gateway-agents.md). Código: `crates/hive-gateway/src/capabilities.rs` y `stuck.rs`.

## Lista antes de publicar tu agente

- [ ] La clave no está en el código ni en los registros.
- [ ] Cada herramienta con efectos (enviar, pagar, borrar) pide confirmación a la persona.
- [ ] `Stopped` y los errores se explican a la persona, no se ocultan.
- [ ] Has probado a cerrar el programa a mitad de un turno y reabrirlo.
- [ ] El programa no reintenta por su cuenta una operación incierta.

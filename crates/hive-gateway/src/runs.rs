//! API de runs: lectura de las ejecuciones de los agentes (`agentRuns`), sus trazas, las tareas
//! delegadas y la narración del hilo. Es solo lectura. Nunca se devuelve `state_json` (el
//! checkpoint pesa hasta 1,5 MB) ni `pending_tool_calls_json`. Mismo JSON que el gateway TypeScript.
use crate::{Result, config, server};
use hivedb_core::HiveDB;
use serde_json::{Map, Value, json};

const MAX_LIMIT: u64 = 200;
const DEFAULT_LIMIT: u64 = 50;

fn num(row: &Value, field: &str) -> u64 {
    row[field].as_u64().unwrap_or(0)
}
fn opt(row: &Value, field: &str) -> Value {
    row.get(field).cloned().unwrap_or(Value::Null)
}

fn clamp_limit(raw: Option<&String>) -> u64 {
    match raw.and_then(|v| v.parse::<f64>().ok()) {
        Some(n) if n.is_finite() && n > 0.0 => (n.floor() as u64).clamp(1, MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    }
}

fn run_wire(row: &Value, now: u64) -> Value {
    let created = num(row, "created_at");
    let end = row["finished_at"]
        .as_u64()
        .filter(|v| *v > 0)
        .unwrap_or(now);
    json!({"id":row["id"],"threadId":row["thread_id"],"agentId":row["agent_id"],
        "channel":opt(row,"channel"),"kind":row["kind"],"status":row["status"],
        "iterationsUsed":num(row,"iterations_used"),"maxIterations":num(row,"max_iterations"),
        "turnsUsed":num(row,"turns_used"),"tokensUsed":num(row,"tokens_used"),
        "maxTokens":opt(row,"max_tokens"),"goal":opt(row,"goal"),"error":opt(row,"error"),
        "createdAt":created,"updatedAt":num(row,"updated_at"),
        "finishedAt":opt(row,"finished_at"),
        // Duración en ms; para corridas en curso, hasta ahora.
        "durationMs":end.saturating_sub(created)})
}

/// Corridas del usuario, ya filtradas, de la más reciente a la más antigua.
fn load_runs(
    db: &HiveDB,
    user: &str,
    agent: Option<&String>,
    status: Option<&String>,
    kind: Option<&String>,
) -> Result<Vec<Value>> {
    let is = |row: &Value, field: &str, want: Option<&String>| {
        want.is_none_or(|w| w.is_empty() || row[field] == w.as_str())
    };
    let mut rows: Vec<_> = config::docs(db, "agentRuns")?
        .into_iter()
        .filter(|r| r["user_id"] == user)
        .filter(|r| is(r, "agent_id", agent) && is(r, "status", status) && is(r, "kind", kind))
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(num(r, "created_at")));
    Ok(rows)
}

pub(crate) fn route(
    app: &config::App,
    path: &str,
    raw_query: &str,
    user: &str,
    now: u64,
) -> Result<Option<(u16, Value)>> {
    if !path.starts_with("/api/runs") {
        return Ok(None);
    }
    let q = server::query(raw_query)?;
    let db = &app.db;
    let reply = match path {
        "/api/runs" => {
            let limit = clamp_limit(q.get("limit")) as usize;
            // Cursor = `created_at` de la última fila de la página anterior.
            let cursor = q
                .get("cursor")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let all = load_runs(db, user, q.get("agentId"), q.get("status"), q.get("kind"))?;
            let rest: Vec<_> = all
                .iter()
                .filter(|r| cursor == 0 || num(r, "created_at") < cursor)
                .collect();
            let page = &rest[..rest.len().min(limit)];
            let next = if rest.len() > limit {
                page.last().map(|r| json!(num(r, "created_at")))
            } else {
                None
            };
            json!({"runs":page.iter().map(|r| run_wire(r, now)).collect::<Vec<_>>(),
                "nextCursor":next.unwrap_or(Value::Null)})
        }
        "/api/runs/stats" => {
            let docs = load_runs(db, user, q.get("agentId"), None, None)?;
            let mut by_status = Map::new();
            let (mut tokens, mut sum, mut finished) = (0u64, 0u64, 0u64);
            for d in &docs {
                let key = d["status"].as_str().unwrap_or_default().to_owned();
                let n = by_status.get(&key).and_then(Value::as_u64).unwrap_or(0);
                by_status.insert(key, json!(n + 1));
                tokens += num(d, "tokens_used");
                if let Some(end) = d["finished_at"].as_u64().filter(|v| *v > 0) {
                    sum += end.saturating_sub(num(d, "created_at"));
                    finished += 1;
                }
            }
            json!({"total":docs.len(),"byStatus":by_status,"tokens":tokens,
                "avgDurationMs":if finished > 0 { (sum as f64 / finished as f64).round() as u64 } else { 0 }})
        }
        _ => {
            let Some(id) = path
                .strip_prefix("/api/runs/")
                .filter(|s| !s.is_empty() && !s.contains('/'))
            else {
                return Ok(None);
            };
            // Mismo 404 para "no existe" y "no es tuyo".
            let Some(run) = db
                .col_get("agentRuns", id)?
                .map(|e| e.doc)
                .filter(|r| r["user_id"] == user)
            else {
                return Ok(Some((404, json!({"error":"not_found"}))));
            };
            let from = num(&run, "created_at");
            let to = run["finished_at"]
                .as_u64()
                .filter(|v| *v > 0)
                .unwrap_or(now);
            let in_window = |r: &Value| {
                r["thread_id"] == run["thread_id"]
                    && (from..=to + 1000).contains(&num(r, "created_at"))
            };
            let mut traces: Vec<_> = config::docs(db, "traces")?
                .into_iter()
                .filter(|t| in_window(t))
                .collect();
            traces.sort_by_key(|t| num(t, "created_at"));
            let traces: Vec<_> = traces.iter().map(|t| json!({"id":t["id"],"agentName":opt(t,"agent_name"),
                "tool":opt(t,"tool_used"),"input":opt(t,"input_summary"),"output":opt(t,"output_summary"),
                "success":opt(t,"success"),"error":opt(t,"error_message"),"durationMs":opt(t,"duration_ms"),
                "tokens":opt(t,"tokens_used"),"createdAt":opt(t,"created_at")})).collect();
            let tasks: Vec<_> = config::docs(db, "tasks")?
                .into_iter()
                .filter(|t| t["run_id"] == run["id"])
                .map(|t| {
                    json!({"id":t["id"],"name":opt(&t,"name"),"status":opt(&t,"status"),
                    "progress":opt(&t,"progress"),"result":opt(&t,"result"),"error":opt(&t,"error"),
                    "createdAt":opt(&t,"created_at"),"completedAt":opt(&t,"completed_at")})
                })
                .collect();
            let mut events: Vec<_> = config::docs(db, "narrationEvents")?
                .into_iter()
                .filter(|n| in_window(n))
                .collect();
            events.sort_by_key(|n| num(n, "created_at"));
            let narration: Vec<_> = events
                .iter()
                .take(200)
                .map(|n| {
                    json!({"id":n["id"],"kind":opt(n,"kind"),
                "status":opt(n,"status"),"agentName":opt(n,"agent_name"),"label":opt(n,"label"),
                "detail":opt(n,"detail"),"createdAt":opt(n,"created_at")})
                })
                .collect();
            // Checkpoint viejo o corrupto: queda en null.
            let acceptance = run["acceptance_json"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or(Value::Null);
            json!({"run":run_wire(&run, now),"acceptance":acceptance,"traces":traces,"tasks":tasks,"narration":narration})
        }
    };
    Ok(Some((200, reply)))
}

// ─── Escritura: el motor Rust persiste sus corridas con el mismo esquema que el núcleo TS ───────

/// Una corrida en curso: el hilo la identifica mientras dura el turno.
struct Active {
    id: String,
    tools: u64,
}
fn active() -> &'static std::sync::Mutex<std::collections::HashMap<String, Active>> {
    static ACTIVE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Active>>,
    > = std::sync::OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}
/// Identifica este arranque del proceso (el núcleo TS usa lo mismo para detectar corridas huérfanas).
fn boot_id() -> &'static str {
    static BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BOOT.get_or_init(|| uuid::Uuid::new_v4().to_string())
}
fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Abre la fila `agentRuns` del turno (estado `running`). Nunca falla: persistir es de mejor esfuerzo.
pub(crate) fn begin(app: &config::App, thread: &str, actor: &Value, max_iterations: u64) {
    let channel = app
        .db
        .col_get("conversationThreads", thread)
        .ok()
        .flatten()
        .map(|t| t.doc["channel"].clone())
        .filter(Value::is_string);
    let now = server::now();
    let id = uuid::Uuid::new_v4().to_string();
    let row = json!({"id":id,"thread_id":thread,"agent_id":actor["id"],"user_id":actor["user_id"],
        "channel":channel,"kind":"chat","status":"running","iterations_used":0,"max_iterations":max_iterations,
        "turns_used":1,"max_turns":null,"tokens_used":0,"max_tokens":null,"goal":null,"goal_check_tool":null,
        "goal_attempts":0,"state_json":"{}","state_bytes":2,"pending_tool_calls_json":null,"checkpointed_at":now,
        "boot_id":boot_id(),"lease_expires_at":0,"resume_policy":"mark_interrupted","acceptance_json":null,
        "epoch_json":null,"error":null,"created_at":now,"updated_at":now,"finished_at":null});
    if app
        .db
        .col_put("agentRuns", &id, &row, hivedb_core::PutOptions::default())
        .is_ok()
        && let Ok(mut all) = active().lock()
    {
        all.insert(thread.to_owned(), Active { id, tools: 0 });
    }
}

/// Cierra la corrida del hilo con su estado final.
pub(crate) fn finish(app: &config::App, thread: &str, status: &str, error: Option<&str>) {
    let Some(run) = active().lock().ok().and_then(|mut all| all.remove(thread)) else {
        return;
    };
    let Some(mut row) = app
        .db
        .col_get("agentRuns", &run.id)
        .ok()
        .flatten()
        .map(|e| e.doc)
    else {
        return;
    };
    let now = server::now();
    row["status"] = json!(status);
    row["error"] = error.map_or(Value::Null, |e| json!(clip(e, 2000)));
    row["iterations_used"] = json!(run.tools + 1);
    row["updated_at"] = json!(now);
    row["finished_at"] = json!(now);
    let _ = app.db.col_put(
        "agentRuns",
        &run.id,
        &row,
        hivedb_core::PutOptions::default(),
    );
}

/// Por qué falló el último turno del hilo; `None` si el último no falló.
pub(crate) fn last_failure(db: &HiveDB, thread: &str) -> Result<Option<String>> {
    Ok(config::docs(db, "agentRuns")?
        .into_iter()
        .filter(|row| row["thread_id"] == thread)
        .max_by_key(|row| row["created_at"].as_u64())
        .filter(|row| row["status"] == "failed")
        .and_then(|row| row["error"].as_str().map(str::to_owned)))
}

/// Al arrancar, toda corrida `running` es huérfana (el proceso anterior murió): pasa a `interrupted`.
pub(crate) fn reconcile(db: &HiveDB) -> Result<()> {
    let now = server::now();
    for mut row in config::docs(db, "agentRuns")? {
        if row["status"] == "running" && row["boot_id"] != boot_id() {
            row["status"] = json!("interrupted");
            row["updated_at"] = json!(now);
            row["finished_at"] = json!(now);
            let id = config::string(&row, "id")?.to_owned();
            db.col_put("agentRuns", &id, &row, hivedb_core::PutOptions::default())?;
        }
    }
    Ok(())
}

/// Anota una llamada a tool como `traces` y devuelve la evidencia para el oráculo.
pub(crate) fn record_tool(
    app: &config::App,
    context_thread: &str,
    actor: &Value,
    tool: &str,
    arguments: &Value,
    result: &Value,
) -> Value {
    let evidence = crate::oracle::evidence(tool, result);
    if let Ok(mut all) = active().lock()
        && let Some(run) = all.get_mut(context_thread)
    {
        run.tools += 1;
    }
    let id = uuid::Uuid::new_v4().to_string();
    let ok = evidence["ok"] == true;
    let mut input = arguments.clone();
    if let Some(object) = input.as_object_mut() {
        object.remove("data");
    }
    let row = json!({"id":id,"thread_id":context_thread,"agent_id":actor["id"],
        "agent_name":actor["name"].as_str().unwrap_or_default(),"tool_used":tool,
        "input_summary":if input.is_null() { String::new() } else { clip(&input.to_string(), 500) },
        "output_summary":evidence["excerpt"].as_str().map(|t| clip(t, 500)).unwrap_or_default(),
        "success":ok,"error_message":if ok { Value::Null } else { json!(clip(result["error"].as_str().unwrap_or("falló"), 500)) },
        "duration_ms":null,"tokens_used":null,"created_at":server::now()});
    let _ = app
        .db
        .col_put("traces", &id, &row, hivedb_core::PutOptions::default());
    evidence
}

/// Anota como `tasks` las consultas a especialistas de una delegación terminada (`tool_result` de delegation.rs).
pub(crate) fn record_tasks(app: &config::App, thread: &str, actor: &Value, result: &Value) {
    let Some(run) = active()
        .lock()
        .ok()
        .and_then(|all| all.get(thread).map(|r| r.id.clone()))
    else {
        return;
    };
    let items: Vec<&Value> = match result["results"].as_array() {
        Some(list) => list.iter().collect(),
        None => vec![result],
    };
    let now = server::now();
    for item in items {
        let id = item["task_id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let ok = item["ok"] == true;
        let worker = item["worker_id"].as_str().unwrap_or_default();
        let row = json!({"id":format!("{run}:{id}"),"agent_id":actor["id"],"name":format!("Consulta a {worker}"),
            "description":null,"status":if ok { "completed" } else { "failed" },"progress":if ok { 100 } else { 0 },
            "result":item["content"].as_str().map(|t| clip(t, 4000)),
            "error":if ok { Value::Null } else { json!(clip(item["error"].as_str().unwrap_or("falló"), 1000)) },
            "metadata":null,"job_id":item["job_id"],"run_id":run,"thread_id":thread,"started_at":now,
            "attempts":1,"created_at":now,"updated_at":now,"completed_at":now});
        let rid = row["id"].as_str().unwrap_or_default().to_owned();
        let _ = app
            .db
            .col_put("tasks", &rid, &row, hivedb_core::PutOptions::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hivedb_core::PutOptions;

    fn run(id: &str, over: Value) -> Value {
        let mut base = json!({"id":id,"thread_id":"u1/webchat/me","agent_id":"bee","user_id":"u1","channel":"webchat",
            "kind":"chat","status":"completed","iterations_used":2,"max_iterations":10,"turns_used":1,"max_turns":null,
            "tokens_used":100,"max_tokens":null,"goal":null,"state_json":"{\"secret\":true}","pending_tool_calls_json":null,
            "acceptance_json":null,"error":null,"created_at":1000,"updated_at":1000,"finished_at":1500});
        for (k, v) in over.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }
    fn app() -> (tempfile::TempDir, std::sync::Arc<config::App>) {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = std::sync::Arc::new(config::App::open(home.path().to_owned()).unwrap());
        for (id, over) in [
            ("r1", json!({})),
            (
                "r2",
                json!({"agent_id":"dev","status":"failed","error":"boom","created_at":2000,"finished_at":2400,"tokens_used":50}),
            ),
            ("r3", json!({"user_id":"otro","created_at":3000})),
        ] {
            app.db
                .col_put("agentRuns", id, &run(id, over), PutOptions::default())
                .unwrap();
        }
        (home, app)
    }
    fn get(app: &config::App, path: &str, query: &str) -> (u16, Value) {
        route(app, path, query, "u1", 9000).unwrap().unwrap()
    }
    fn ids(v: &Value) -> Vec<&str> {
        v["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn lista_solo_las_del_usuario_recientes_primero_y_sin_checkpoint() {
        let (_h, app) = app();
        let body = get(&app, "/api/runs", "").1;
        assert_eq!(ids(&body), ["r2", "r1"]);
        assert!(!body.to_string().contains("secret"));
        assert_eq!(body["runs"][0]["durationMs"], 400);
        assert_eq!(body["runs"][0]["threadId"], "u1/webchat/me");
    }

    #[test]
    fn filtra_por_agente_y_estado_y_pagina_con_cursor() {
        let (_h, app) = app();
        assert_eq!(ids(&get(&app, "/api/runs", "agentId=dev").1), ["r2"]);
        assert_eq!(ids(&get(&app, "/api/runs", "status=completed").1), ["r1"]);
        let p1 = get(&app, "/api/runs", "limit=1").1;
        assert_eq!(
            (ids(&p1), p1["nextCursor"].clone()),
            (vec!["r2"], json!(2000))
        );
        let p2 = get(&app, "/api/runs", "limit=1&cursor=2000").1;
        assert_eq!(
            (ids(&p2), p2["nextCursor"].clone()),
            (vec!["r1"], Value::Null)
        );
    }

    #[test]
    fn stats_agrega_estados_tokens_y_duracion_media() {
        let (_h, app) = app();
        let s = get(&app, "/api/runs/stats", "").1;
        assert_eq!(
            (
                s["total"].clone(),
                s["tokens"].clone(),
                s["avgDurationMs"].clone()
            ),
            (json!(2), json!(150), json!(450))
        );
        assert_eq!(s["byStatus"], json!({"completed":1,"failed":1}));
    }

    #[test]
    fn detalle_incluye_traces_de_la_ventana_y_404_para_ajenas() {
        let (_h, app) = app();
        for (id, tool, at) in [("t1", "web_search", 1200), ("t2", "fuera", 9000)] {
            app.db.col_put("traces", id, &json!({"id":id,"thread_id":"u1/webchat/me","agent_name":"Bee","tool_used":tool,
                "input_summary":"q","output_summary":"ok","success":true,"error_message":null,"duration_ms":12,"tokens_used":5,"created_at":at}), PutOptions::default()).unwrap();
        }
        let ok = get(&app, "/api/runs/r1", "").1;
        let tools: Vec<_> = ok["traces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["tool"].as_str().unwrap())
            .collect();
        assert_eq!(tools, ["web_search"]);
        assert_eq!(ok["run"]["id"], "r1");
        assert_eq!(get(&app, "/api/runs/r3", "").0, 404);
        assert_eq!(get(&app, "/api/runs/zzz", "").0, 404);
    }
}

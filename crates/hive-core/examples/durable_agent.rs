//! A conversation kept in HiveDB: every step is saved before and after it happens. Run it twice and the second
//! time the model still has the first messages.
//!
//! ```text
//! HIVE_BASE_URL=... HIVE_MODEL=... HIVE_API_KEY=... \
//!     cargo run -p hive-agent-core --example durable_agent -- ./data "My name is Ana"
//! ```
//! See docs/getting-started-rust.md.
use hive_agent_core::{
    Action, Error,
    durable_handle::DurableEngineHandle,
    provider::{ModelEvent, NativeProvider},
    sessions::SessionStore,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// One command to the conversation. It writes to disk: on a busy async server use `spawn_blocking`.
fn send(conversation: &DurableEngineHandle, command: Value) -> Result<Value, Error> {
    Ok(serde_json::from_str(
        &conversation.dispatch(&command.to_string())?,
    )?)
}

fn run_tool(name: &str, _arguments: &Value) -> Value {
    match name {
        "today" => json!({"ok":true,"unix_seconds":std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map(|now| now.as_secs()).unwrap_or_default()}),
        other => json!({"ok":false,"error":format!("unknown tool {other}")}),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = args.next().ok_or("usage: durable_agent FOLDER MESSAGE")?;
    let message = args.next().ok_or("usage: durable_agent FOLDER MESSAGE")?;
    let provider = NativeProvider::from_json(
        &json!({"kind":"openai_compatible","base_url":std::env::var("HIVE_BASE_URL")?,
            "api_key":std::env::var("HIVE_API_KEY").ok()})
        .to_string(),
    )?;
    let settings = json!({"op":"create","model":std::env::var("HIVE_MODEL")?,
        "system":"You are a concise assistant.","max_turns":8,
        "tools":[{"name":"today","description":"The current time","parameters":{"type":"object","additionalProperties":false}}],
        "policy":{"max_output_tokens":1024}})
    .to_string();

    // One store per folder and process, shared by all its conversations.
    let store = Arc::new(Mutex::new(Some(SessionStore::open(
        &folder,
        "my-company".into(),
    )?)));
    let open = || {
        DurableEngineHandle::open(
            store.clone(),
            "assistant".into(),
            "conversation-1".into(),
            &settings,
            false,
        )
    };
    let conversation = match open() {
        // The model, the prompt or the tools changed since last time: keep the messages, use the new ones.
        Err(Error::SessionConfigMismatch) => {
            let guard = store.lock().map_err(|_| "store lock")?;
            guard.as_ref().ok_or("store closed")?.reconfigure_to(
                "assistant",
                "conversation-1",
                &settings,
            )?;
            drop(guard);
            open()?
        }
        // SESSION_INTERRUPTED: the program ended in the middle of a turn. See the guide before going on.
        other => other?,
    };

    let mut frame = send(&conversation, json!({"op":"begin_run","prompt":message}))?;
    loop {
        let action: Action = serde_json::from_value(frame["action"].clone())?;
        match action {
            Action::Model { .. } | Action::Tool { .. } => {
                // `claim` writes down that it is about to happen. If the program dies here, on reopening it is
                // known that this may have run, and it is not repeated blindly.
                frame = send(&conversation, json!({"op":"claim"}))?;
                let execution = frame["operation"]["execution_id"].clone();
                let outcome = match serde_json::from_value(frame["action"].clone())? {
                    Action::Model { request } => {
                        let stream = provider.start(request, false);
                        let mut reply = None;
                        while let Some(event) = stream.next().await? {
                            if let ModelEvent::Reply { reply: whole } = event {
                                reply = Some(whole);
                            }
                        }
                        json!({"type":"model","reply":reply.ok_or("the provider closed without a reply")?})
                    }
                    Action::Tool { call } => {
                        json!({"type":"tool","result":run_tool(&call.name, &call.arguments)})
                    }
                    _ => unreachable!("claim keeps the action"),
                };
                frame = send(
                    &conversation,
                    json!({"op":"advance","execution_id":execution,"outcome":outcome}),
                )?;
            }
            Action::ToolRejected { .. } => frame = send(&conversation, json!({"op":"reject"}))?,
            Action::Complete { content, .. } => {
                send(&conversation, json!({"op":"commit"}))?;
                println!("{content}");
                return Ok(());
            }
            Action::Stopped { reason, .. } => {
                send(&conversation, json!({"op":"commit"}))?;
                return Err(format!("stopped: {reason:?}").into());
            }
            Action::Idle => unreachable!("a turn was started"),
        }
    }
}

//! A small agent: a model, one tool of your own and the loop that joins them. In memory.
//!
//! ```text
//! HIVE_BASE_URL=https://api.openai.com/v1 HIVE_MODEL=... HIVE_API_KEY=... \
//!     cargo run -p hive-agent-core --example agent -- "Add 2 and 3 using the tool"
//! ```
//! Any OpenAI-compatible server works; without `HIVE_API_KEY` no key is sent. See docs/getting-started-rust.md.
use hive_agent_core::{
    Action, Engine, LoopPolicy, Tool, ToolCall,
    provider::{ModelEvent, NativeProvider},
};
use serde_json::{Value, json};
use std::io::Write;

/// Your tools. What goes wrong is told to the model, which can correct itself.
fn run_tool(call: &ToolCall) -> Value {
    match call.name.as_str() {
        "add" => {
            let number = |name: &str| call.arguments[name].as_f64().unwrap_or_default();
            json!({"ok":true,"sum":number("a") + number("b")})
        }
        other => json!({"ok":false,"error":format!("unknown tool {other}")}),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let prompt = std::env::args()
        .nth(1)
        .unwrap_or("Add 2 and 3 using the tool".into());
    let provider = NativeProvider::from_json(
        &json!({"kind":"openai_compatible","base_url":std::env::var("HIVE_BASE_URL")?,
            "api_key":std::env::var("HIVE_API_KEY").ok()})
        .to_string(),
    )?;
    let add = Tool {
        name: "add".into(),
        description: "Add two numbers".into(),
        parameters: json!({"type":"object","required":["a","b"],"additionalProperties":false,
            "properties":{"a":{"type":"number"},"b":{"type":"number"}}}),
        allow_repeated_results: false,
    };
    let policy = LoopPolicy {
        max_output_tokens: Some(1024),
        ..Default::default()
    };
    let mut engine = Engine::with_policy(
        std::env::var("HIVE_MODEL")?,
        Some("You are a concise assistant.".into()),
        vec![add],
        8, // model calls per turn
        policy,
    )?;

    engine.start(prompt)?;
    loop {
        // The engine decides what comes next; the program does it and reports back.
        match engine.action().clone() {
            Action::Model { request } => {
                let stream = provider.start(request, true);
                let mut reply = None;
                while let Some(event) = stream.next().await? {
                    match event {
                        ModelEvent::TextDelta { text } => {
                            print!("{text}");
                            std::io::stdout().flush()?;
                        }
                        ModelEvent::Reply { reply: whole } => reply = Some(whole),
                        _ => {}
                    }
                }
                engine.accept_reply(reply.ok_or("the provider closed without a reply")?)?;
            }
            Action::Tool { call } => {
                let result = run_tool(&call);
                engine.accept_tool(&call.id, result)?;
            }
            // Arguments that do not match the schema: the model is told, and nothing runs.
            Action::ToolRejected { .. } => engine.accept_rejection()?,
            Action::Complete { stats, .. } => {
                println!(
                    "\n[{} model calls, {} tool calls]",
                    stats.model_calls, stats.tool_calls
                );
                return Ok(());
            }
            Action::Stopped { reason, .. } => return Err(format!("stopped: {reason:?}").into()),
            Action::Idle => unreachable!("a turn was started"),
        }
    }
}

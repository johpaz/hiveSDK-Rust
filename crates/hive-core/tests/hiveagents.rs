use hive_agent_core::provider::NativeProvider;
use serde_json::json;

#[test]
fn native_hiveagents_adapter_accepts_hive_context_and_manages_model_lifecycle() {
    let config = json!({"kind":"hiveagents","base_url":"https://fixture.invalid/v1",
        "api_key":"test-only","context_window":32768});
    assert!(
        NativeProvider::from_json(&config.to_string()).is_ok(),
        "HiveAgents needs its own native adapter; generic OpenAI omits loading and the local alias"
    );
}

#[test]
fn hiveagents_rejects_invalid_context_before_contacting_the_backend() {
    let config = json!({"kind":"hiveagents","base_url":"https://fixture.invalid/v1","api_key":null,"context_window":0});
    assert!(NativeProvider::from_json(&config.to_string()).is_err());
}

// This wire test needs TCP loopback. The lifecycle unit tests run without sockets.
#[tokio::test]
async fn wire_cold_backend_loads_the_gguf_then_infers_once_using_local() {
    use hive_agent_core::{ModelRequest, provider::ModelEvent};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for step in 0..6 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(socket.read_u8().await.unwrap());
            }
            let header = String::from_utf8(header).unwrap().to_lowercase();
            assert!(header.contains("authorization: bearer test-only"));
            assert!(!header.contains("x-stainless-"));
            assert!(!header.contains("user-agent:"));
            let len = header
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |s| s.trim().parse::<usize>().unwrap());
            let mut body = vec![0; len];
            socket.read_exact(&mut body).await.unwrap();
            let response=match step {
                0=>{assert!(header.starts_with("get /api/status "));json!({"loaded":false})},
                // The model's folder says which file lets it see pictures; both lists are asked for at once.
                1|2=>if header.starts_with("get /api/models ") {
                    json!([{"name":"Qwen.gguf","path":"/m/qwen/Qwen.gguf"}])
                } else {
                    assert!(header.starts_with("get /api/projectors "));
                    json!([{"name":"mmproj.gguf","path":"/m/other/mmproj.gguf"},{"name":"mmproj.gguf","path":"/m/qwen/mmproj.gguf"}])
                },
                3=>{
                    assert!(header.starts_with("post /api/load "));
                    let value:serde_json::Value=serde_json::from_slice(&body).unwrap();
                    assert_eq!(value,json!({"model":"Qwen.gguf","config":{"ctx":32768,"mmproj":"/m/qwen/mmproj.gguf"}}));
                    json!({"success":true})
                },
                4=>{assert!(header.starts_with("get /api/status "));json!({"loaded":true,"model":{"name":"Qwen.gguf"}})},
                _=>{
                    assert!(header.starts_with("post /v1/chat/completions "));
                    let value:serde_json::Value=serde_json::from_slice(&body).unwrap();
                    assert_eq!(value["model"],"local");assert_eq!(value["max_tokens"],4);
                    // The limits llama.cpp would compile into its grammar stay home.
                    assert_eq!(value["tools"][0]["function"]["parameters"],
                        json!({"type":"object","required":["task"],"properties":{"task":{"type":"string"}}}));
                    json!({"choices":[{"message":{"content":"Ready","tool_calls":[]},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}})
                },
            }.to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        }
    });
    let provider=NativeProvider::from_json(&json!({"kind":"hiveagents","base_url":format!("http://127.0.0.1:{port}/v1"),"api_key":"test-only","context_window":32768,"timeout_ms":5000}).to_string()).unwrap()
        .with_headers(std::collections::HashMap::from([("User-Agent".into(),"blocked-agent".into()),("X-Stainless-Lang".into(),"test".into())])).unwrap();
    let request = ModelRequest {
        model: "Qwen.gguf".into(),
        messages: vec![],
        tools: vec![serde_json::from_value(json!({"name":"task_delegate","description":"d",
            "parameters":{"type":"object","required":["task"],"properties":{"task":{"type":"string","minLength":1,"maxLength":16000}}}})).unwrap()],
        max_output_tokens: Some(4),
        deadline_unix_ms: None,
        context: None,
        structured_output: None,
    };
    let result = provider
        .start(request, false)
        .next()
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result,ModelEvent::Reply{reply} if reply.content.as_deref()==Some("Ready")));
    server.await.unwrap();
}

// A refused inference says why: the backend's own message, not only the status code.
#[tokio::test]
async fn wire_a_refused_inference_carries_the_backends_reason() {
    use hive_agent_core::ModelRequest;
    let dir = std::env::temp_dir().join(format!("hive-refusals-{}", std::process::id()));
    let log = dir.join("logs/provider-refusals.log");
    hive_agent_core::provider::log_refusals_to(log.clone());
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for step in 0..4 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(socket.read_u8().await.unwrap());
            }
            let header = String::from_utf8(header).unwrap().to_lowercase();
            let len = header
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |s| s.trim().parse::<usize>().unwrap());
            let mut body = vec![0; len];
            socket.read_exact(&mut body).await.unwrap();
            let (status, response) = if step % 2 == 0 {
                (
                    "200 OK",
                    json!({"loaded":true,"model":{"name":"Qwen.gguf"}}),
                )
            } else {
                assert!(header.starts_with("post /v1/chat/completions "));
                (
                    "400 Bad Request",
                    json!({"error":{"code":400,"message":"tools param requires\n--jinja flag","type":"invalid_request_error"}}),
                )
            };
            let mut response = response.to_string();
            let mut status = status;
            if step == 3 {
                // Accepted, and then given up half way through the answer.
                status = "200 OK";
                response = "data: {\"choices\":[{\"delta\":{\"content\":\"Ho\"},\"finish_reason\":null}]}\n\ndata: {\"error\":{\"code\":500,\"message\":\"Context size has been exceeded. slot 7\"}}\n\n".into();
            }
            socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        }
    });
    let provider = NativeProvider::from_json(&json!({"kind":"hiveagents","base_url":format!("http://127.0.0.1:{port}/v1"),"api_key":"test-only","context_window":32768,"timeout_ms":5000}).to_string()).unwrap();
    let request = ModelRequest {
        model: "Qwen.gguf".into(),
        messages: vec![],
        tools: vec![],
        max_output_tokens: Some(4),
        deadline_unix_ms: None,
        context: None,
        structured_output: None,
    };
    let error = provider
        .start(request.clone(), false)
        .next()
        .await
        .unwrap_err();
    assert!(matches!(error, hive_agent_core::Error::ProviderRefused(_)));
    let error = error.to_string();
    assert!(error.contains("HTTP 400 (the model was loaded without its chat template (jinja), which tool calls need);"), "{error}");
    assert!(
        !error.contains("--jinja flag"),
        "the server's own text is not echoed: {error}"
    );
    // ...but the host's own log keeps it, to find out what the server refused.
    let logged = std::fs::read_to_string(&log).unwrap();
    let line: serde_json::Value = serde_json::from_str(logged.lines().last().unwrap()).unwrap();
    assert_eq!(
        (
            line["status"].as_u64(),
            line["model"].as_str(),
            line["route"].as_str()
        ),
        (Some(400), Some("Qwen.gguf"), Some("chat/completions"))
    );
    assert!(
        line["body"]
            .as_str()
            .unwrap()
            .contains("tools param requires\\n--jinja flag"),
        "{line}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let stream = provider.start(request, true);
    let error = loop {
        match stream.next().await {
            Ok(event) => assert!(event.is_some(), "the stream ended without the error"),
            Err(error) => break error.to_string(),
        }
    };
    assert_eq!(
        error,
        "PROVIDER_ERROR: provider returned a stream error (the conversation is longer than the context the model was loaded with)"
    );
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.lines().last().unwrap().contains("slot 7"));
    server.await.unwrap();
}

// Preparing a model loads it and waits until the backend serves it, without any inference.
#[tokio::test]
async fn wire_preparing_a_model_loads_it_without_asking_it_anything() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut routes = vec![];
        for step in 0..5 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(socket.read_u8().await.unwrap());
            }
            let header = String::from_utf8(header).unwrap().to_lowercase();
            let len = header
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |s| s.trim().parse::<usize>().unwrap());
            let mut body = vec![0; len];
            socket.read_exact(&mut body).await.unwrap();
            routes.push(header.lines().next().unwrap().to_owned());
            let response = match step {
                0 => json!({"loaded":false}),
                // A backend that lists nothing useful: the model is loaded without a picture reader.
                1 | 2 => json!({}),
                3 => {
                    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(value["config"], json!({"ctx":32768}));
                    json!({"success":true})
                }
                _ => json!({"loaded":true,"model":{"name":"Qwen.gguf"}}),
            }
            .to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        }
        routes
    });
    let provider = NativeProvider::from_json(&json!({"kind":"hiveagents","base_url":format!("http://127.0.0.1:{port}/v1"),"api_key":"test-only","context_window":32768,"timeout_ms":5000}).to_string()).unwrap();
    assert!(
        provider.prepare_model("Qwen.gguf").await.unwrap(),
        "a managed backend loads it"
    );
    let mut routes = server.await.unwrap();
    routes[1..3].sort(); // The two lists are asked for at once.
    assert_eq!(
        routes,
        [
            "get /api/status http/1.1",
            "get /api/models http/1.1",
            "get /api/projectors http/1.1",
            "post /api/load http/1.1",
            "get /api/status http/1.1"
        ]
    );
    let plain = NativeProvider::from_json(
        &json!({"kind":"openai_compatible","base_url":"https://fixture.invalid/v1","api_key":"k"})
            .to_string(),
    )
    .unwrap();
    assert!(
        !plain.prepare_model("gpt").await.unwrap(),
        "nothing to load elsewhere, and nothing is sent"
    );
}

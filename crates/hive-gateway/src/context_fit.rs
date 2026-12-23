//! Makes each request fit the model's context window. Only what is sent is trimmed: the conversation itself
//! stays whole. Without this a long turn (each page the agent reads is thousands of tokens) grows until the
//! server gives up half way through an answer.

use hive_agent_core::{Message, ModelRequest, TOOL_IMAGE_GONE, TOOL_IMAGE_NOTE};

/// Before the server has counted a request of this turn: JSON full of addresses is dense, so guess high.
pub const FIRST_GUESS: f64 = 0.4;
const IMAGE_TOKENS: f64 = 1500.0;
const REMOVED: &str = "[Old result removed to save context. Call the tool again if you need it.]";
/// Old results go in groups, so the start of the prompt (which servers cache) does not change on every step.
const GROUP: usize = 4;

fn message_tokens(message: &Message, per_byte: f64) -> f64 {
    let text = message.content.as_ref().map_or(0, String::len);
    let calls = serde_json::to_string(&message.tool_calls).map_or(0, |s| s.len());
    let state = serde_json::to_string(&message.provider_state).map_or(0, |s| s.len());
    (text + calls + state + 16) as f64 * per_byte + message.attachments.len() as f64 * IMAGE_TOKENS
}

pub fn estimate(request: &ModelRequest, per_byte: f64) -> f64 {
    let tools = serde_json::to_string(&request.tools).map_or(0, |s| s.len());
    let messages: f64 = request
        .messages
        .iter()
        .map(|m| message_tokens(m, per_byte))
        .sum();
    tools as f64 * per_byte + messages
}

/// Tokens per byte as the server counted this request. Never too low: some providers leave out of their count
/// what they had cached.
pub fn measured(request_tokens_at_one: f64, input_tokens: u64) -> Option<f64> {
    (request_tokens_at_one > 0.0 && input_tokens > 0)
        .then(|| (input_tokens as f64 * 1.05 / request_tokens_at_one).clamp(0.25, 1.0))
}

/// Whether this is something asked, not a tool's picture (which also travels as a user message).
pub fn asked(message: &Message) -> bool {
    message.role == "user"
        && !message
            .content
            .as_deref()
            .is_some_and(|c| c.starts_with(TOOL_IMAGE_NOTE) || c == TOOL_IMAGE_GONE)
}

fn drop_old_results(request: &mut ModelRequest, budget: f64, per_byte: f64, keep: usize) {
    let results: Vec<usize> = (0..request.messages.len())
        .filter(|i| request.messages[*i].role == "tool")
        .collect();
    let old = &results[..results.len().saturating_sub(keep)];
    for group in old.chunks(GROUP) {
        if estimate(request, per_byte) <= budget {
            return;
        }
        for index in group {
            let content = &mut request.messages[*index].content;
            if content.as_ref().is_some_and(|text| text.len() > 300) {
                *content = Some(REMOVED.into());
            }
        }
    }
}

/// Trims, in this order and only as far as needed: old tool results, the oldest turns, then every result but
/// the last. The system prompt and what the person just asked are never touched.
pub fn fit(request: &mut ModelRequest, window: u64, per_byte: f64) {
    let budget = window.saturating_sub(request.max_output_tokens.unwrap_or(0)) as f64 * 0.98;
    drop_old_results(request, budget, per_byte, 2);
    while estimate(request, per_byte) > budget {
        let Some(first) = request.messages.iter().position(|m| m.role != "system") else {
            break;
        };
        let Some(next) = request
            .messages
            .iter()
            .enumerate()
            .skip(first + 1)
            .find(|(_, m)| asked(m))
            .map(|(index, _)| index)
        else {
            break;
        };
        request.messages.drain(first..next);
    }
    drop_old_results(request, budget, per_byte, 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(turns: usize, reads: usize, page: usize) -> ModelRequest {
        let mut messages = vec![json!({"role":"system","content":"Eres Bee"})];
        for turn in 0..turns {
            messages.push(json!({"role":"user","content":format!("pregunta {turn}")}));
            for read in 0..reads {
                let id = format!("{turn}-{read}");
                messages.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"name":"browser_snapshot","arguments":{}}]}));
                messages.push(json!({"role":"tool","tool_call_id":id,"content":format!("{id} {}", "x".repeat(page))}));
            }
        }
        serde_json::from_value(
            json!({"model":"m","messages":messages,"tools":[],"max_output_tokens":7500}),
        )
        .unwrap()
    }

    #[test]
    fn a_request_that_fits_is_sent_as_it_is() {
        let mut r = request(2, 2, 1000);
        let before = serde_json::to_value(&r).unwrap();
        fit(&mut r, 50_000, FIRST_GUESS);
        assert_eq!(serde_json::to_value(&r).unwrap(), before);
    }

    #[test]
    fn a_long_browsing_turn_keeps_the_question_and_the_latest_pages() {
        let mut r = request(1, 13, 30_000);
        let count = r.messages.len();
        fit(&mut r, 50_000, FIRST_GUESS);
        assert!(estimate(&r, FIRST_GUESS) <= 42_500.0);
        // Every call still has its result, which providers require.
        assert_eq!(r.messages.len(), count);
        assert_eq!(r.messages[1].content.as_deref(), Some("pregunta 0"));
        let pages: Vec<_> = r.messages.iter().filter(|m| m.role == "tool").collect();
        assert_eq!(pages[0].content.as_deref(), Some(REMOVED));
        assert!(pages[12].content.as_ref().unwrap().len() > 30_000);
        assert!(pages[11].content.as_ref().unwrap().len() > 30_000);
    }

    #[test]
    fn when_text_alone_is_too_long_the_oldest_turns_go_and_never_the_last_question() {
        let mut r = request(40, 0, 0);
        for m in r.messages.iter_mut().skip(1) {
            m.content = Some(format!(
                "{} {}",
                m.content.as_ref().unwrap(),
                "y".repeat(5000)
            ));
        }
        fit(&mut r, 50_000, FIRST_GUESS);
        assert!(estimate(&r, FIRST_GUESS) <= 42_500.0);
        assert_eq!(r.messages[0].role, "system");
        assert!(r.messages.len() > 10);
        let last = r.messages.last().unwrap().content.as_ref().unwrap();
        assert!(last.starts_with("pregunta 39"));
    }

    #[test]
    fn the_servers_count_replaces_the_guess() {
        let r = request(1, 3, 10_000);
        let ratio = measured(estimate(&r, 1.0), 9_000).unwrap();
        assert!((estimate(&r, ratio) - 9_450.0).abs() < 1.0);
        assert!(measured(0.0, 5).is_none());
    }
}

//! The steps of the turn under way as the engine keeps them, for `hive_agent_core::relay`, which says whether the
//! coordinator is stuck and what a specialist needs to know to take over.

use hive_agent_core::Message;
use hive_agent_core::relay::{self, Outcome, Report, Step};
use serde_json::Value;

/// How many identical results stop a turn. Above the two that count as being stuck, so that the help comes
/// before the end.
pub(crate) const IDENTICAL_RESULTS: u32 = 4;
/// Mark on the result of a call that the person or their policy did not allow: not a failure of the agent.
pub(crate) const REFUSED: &str = "refused";

/// `turn`: the messages from what was asked on, as the engine keeps them.
pub(crate) fn read(turn: &[Message]) -> Report {
    let calls: Vec<_> = turn.iter().flat_map(|m| &m.tool_calls).collect();
    let mut steps = vec![];
    for message in turn.iter().filter(|m| m.role == "tool") {
        let Some(call) = calls
            .iter()
            .find(|call| Some(&call.id) == message.tool_call_id.as_ref())
        else {
            continue;
        };
        let text = message.content.as_deref().unwrap_or_default();
        let result: Value = serde_json::from_str(text).unwrap_or_default();
        let outcome = if crate::capabilities::DELEGATE.contains(&call.name.as_str()) {
            Outcome::Delegated
        } else if call.name == crate::capabilities::SEARCH {
            if !result["tools"].as_array().is_some_and(Vec::is_empty) {
                continue;
            }
            Outcome::EmptySearch
        } else if call.name == crate::notes::TOOL {
            continue;
        } else if result[REFUSED] == true {
            Outcome::Refused
        } else if result["ok"] == false || !result["error"].is_null() {
            Outcome::Failed
        } else {
            Outcome::Done
        };
        steps.push(Step {
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            result: text.to_owned(),
            outcome,
        });
    }
    relay::read(&steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn turn(steps: &[(&str, Value, Value)]) -> Vec<Message> {
        let mut messages = vec![
            serde_json::from_value::<Message>(json!({"role":"user","content":"haz algo"})).unwrap(),
        ];
        for (i, (name, arguments, result)) in steps.iter().enumerate() {
            messages.push(
                serde_json::from_value(json!({"role":"assistant","content":null,
                "tool_calls":[{"id":format!("c{i}"),"name":name,"arguments":arguments}]}))
                .unwrap(),
            );
            messages.push(
                serde_json::from_value(json!({"role":"tool","content":result.to_string(),
                "tool_call_id":format!("c{i}")}))
                .unwrap(),
            );
        }
        messages
    }

    #[test]
    fn it_is_stuck_after_failures_repetitions_or_empty_searches_and_not_before() {
        let ok = |i: u32| ("fs_read", json!({"path":i}), json!({"ok":true,"text":i}));
        let bad = |i: u32| {
            (
                "fs_read",
                json!({"path":i}),
                json!({"ok":false,"error":"no existe"}),
            )
        };
        let no = |i: u32| {
            (
                "gmail_send",
                json!({"n":i}),
                json!({"ok":false,"refused":true,"error":"no"}),
            )
        };
        let nothing = |q: &str| {
            (
                "search_knowledge",
                json!({"query":q}),
                json!({"ok":true,"tools":[]}),
            )
        };
        let why = |steps: &[(&str, Value, Value)]| read(&turn(steps)).why;
        assert!(why(&[]).is_none());
        assert!(why(&[bad(1), bad(2), ok(3), bad(4)]).is_none());
        assert!(why(&[bad(1), bad(2), bad(3)]).unwrap().contains("fallado"));
        assert!(why(&[ok(1), ok(2), ok(1)]).unwrap().contains("repetido"));
        assert!(why(&[nothing("a")]).is_none());
        assert!(
            why(&[nothing("a"), nothing("b")])
                .unwrap()
                .contains("encontrado")
        );
        assert!(why(&(0..24).map(ok).collect::<Vec<_>>()).is_none());
        assert!(
            why(&(0..25).map(ok).collect::<Vec<_>>())
                .unwrap()
                .contains("pasos")
        );
        // The person saying no is not the agent failing.
        assert!(why(&[no(1), no(2), no(3), no(4), no(5)]).is_none());
    }

    #[test]
    fn the_handoff_says_what_was_done_what_failed_and_what_is_not_allowed() {
        assert!(read(&turn(&[])).handoff("algo").is_none());
        let report = read(&turn(&[
            ("browser_click", json!({"ref":"Enviar"}), json!({"ok":true})),
            (
                "fs_read",
                json!({"path":"a"}),
                json!({"ok":false,"error":"no existe"}),
            ),
            (
                "gmail_send",
                json!({}),
                json!({"ok":false,"refused":true,"error":"no"}),
            ),
            ("task_delegate", json!({}), json!({"ok":true})),
        ]));
        assert!(report.delegated);
        let text = report.handoff("Reserva la sala").unwrap();
        for part in [
            "Reserva la sala",
            "browser_click",
            "→ hecho",
            "→ falló",
            "NO AUTORIZADO",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("task_delegate"));
    }
}

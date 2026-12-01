use anyhow::Result;
use qiao_protocol::activity::{ActivityKind, Observation, TokenUsage};
use serde_json::Value;

pub(super) struct Stream<'a> {
    agent: &'a str,
    report: &'a dyn Fn(&Observation) -> Result<()>,
    terminal: bool,
}

impl<'a> Stream<'a> {
    pub(super) fn new(agent: &'a str, report: &'a dyn Fn(&Observation) -> Result<()>) -> Self {
        Self {
            agent,
            report,
            terminal: false,
        }
    }

    pub(super) fn terminal_seen(&self) -> bool {
        self.terminal
    }

    pub(super) fn line(&mut self, bytes: &[u8]) -> Result<()> {
        if self.terminal {
            return Ok(());
        }
        // Exit diagnostics and legacy multi-line output are handled by the result parser.
        let Ok(event) = serde_json::from_slice::<Value>(bytes) else {
            return Ok(());
        };
        let kind = event["type"].as_str();
        let activity = if self.agent == "codex" {
            match kind {
                Some("turn.started") => ActivityKind::TurnStarted,
                Some("turn.completed") => ActivityKind::TurnCompleted,
                Some("turn.failed") => ActivityKind::TurnFailed,
                Some("item.started" | "item.completed") => {
                    let item = event["item"]["type"].as_str();
                    match (kind, item) {
                        (Some("item.completed"), Some("agent_message")) => ActivityKind::Message,
                        (
                            _,
                            Some(
                                "command_execution" | "file_change" | "mcp_tool_call"
                                | "web_search" | "collab_tool_call",
                            ),
                        ) => {
                            if kind == Some("item.started") {
                                ActivityKind::ToolStarted
                            } else {
                                ActivityKind::ToolCompleted
                            }
                        }
                        _ => return Ok(()),
                    }
                }
                _ => return Ok(()),
            }
        } else if self.agent == "agy-cli" {
            match event["event"].as_str() {
                Some("init") => ActivityKind::TurnStarted,
                Some("step_update") => {
                    let step = &event["step_update"];
                    match (step["step_type"].as_str(), step["state"].as_str()) {
                        (Some("tool"), Some("ACTIVE")) => ActivityKind::ToolStarted,
                        (Some("tool"), Some("DONE")) => ActivityKind::ToolCompleted,
                        (Some("agent_response"), Some("DONE")) => ActivityKind::Message,
                        _ => return Ok(()),
                    }
                }
                Some("result") if event["result"]["status"] == "SUCCESS" => {
                    ActivityKind::TurnCompleted
                }
                Some("result") => ActivityKind::TurnFailed,
                _ => return Ok(()),
            }
        } else {
            match kind {
                Some("system") if event["subtype"] == "init" => ActivityKind::TurnStarted,
                Some("assistant" | "user") => {
                    if let Some(blocks) = event["message"]["content"].as_array() {
                        for block in blocks {
                            let kind = match (kind, block["type"].as_str()) {
                                (Some("assistant"), Some("text")) => ActivityKind::Message,
                                (Some("assistant"), Some("tool_use")) => ActivityKind::ToolStarted,
                                (Some("user"), Some("tool_result")) => ActivityKind::ToolCompleted,
                                _ => continue,
                            };
                            (self.report)(&Observation { kind, usage: None })?;
                        }
                    }
                    return Ok(());
                }
                Some("result") if event["subtype"] == "success" && event["is_error"] == false => {
                    ActivityKind::TurnCompleted
                }
                Some("result") if event["is_error"] == true => ActivityKind::TurnFailed,
                _ => return Ok(()),
            }
        };
        self.terminal = matches!(
            activity,
            ActivityKind::TurnCompleted | ActivityKind::TurnFailed
        );
        let usage = if self.terminal {
            let terminal = if self.agent == "agy-cli" {
                &event["result"]
            } else {
                &event
            };
            reported_usage(self.agent, &terminal["usage"])
        } else {
            None
        };
        (self.report)(&Observation {
            kind: activity,
            usage,
        })
    }
}

fn reported_usage(agent: &str, usage: &Value) -> Option<TokenUsage> {
    let count = |key: &str| usage[key].as_u64();
    let mut input_tokens = count("input_tokens");
    let output_tokens = count("output_tokens");
    let (cache_read_tokens, cache_write_tokens) = if agent == "claude" {
        // Claude reports uncached, cache-read and cache-creation input separately.
        let read = count("cache_read_input_tokens");
        let write = count("cache_creation_input_tokens");
        input_tokens = input_tokens.and_then(|input| input.checked_add(read?)?.checked_add(write?));
        (read, write)
    } else if agent == "agy-cli" {
        // AGY reports uncached input and cache hits separately. Qiao's input includes both.
        let read = count("cache_read_tokens");
        input_tokens = input_tokens.and_then(|input| input.checked_add(read?));
        (read, None)
    } else {
        (count("cached_input_tokens"), None)
    };
    let usage = TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    };
    (usage != TokenUsage::default()).then_some(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    #[test]
    fn missing_counters_stay_unknown_and_only_final_usage_is_counted() -> Result<()> {
        assert_eq!(reported_usage("agy-cli", &json!({"input_tokens":3})), None);
        let overflow = reported_usage(
            "agy-cli",
            &json!({"input_tokens":u64::MAX,"cache_read_tokens":1}),
        )
        .unwrap();
        assert_eq!(
            (overflow.input_tokens, overflow.cache_read_tokens),
            (None, Some(1))
        );
        assert_eq!(reported_usage("codex", &json!({"input_tokens":-4})), None);
        let partial = TokenUsage {
            cache_read_tokens: Some(0),
            ..TokenUsage::default()
        };
        assert_eq!(
            reported_usage(
                "claude",
                &json!({"input_tokens":3,"cache_read_input_tokens":0})
            ),
            Some(partial)
        );
        let events = RefCell::new(Vec::new());
        let sink = |event: &Observation| {
            events.borrow_mut().push(event.clone());
            Ok(())
        };
        let mut stream = Stream::new("claude", &sink);
        stream.line(br#"{"type":"assistant","message":{"usage":{"input_tokens":3},"content":[{"type":"thinking","thinking":"private"}]}}"#)?;
        let failure = br#"{"type":"result","subtype":"error_during_execution","is_error":true,"usage":{"input_tokens":3,"cache_read_input_tokens":0}}"#;
        stream.line(failure)?;
        stream.line(failure)?;
        assert_eq!(
            events.into_inner(),
            [Observation {
                kind: ActivityKind::TurnFailed,
                usage: Some(partial)
            }]
        );
        Ok(())
    }
}

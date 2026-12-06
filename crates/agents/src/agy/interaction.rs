use crate::{ExecutionTimeouts, WorkerHooks, observer::Stream};
use anyhow::{Context, Result, ensure};
use qiao_protocol::questions::{
    MAX_QUESTION_PAYLOAD_BYTES, MAX_QUESTIONS_PER_ATTEMPT, QuestionItem, QuestionOption,
    QuestionPromptInput,
};
use qiao_sys::supervisor::{InteractiveAction, invoke_interactive};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;
use tokio::process::Command;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn interact(
    cmd: &mut Command,
    project: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    hooks: WorkerHooks<'_>,
    mut observations: Stream<'_>,
) -> Result<String> {
    let ask = hooks
        .on_question
        .context("AGY requires a question creation callback")?;
    let poll = hooks
        .poll_question
        .context("AGY requires a question polling callback")?;
    let mut questions = Questions {
        ask,
        pending: None,
        native_card: None,
        rounds: 0,
    };
    let mut final_result = None;
    let outcome = invoke_interactive(
        cmd,
        project,
        input,
        timeouts,
        cancel,
        Some(hooks.on_start),
        None,
        hooks.is_waiting_for_user,
        &mut |line| {
            let Some(line) = line else {
                if let Some(id) = questions.pending
                    && let Some(answer) = poll(id)?
                {
                    questions.pending = None;
                    return Ok(InteractiveAction::SendFollowUp(answer.continuation()?));
                }
                return Ok(InteractiveAction::Continue);
            };
            if line.iter().all(u8::is_ascii_whitespace) {
                return Ok(InteractiveAction::Continue);
            }
            ensure!(
                final_result.is_none(),
                "unexpected Antigravity event after result"
            );
            let event: Value =
                serde_json::from_slice(line).context("invalid Antigravity JSON event")?;
            let kind = event["event"]
                .as_str()
                .context("Antigravity event missing event type")?;
            if kind == "result" {
                let result = &event["result"];
                let status = result["status"].as_str();
                let card = match status {
                    Some("SUCCESS") => fenced_question(result["response"].as_str().unwrap_or(""))?,
                    Some("WAITING") => waiting_question(result)?,
                    _ => None,
                };
                if let Some(card) = card {
                    observations.agy_question_turn(result);
                    return questions.request(card, status == Some("WAITING"));
                }
                // Some CLI versions report tool parameters in step_update and only
                // emit the WAITING status in result. These describe one question.
                if status == Some("WAITING") && questions.native_card.is_some() {
                    observations.agy_question_turn(result);
                    return Ok(InteractiveAction::Continue);
                }
                ensure!(
                    status != Some("SUCCESS") || questions.pending.is_none(),
                    "AGY finished while its question was unanswered"
                );
                observations.line(line)?;
                final_result = Some(super::result(line));
                return Ok(InteractiveAction::Finish);
            }
            observations.line(line)?;
            if kind == "init" && questions.pending.is_none() {
                questions.native_card = None;
            }
            if let Some(card) = tool_question(kind, &event)? {
                return questions.request(card, true);
            }
            Ok(InteractiveAction::Continue)
        },
    )
    .await
    .context("running agy-cli")?;
    outcome.check_result(final_result.unwrap_or_else(|| {
        if questions.pending.is_some() {
            anyhow::bail!("Antigravity exited while waiting for a question answer")
        }
        anyhow::bail!("Antigravity completed without a result")
    }))
}

struct Questions<'a> {
    ask: &'a dyn Fn(QuestionPromptInput) -> Result<i64>,
    pending: Option<i64>,
    native_card: Option<QuestionPromptInput>,
    rounds: usize,
}

impl Questions<'_> {
    fn request(&mut self, card: QuestionPromptInput, native: bool) -> Result<InteractiveAction> {
        // AGY can repeat the same native question in step_update and result.
        if self.native_card.as_ref() == Some(&card) {
            if !native {
                self.native_card = None;
            }
            return Ok(InteractiveAction::Continue);
        }
        ensure!(
            self.pending.is_none(),
            "AGY requested another question before receiving an answer"
        );
        self.native_card = native.then(|| card.clone());
        self.rounds += 1;
        if self.rounds <= MAX_QUESTIONS_PER_ATTEMPT {
            self.pending = Some((self.ask)(card)?);
            return Ok(InteractiveAction::Continue);
        }
        ensure!(
            self.rounds == MAX_QUESTIONS_PER_ATTEMPT + 1,
            "AGY continued requesting questions after the two-round limit"
        );
        let guidance = serde_json::json!({
            "status": "limit_reached",
            "instruction": "The question limit has been reached. Continue the original task with the existing answers and your best judgement."
        });
        Ok(InteractiveAction::SendFollowUp(super::prompt(
            &guidance.to_string(),
        )?))
    }
}

fn fenced_question(response: &str) -> Result<Option<QuestionPromptInput>> {
    let mut lines = response.split_inclusive('\n');
    if !lines.any(|line| line.trim() == "```qiao-questions") {
        return Ok(None);
    }
    let mut payload = String::new();
    for line in &mut lines {
        if line.trim() == "```" {
            ensure!(
                !lines.any(|line| line.trim() == "```qiao-questions"),
                "multiple AGY question blocks"
            );
            return serde_json::from_str(&payload)
                .context("invalid qiao-questions block")
                .map(Some);
        }
        ensure!(
            payload.len() + line.len() <= MAX_QUESTION_PAYLOAD_BYTES,
            "AGY question payload too large"
        );
        payload.push_str(line);
    }
    anyhow::bail!("unterminated qiao-questions block")
}

fn tool_question(kind: &str, event: &Value) -> Result<Option<QuestionPromptInput>> {
    let step = match kind {
        "step_update" => &event["step_update"],
        "ask_question" => event.get("ask_question").unwrap_or(event),
        _ => return Ok(None),
    };
    if kind == "step_update" {
        let name = step["tool_name"]
            .as_str()
            .or_else(|| step["tool_info"]["name"].as_str())
            .or_else(|| step["tool"]["name"].as_str());
        if !matches!(name, Some("ask_question" | "AskQuestion")) || step["state"] == "DONE" {
            return Ok(None);
        }
    }
    let payload = step["tool_info"]
        .get("parameters")
        .or_else(|| step.get("tool_input"))
        .or_else(|| step.get("input"))
        .or_else(|| step.get("arguments"))
        .or_else(|| step["tool"].get("input"))
        .or_else(|| step.get("questions").map(|_| step));
    payload.map(native_question).transpose()
}

fn waiting_question(result: &Value) -> Result<Option<QuestionPromptInput>> {
    if let Some(payload) = result
        .get("ask_question")
        .or_else(|| result.get("questions").map(|_| result))
    {
        return native_question(payload).map(Some);
    }
    match &result["response"] {
        Value::Object(_) => native_question(&result["response"]).map(Some),
        Value::String(text) if text.trim_start().starts_with('{') => {
            native_question(&result["response"]).map(Some)
        }
        Value::String(text) => fenced_question(text),
        _ => Ok(None),
    }
}

fn native_question(payload: &Value) -> Result<QuestionPromptInput> {
    // AGY also serializes tool parameters as an embedded JSON string.
    let decoded;
    let payload = if let Some(s) = payload.as_str() {
        ensure!(
            s.len() <= MAX_QUESTION_PAYLOAD_BYTES,
            "AGY question payload too large"
        );
        decoded = serde_json::from_str(s).context("invalid AGY question parameters")?;
        &decoded
    } else {
        payload
    };
    #[derive(Deserialize)]
    struct NativeCard {
        title: Option<String>,
        allow_skip: Option<bool>,
        questions: Vec<NativeItem>,
    }
    #[derive(Deserialize)]
    struct NativeItem {
        id: Option<String>,
        question: String,
        #[serde(default, alias = "is_multi_select", alias = "isMultiSelect")]
        multi_select: bool,
        options: Vec<NativeOption>,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NativeOption {
        // Tool parameters use strings, whereas the rendered step can carry {id,text}.
        Text(String),
        Rendered {
            #[serde(alias = "text")]
            label: String,
            description: Option<String>,
            #[serde(default)]
            recommended: bool,
        },
    }
    impl NativeOption {
        fn into_option(self) -> QuestionOption {
            let (label, description, recommended) = match self {
                Self::Text(label) => (label, None, false),
                Self::Rendered {
                    label,
                    description,
                    recommended,
                } => (label, description, recommended),
            };
            // AGY's native tool schema marks a recommendation with this prefix.
            let mark = label.strip_prefix("(Recommended)").map(str::trim_start);
            QuestionOption {
                recommended: recommended || mark.is_some(),
                description,
                label: mark.map(str::to_owned).unwrap_or(label),
            }
        }
    }
    let card = NativeCard::deserialize(payload).context("invalid AGY ask_question payload")?;
    Ok(QuestionPromptInput {
        title: card.title.unwrap_or_else(|| "AGY 需要你确认".into()),
        allow_skip: card.allow_skip.unwrap_or(true),
        questions: card
            .questions
            .into_iter()
            .enumerate()
            .map(|(i, item)| QuestionItem {
                id: item.id.unwrap_or_else(|| format!("q{}", i + 1)),
                question: item.question,
                multi_select: item.multi_select,
                options: item
                    .options
                    .into_iter()
                    .map(NativeOption::into_option)
                    .collect(),
            })
            .collect(),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{ExecutionOptions, QuestionResolution, execute};
    use qiao_protocol::{activity::ActivityKind, questions::QuestionAnswer};
    use serde_json::json;
    use std::{
        cell::{Cell, RefCell},
        fs,
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };

    #[test]
    fn two_answers_return_to_the_original_process_before_the_final_plan() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let binary = root.join("fixture-agy");
        let native = json!({"questions":[{"question":"Which targets?","is_multi_select":true,
            "options":["(Recommended) Mac",{"id":"b","text":"Linux"}]}]});
        let step = json!({"event":"step_update","step_update":{"step_type":"tool","state":"ACTIVE",
            "tool_name":"ask_question","tool_info":{"parameters":native}}});
        let waiting = json!({"event":"result","result":{"status":"WAITING",
            "usage":{"input_tokens":4,"cache_read_tokens":2,"output_tokens":1}}});
        let card = json!({"title":"Mode","questions":[{"id":"mode","question":"Which mode?",
            "options":[{"label":"Preview","recommended":true},{"label":"Apply"}]}]});
        let question = format!("```qiao-questions\n{card}\n```");
        let second = json!({"event":"result","result":{"status":"SUCCESS","response":question,
            "usage":{"input_tokens":3,"cache_read_tokens":0,"output_tokens":2}}});
        let plan = r#"{"summary":"Use the chosen targets","tasks":[{"agent":"codex","instruction":"Build the selected target"}]}"#;
        let final_event = json!({"event":"result","result":{"status":"SUCCESS","response":plan,
            "usage":{"input_tokens":2,"cache_read_tokens":1,"output_tokens":4}}});
        fs::write(root.join("first"), format!("{step}\n{step}\n{waiting}\n"))?;
        fs::write(root.join("second"), format!("{second}\n"))?;
        let extra = json!({"event":"result","result":{"status":"SUCCESS","response":question}});
        fs::write(root.join("extra"), format!("{extra}\n"))?;
        fs::write(root.join("final"), format!("{final_event}\n"))?;
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
if test "$1" = --version; then echo 1.5.21; exit; fi
IFS= read -r instruction
for turn in first second extra; do
  echo "$$" >> pids
  cat "$turn"
  IFS= read -r answer
  printf '%s\n' "$answer" >> answers
done
echo "$$" >> pids
cat final
# Stay resident until Qiao acknowledges the final result by closing stdin.
if IFS= read -r extra; then exit 4; fi
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let started = Cell::new(None);
        let cards = RefCell::new(Vec::new());
        let events = RefCell::new(Vec::new());
        let response = rt.block_on(execute(
            ("agy-cli", &binary),
            root,
            "please plan",
            false,
            ExecutionOptions {
                timeouts: ExecutionTimeouts::wall_only(Duration::from_secs(4)),
                ..Default::default()
            },
            &|| Ok(false),
            WorkerHooks {
                on_start: &|pid| {
                    assert!(started.replace(Some(pid)).is_none());
                    Ok(())
                },
                on_activity: &|event| {
                    events.borrow_mut().push(event.clone());
                    Ok(())
                },
                is_waiting_for_user: Some(&|| Ok(false)),
                on_question: Some(&|card| {
                    cards.borrow_mut().push(card);
                    Ok(cards.borrow().len() as i64)
                }),
                poll_question: Some(&|id| {
                    Ok(Some(QuestionResolution {
                        skipped: id == 2,
                        answers: if id == 1 {
                            vec![QuestionAnswer {
                                question_id: "q1".into(),
                                selected_labels: vec!["Linux".into()],
                                custom_text: Some("arm64\nonly".into()),
                            }]
                        } else {
                            vec![]
                        },
                    }))
                }),
            },
        ))?;
        assert_eq!(response, plan);
        let pid = started.get().unwrap().to_string();
        assert_eq!(
            fs::read_to_string(root.join("pids"))?
                .lines()
                .collect::<Vec<_>>(),
            [pid.as_str(); 4]
        );
        let cards = cards.into_inner();
        assert_eq!(cards.len(), 2);
        assert!(cards[0].questions[0].multi_select);
        assert_eq!(cards[0].questions[0].options[0].label, "Mac");
        assert!(cards[0].questions[0].options[0].recommended);
        assert_eq!(cards[1].questions[0].id, "mode");
        let replies: Vec<Value> = fs::read_to_string(root.join("answers"))?
            .lines()
            .map(|line| {
                let wire: Value = serde_json::from_str(line)?;
                assert_eq!(wire["event"], "user");
                serde_json::from_str(wire["message"]["content"].as_str().unwrap())
            })
            .collect::<serde_json::Result<_>>()?;
        assert_eq!(replies[0]["status"], "answered");
        assert_eq!(replies[0]["answers"][0]["custom_text"], "arm64\nonly");
        assert_eq!(replies[1]["status"], "skipped");
        assert_eq!(replies[1]["answers"], json!([]));
        assert!(
            replies[1]["instruction"]
                .as_str()
                .unwrap()
                .contains("defaults")
        );
        assert_eq!(replies[2]["status"], "limit_reached");
        assert!(replies.iter().all(|r| {
            r["instruction"]
                .as_str()
                .unwrap()
                .contains("Continue the original task")
        }));
        let events = events.into_inner();
        let completed: Vec<_> = events
            .iter()
            .filter(|event| event.kind == ActivityKind::TurnCompleted)
            .collect();
        assert_eq!(completed.len(), 1);
        assert!(
            !events
                .iter()
                .any(|event| event.kind == ActivityKind::TurnFailed)
        );
        let usage = completed[0].usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.output_tokens
            ),
            (Some(12), Some(3), Some(7))
        );
        Ok(())
    }

    #[test]
    fn repeated_request_after_limit_fails_without_opening_another_card() -> Result<()> {
        let mut state = Questions {
            ask: &|_| anyhow::bail!("unexpected new card"),
            pending: None,
            native_card: None,
            rounds: MAX_QUESTIONS_PER_ATTEMPT,
        };
        let card = native_question(&json!({"questions":[{"question":"Where?","options":[
            {"id":"a","text":"Here"},{"id":"b","text":"There"}]}]}))?;
        assert!(matches!(
            state.request(card.clone(), false)?,
            InteractiveAction::SendFollowUp(_)
        ));
        assert!(
            state
                .request(card, false)
                .is_err_and(|e| e.to_string().contains("two-round limit"))
        );
        Ok(())
    }

    #[test]
    fn waiting_worker_can_exit_or_be_cancelled_before_any_answer() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let bin = root.join("fixture");
        fs::write(
            &bin,
            r#"#!/bin/sh
if test "$1" = --version; then echo 1.5.21; exit; fi
IFS= read -r instruction
echo '{"event":"result","result":{"status":"WAITING","response":{"questions":[{"question":"Which?","options":[{"text":"A"},{"text":"B"}]}]}}}'
if test -f cancel-mode; then IFS= read -r answer; fi
"#,
        )?;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        for cancelling in [false, true] {
            if cancelling {
                fs::write(root.join("cancel-mode"), "")?;
            }
            let waiting = Cell::new(false);
            let start = Instant::now();
            let e = rt
                .block_on(execute(
                    ("agy-cli", &bin),
                    root,
                    "task",
                    false,
                    ExecutionOptions {
                        timeouts: ExecutionTimeouts::wall_only(Duration::from_secs(4)),
                        ..Default::default()
                    },
                    &|| Ok(cancelling && waiting.get()),
                    WorkerHooks {
                        on_question: Some(&|_| {
                            waiting.set(true);
                            Ok(1)
                        }),
                        poll_question: Some(&|_| Ok(None)),
                        is_waiting_for_user: Some(&|| Ok(waiting.get())),
                        ..Default::default()
                    },
                ))
                .unwrap_err();
            assert!(waiting.get());
            let reason = format!("{e:#}");
            assert!(
                reason.contains(if cancelling {
                    "cancelled"
                } else {
                    "exited while waiting"
                }),
                "{reason}"
            );
            assert!(start.elapsed() < Duration::from_secs(1));
        }
        Ok(())
    }
}

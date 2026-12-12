use anyhow::Result;
use qiao_protocol::activity::{ActivityKind, Observation, TokenUsage};
use qiao_protocol::redaction::scrub_diagnostic;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

pub(super) struct Stream<'a> {
    agent: &'a str,
    worktree: &'a Path,
    pending: BTreeMap<String, Tool>,
    report: &'a dyn Fn(&Observation) -> Result<()>,
    terminal: bool,
    agy_prior_usage: Option<TokenUsage>,
}

impl<'a> Stream<'a> {
    pub(super) fn new(
        agent: &'a str,
        worktree: &'a Path,
        report: &'a dyn Fn(&Observation) -> Result<()>,
    ) -> Self {
        Self {
            agent,
            worktree,
            pending: BTreeMap::new(),
            report,
            terminal: false,
            agy_prior_usage: None,
        }
    }

    pub(super) fn terminal_seen(&self) -> bool {
        self.terminal
    }

    // AGY emits a separate result for each stream-json turn. Only the final
    // observation may close the task, and its counters cover all reported turns.
    pub(super) fn agy_question_turn(&mut self, result: &Value) {
        let usage = reported_usage("agy-cli", &result["usage"]);
        self.agy_prior_usage = combined_usage(self.agy_prior_usage, usage);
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
        let mut tool = Tool::default();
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
                            tool = Tool::codex(&event["item"], self.worktree);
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
                        (Some("tool"), Some("ACTIVE")) => {
                            tool = Tool::agy(step, self.worktree);
                            if let Some(id) = step["step_id"]
                                .as_str()
                                .or_else(|| step["id"].as_str())
                                .filter(|s| s.len() <= 128)
                                && self.pending.len() < qiao_protocol::activity::ACTIVITY_LIMIT
                            {
                                self.pending.insert(id.to_owned(), tool.clone());
                            }
                            ActivityKind::ToolStarted
                        }
                        (Some("tool"), Some("DONE")) => {
                            let direct = Tool::agy(step, self.worktree);
                            let prior = step["step_id"]
                                .as_str()
                                .or_else(|| step["id"].as_str())
                                .and_then(|id| self.pending.remove(id))
                                .unwrap_or_default();
                            tool = Tool {
                                name: direct.name.or(prior.name),
                                detail: direct.detail.or(prior.detail),
                            };
                            ActivityKind::ToolCompleted
                        }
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
                            let tool = match kind {
                                ActivityKind::ToolStarted => {
                                    let tool = Tool::claude(block, self.worktree);
                                    if let Some(id) =
                                        block["id"].as_str().filter(|s| s.len() <= 128)
                                        && self.pending.len()
                                            < qiao_protocol::activity::ACTIVITY_LIMIT
                                    {
                                        self.pending.insert(id.to_owned(), tool.clone());
                                    }
                                    tool
                                }
                                ActivityKind::ToolCompleted => block["tool_use_id"]
                                    .as_str()
                                    .and_then(|id| self.pending.remove(id))
                                    .unwrap_or_default(),
                                _ => Tool::default(),
                            };
                            (self.report)(&Observation {
                                kind,
                                usage: None,
                                tool_name: tool.name,
                                detail: tool.detail,
                            })?;
                        }
                    }
                    return Ok(());
                }
                Some("result") if event["subtype"] == "success" && event["is_error"] == false => {
                    ActivityKind::TurnCompleted
                }
                Some("result") => ActivityKind::TurnFailed,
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
            combined_usage(
                self.agy_prior_usage,
                reported_usage(self.agent, &terminal["usage"]),
            )
        } else {
            None
        };
        (self.report)(&Observation {
            kind: activity,
            usage,
            tool_name: tool.name,
            detail: tool.detail,
        })
    }
}

fn combined_usage(prior: Option<TokenUsage>, current: Option<TokenUsage>) -> Option<TokenUsage> {
    let (Some(a), Some(b)) = (prior, current) else {
        return prior.or(current);
    };
    let add = |a: Option<u64>, b: Option<u64>| a?.checked_add(b?);
    Some(TokenUsage {
        input_tokens: add(a.input_tokens, b.input_tokens),
        output_tokens: add(a.output_tokens, b.output_tokens),
        cache_read_tokens: add(a.cache_read_tokens, b.cache_read_tokens),
        cache_write_tokens: add(a.cache_write_tokens, b.cache_write_tokens),
    })
}

#[derive(Clone, Default)]
struct Tool {
    name: Option<String>,
    detail: Option<String>,
}

impl Tool {
    fn claude(block: &Value, worktree: &Path) -> Self {
        let input = &block["input"];
        let name = block["name"].as_str();
        let detail = match name {
            Some("Edit" | "Read" | "Write" | "MultiEdit") => {
                relative_path(&input["file_path"], worktree)
            }
            Some("Glob" | "Grep") => relative_path(&input["path"], worktree),
            Some("Bash") => command_verb(&input["command"]),
            _ => None,
        };
        Self {
            name: name.and_then(tool_name),
            detail,
        }
    }

    fn codex(item: &Value, worktree: &Path) -> Self {
        let kind = item["type"].as_str();
        let detail = match kind {
            Some("command_execution") => command_verb(&item["command"]),
            Some("file_change") => relative_path(&item["changes"][0]["path"], worktree),
            _ => None,
        };
        let name = if kind == Some("mcp_tool_call") {
            item["tool"]
                .as_str()
                .and_then(tool_name)
                .or_else(|| kind.and_then(tool_name))
        } else {
            kind.and_then(tool_name)
        };
        Self { name, detail }
    }

    fn agy(step: &Value, worktree: &Path) -> Self {
        let raw_name = step["tool_name"]
            .as_str()
            .or_else(|| step["tool"]["name"].as_str())
            .or_else(|| step["name"].as_str());
        let args = if step["tool_input"].is_object() {
            &step["tool_input"]
        } else if step["input"].is_object() {
            &step["input"]
        } else if step["arguments"].is_object() {
            &step["arguments"]
        } else if step["tool"]["input"].is_object() {
            &step["tool"]["input"]
        } else if step["tool"]["arguments"].is_object() {
            &step["tool"]["arguments"]
        } else {
            step
        };
        let detail = match raw_name {
            Some(
                "read_file"
                | "view_file"
                | "write_file"
                | "write_to_file"
                | "edit_file"
                | "replace_file_content"
                | "multi_replace_file_content"
                | "Read"
                | "Edit"
                | "Write"
                | "MultiEdit",
            ) => relative_path(&args["file_path"], worktree)
                .or_else(|| relative_path(&args["path"], worktree))
                .or_else(|| relative_path(&args["target_file"], worktree))
                .or_else(|| relative_path(&args["absolute_path"], worktree)),
            Some(
                "list_dir"
                | "find_by_name"
                | "grep_search"
                | "glob"
                | "grep"
                | "Glob"
                | "Grep",
            ) => relative_path(&args["path"], worktree)
                .or_else(|| relative_path(&args["search_path"], worktree))
                .or_else(|| relative_path(&args["directory_path"], worktree))
                .or_else(|| relative_path(&args["search_directory"], worktree)),
            Some("run_command" | "command" | "bash" | "Bash" | "command_execution") => {
                command_verb(&args["command"]).or_else(|| command_verb(&args["command_line"]))
            }
            _ => None,
        };
        Self {
            name: raw_name.and_then(tool_name),
            detail,
        }
    }
}

fn tool_name(name: &str) -> Option<String> {
    (!name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && scrub_diagnostic(name) == name)
        .then(|| name.to_owned())
}

fn relative_path(value: &Value, worktree: &Path) -> Option<String> {
    let raw = value.as_str()?;
    // Reject ambiguous mixed separators before Windows normalizes them into
    // ordinary components. Native Windows paths are displayed with forward slashes.
    if raw.contains('/') && raw.contains('\\') {
        return None;
    }
    let path = Path::new(raw);
    let path = if path.has_root() {
        path.strip_prefix(worktree).ok()?
    } else {
        path
    };
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => (),
            _ => return None,
        }
    }
    let relative = parts.join("/");
    (!relative.is_empty()
        && relative.len() <= 160
        && !relative.contains([':', '\\'])
        && !relative.chars().any(char::is_control)
        && scrub_diagnostic(&relative) == relative)
        .then_some(relative)
}

// Never report arguments, shell fragments, environment assignments or search text.
fn command_verb(value: &Value) -> Option<String> {
    let mut words = value.as_str()?.split_whitespace();
    let mut word = words.next()?;
    if matches!(word.rsplit('/').next()?, "bash" | "zsh" | "sh") {
        if !matches!(words.next()?, "-lc" | "-c") {
            return None;
        }
        word = words.next()?.trim_matches(['\'', '"']);
    }
    let verb = word.rsplit('/').next()?;
    matches!(
        verb,
        "cargo"
            | "git"
            | "rustc"
            | "rustfmt"
            | "npm"
            | "npx"
            | "pnpm"
            | "yarn"
            | "make"
            | "cmake"
            | "go"
            | "swift"
            | "python"
            | "python3"
            | "pytest"
            | "node"
            | "rg"
            | "ls"
            | "cat"
            | "sed"
            | "find"
            | "grep"
            | "head"
            | "tail"
            | "pwd"
    )
    .then(|| verb.to_owned())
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
    #[cfg(windows)]
    fn windows_activity_paths_stay_relative_and_unambiguous() {
        let root = Path::new(r"C:\project");
        assert_eq!(
            relative_path(&json!(r"C:\project\src\app.rs"), root).as_deref(),
            Some("src/app.rs")
        );
        for raw in [r"..\private", r"C:\other\file", r"src\sub/a", "src/line\nbreak"] {
            assert!(relative_path(&json!(raw), root).is_none());
        }
    }

    #[test]
    fn only_relative_paths_and_command_verbs_reach_the_timeline() -> Result<()> {
        let root = Path::new("/project");
        let events = RefCell::new(Vec::new());
        let sink = |e: &Observation| {
            events.borrow_mut().push(e.clone());
            Ok(())
        };
        let mut claude = Stream::new("claude", root, &sink);
        claude.line(br#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"abc","name":"Edit","input":{"file_path":"/project/src/a.rs","new_string":"private body"}}]}}"#)?;
        claude.line(br#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"abc","content":"private result"}]}}"#)?;
        let mut codex = Stream::new("codex", root, &sink);
        codex.line(br#"{"type":"item.started","item":{"type":"command_execution","command":"/bin/zsh -lc 'cargo test --token private'"}}"#)?;
        codex.line(br#"{"type":"item.completed","item":{"type":"file_change","changes":[{"path":"src/b.rs","diff":"private diff"}]}}"#)?;
        let mut agy = Stream::new("agy-cli", root, &sink);
        agy.line(br#"{"event":"step_update","step_update":{"step_id":"s1","step_type":"tool","state":"ACTIVE","tool_name":"write_file","tool_input":{"path":"/project/src/c.rs","content":"private body"}}}"#)?;
        agy.line(br#"{"event":"step_update","step_update":{"step_id":"s1","step_type":"tool","state":"DONE"}}"#)?;
        agy.line(br#"{"event":"step_update","step_update":{"step_type":"tool","state":"ACTIVE","tool_name":"run_command","input":{"command_line":"git status --private"}}}"#)?;
        let events = events.into_inner();
        let metadata: Vec<_> = events
            .iter()
            .map(|e| (e.tool_name.as_deref(), e.detail.as_deref()))
            .collect();
        assert_eq!(
            metadata,
            [
                (Some("Edit"), Some("src/a.rs")),
                (Some("Edit"), Some("src/a.rs")),
                (Some("command_execution"), Some("cargo")),
                (Some("file_change"), Some("src/b.rs")),
                (Some("write_file"), Some("src/c.rs")),
                (Some("write_file"), Some("src/c.rs")),
                (Some("run_command"), Some("git"))
            ]
        );
        assert!(!serde_json::to_string(&events)?.contains("private"));
        for path in [
            "/elsewhere/secret",
            "../escape",
            "C:\\private",
            "src/sk-hidden",
            "src/evil\\nname",
        ] {
            assert!(relative_path(&json!(path), root).is_none(), "{path}");
        }
        assert!(
            tool_name("sk-private").is_none()
                && command_verb(&json!("SECRET=private cargo")).is_none()
        );
        Ok(())
    }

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
        let mut stream = Stream::new("claude", Path::new("."), &sink);
        stream.line(br#"{"type":"assistant","message":{"usage":{"input_tokens":3},"content":[{"type":"thinking","thinking":"private"}]}}"#)?;
        let failure = br#"{"type":"result","subtype":"error_during_execution","is_error":true,"usage":{"input_tokens":3,"cache_read_input_tokens":0}}"#;
        stream.line(failure)?;
        stream.line(failure)?;
        assert_eq!(
            events.into_inner(),
            [Observation {
                kind: ActivityKind::TurnFailed,
                tool_name: None,
                detail: None,
                usage: Some(partial)
            }]
        );
        Ok(())
    }
}

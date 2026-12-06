use anyhow::{Context, Result, ensure};
use qiao_protocol::questions::QuestionAnswer;
use std::{fmt, path::PathBuf};

/// The only local tool server a native worker may start for this claim.
pub struct AskMcpConfig {
    pub qiao_bin: PathBuf,
    pub db_path: PathBuf,
    pub task_id: i64,
    pub attempt: u32,
    pub token: String,
}

impl fmt::Debug for AskMcpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AskMcpConfig")
            .field("task_id", &self.task_id)
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl AskMcpConfig {
    pub(super) fn command_and_args(&self) -> Result<(&str, Vec<String>)> {
        ensure!(
            self.qiao_bin.is_absolute() && self.db_path.is_absolute(),
            "ask_user requires absolute helper and database paths"
        );
        let binary = self
            .qiao_bin
            .to_str()
            .context("invalid UTF-8 helper path")?;
        let db = self
            .db_path
            .to_str()
            .context("invalid UTF-8 database path")?;
        ensure!(
            self.task_id > 0 && self.attempt > 0 && !self.token.is_empty(),
            "ask_user requires a task, attempt and lease token"
        );
        ensure!(
            ![binary, db, self.token.as_str()]
                .iter()
                .any(|s| s.chars().any(char::is_control)),
            "unexpected control character in ask_user configuration"
        );
        Ok((
            binary,
            vec![
                "mcp-ask".into(),
                "--db".into(),
                db.into(),
                "--task".into(),
                self.task_id.to_string(),
                "--attempt".into(),
                self.attempt.to_string(),
                "--token".into(),
                self.token.clone(),
            ],
        ))
    }
}

pub struct QuestionResolution {
    pub skipped: bool,
    pub answers: Vec<QuestionAnswer>,
}

impl QuestionResolution {
    pub(super) fn continuation(&self) -> Result<Vec<u8>> {
        let content = serde_json::json!({
            "status": if self.skipped { "skipped" } else { "answered" },
            "answers": &self.answers,
            "instruction": if self.skipped {
                "Continue the original task using the recommended defaults and your best judgement."
            } else {
                "Continue the original task using these answers."
            },
        });
        super::agy::prompt(&serde_json::to_string(&content)?)
    }
}

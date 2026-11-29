//! Normalized worker activity events and cumulative per-claim token usage snapshots.

use serde::{Deserialize, Serialize};

pub const ACTIVITY_LIMIT: usize = 512;
pub const ACTIVITY_HEAD: usize = 64;

#[derive(Debug, Deserialize, Serialize)]
pub struct ActivityEvent {
    pub seq: i64,
    pub kind: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    TurnStarted,
    ToolStarted,
    ToolCompleted,
    Message,
    TurnCompleted,
    TurnFailed,
}

impl ActivityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TurnStarted => "turn_started",
            Self::ToolStarted => "tool_started",
            Self::ToolCompleted => "tool_completed",
            Self::Message => "message",
            Self::TurnCompleted => "turn_completed",
            Self::TurnFailed => "turn_failed",
        }
    }
}

/// Cumulative token counters for one claim/attempt. Retransmitted snapshots must
/// replace/patch known fields idempotently, never add deltas onto prior counts.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Observation {
    pub kind: ActivityKind,
    pub usage: Option<TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

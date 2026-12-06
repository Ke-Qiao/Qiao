//! Run-local questions exchanged between a claimed agent and its operator.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MAX_QUESTIONS_PER_ATTEMPT: usize = 2;
pub const MAX_QUESTION_PAYLOAD_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionOption {
    #[schemars(length(min = 1))]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionItem {
    /// A unique identifier within this card, used to match answers to questions.
    #[schemars(length(min = 1))]
    pub id: String,
    #[schemars(length(min = 1))]
    pub question: String,
    #[serde(default)]
    pub multi_select: bool,
    /// Two to six choices with distinct labels. The UI also accepts a written answer.
    #[schemars(length(min = 2, max = 6))]
    pub options: Vec<QuestionOption>,
}

fn default_allow_skip() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionPromptInput {
    #[schemars(length(min = 1, max = 200))]
    pub title: String,
    #[serde(default = "default_allow_skip")]
    pub allow_skip: bool,
    /// One to five decisions for the operator.
    #[schemars(length(min = 1, max = 5))]
    pub questions: Vec<QuestionItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnswer {
    pub question_id: String,
    #[serde(default)]
    pub selected_labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct TaskQuestionCard {
    pub id: i64,
    pub task_id: i64,
    pub attempt: u32,
    #[schemars(extend("enum" = ["pending", "answered", "skipped", "cancelled"]))]
    pub status: String,
    #[schemars(length(min = 1, max = 200))]
    pub title: String,
    pub allow_skip: bool,
    #[schemars(length(min = 1, max = 5))]
    pub questions: Vec<QuestionItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Vec<QuestionAnswer>>,
    pub asked_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at_ms: Option<i64>,
}

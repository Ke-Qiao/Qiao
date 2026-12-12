//! Cross-platform wire, contract, placement, lineage and cryptographic primitives
//! shared between the Qiao control plane and headless worker nodes.

pub mod activity;
pub mod collisions;
pub mod coordination;
pub mod crypto;
pub mod discovery;
pub mod hub;
pub mod lineage;
pub mod placement;
pub mod questions;
pub mod redaction;

pub const NATIVE_AGENT_IDS: [&str; 3] = ["codex", "claude", "agy-cli"];
/// Local-only, host-managed sessions. These are never advertised as remote CLI tools.
pub const DESKTOP_AGENT_IDS: [&str; 3] = ["agy-app", "codex-app", "claude-app"];

/// Reasoning effort levels supported by Codex (`-c model_reasoning_effort="..."`).
pub const VALID_REASONING_EFFORTS: &[&str] =
    &["none", "low", "medium", "high", "xhigh", "ultra", "max"];

pub const CLAUDE_REASONING_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Validate a reasoning effort value against the strict allowlist to prevent
/// configuration or shell injection.
pub fn validate_reasoning_effort(effort: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        VALID_REASONING_EFFORTS.contains(&effort),
        "invalid reasoning effort {effort:?}; expected one of: {}",
        VALID_REASONING_EFFORTS.join(", ")
    );
    Ok(())
}

/// Antigravity's CLI accepts fewer effort levels than Codex.
pub fn validate_agent_reasoning_effort(agent: &str, effort: &str) -> anyhow::Result<()> {
    if agent == "agy-cli" {
        anyhow::ensure!(
            matches!(effort, "low" | "medium" | "high" | "xhigh" | "max"),
            "invalid Antigravity reasoning effort {effort:?}; expected low, medium, high, xhigh or max"
        );
    }
    validate_reasoning_effort(effort)
}

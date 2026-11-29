//! Kernel process identity, host lineage and containment-strength guarantees.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ProcessInstance {
    pub pid: u32,
    pub generation: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NativeLineage {
    pub host: String,
    pub boot: String,
    #[serde(default)]
    pub observer: String,
    pub root: ProcessInstance,
    pub descendants: Vec<ProcessInstance>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessCheck {
    pub observed: Vec<ProcessInstance>,
    pub refusal: Option<String>,
}

/// Honest classification of how strongly the host OS contains spawned descendants.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainmentLevel {
    /// Windows Job Object attached at `CreateProcessW` via `PROC_THREAD_ATTRIBUTE_JOB_LIST`
    /// with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and breakaway disabled.
    StrictJobObject,
    /// Linux per-attempt delegated cgroup v2 leaf killed via `cgroup.kill` and verified empty.
    StrictCgroupV2,
    /// macOS XNU `PROC_PIDT_BSDINFOWITHUNIQID` tracking monotonic birth parent generations.
    StrictKernelGeneration,
    /// Linux `setsid` + `killpg` + `/proc` double-sampling when no writable cgroup v2 leaf is available.
    /// Descendants that create a new session cannot be killed by `killpg` alone.
    BestEffortSession,
}

impl ContainmentLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StrictJobObject => "strict_job_object",
            Self::StrictCgroupV2 => "strict_cgroup_v2",
            Self::StrictKernelGeneration => "strict_kernel_generation",
            Self::BestEffortSession => "best_effort_session",
        }
    }

    pub fn is_strict(self) -> bool {
        matches!(
            self,
            Self::StrictJobObject | Self::StrictCgroupV2 | Self::StrictKernelGeneration
        )
    }
}

/// Post-termination verification result reported by a process supervisor.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupStatus {
    VerifiedEmpty,
    Incomplete,
}

impl CleanupStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VerifiedEmpty => "verified_empty",
            Self::Incomplete => "incomplete",
        }
    }
}

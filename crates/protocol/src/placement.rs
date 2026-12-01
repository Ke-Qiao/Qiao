//! Platform placement selectors, backward-compatible worker pool policies and
//! re-dispatch fencing modes.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetOs {
    Macos,
    Linux,
    Windows,
}

impl TargetOs {
    pub const fn current() -> Option<Self> {
        if cfg!(target_os = "macos") {
            Some(Self::Macos)
        } else if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else if cfg!(target_os = "windows") {
            Some(Self::Windows)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Linux => "linux",
            Self::Windows => "windows",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetArch {
    Aarch64,
    X86_64,
}

impl TargetArch {
    pub const fn current() -> Option<Self> {
        if cfg!(target_arch = "aarch64") {
            Some(Self::Aarch64)
        } else if cfg!(target_arch = "x86_64") {
            Some(Self::X86_64)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aarch64 => "aarch64",
            Self::X86_64 => "x86_64",
        }
    }
}

/// Run-level opt-in gate ensuring legacy templates without `runs_on` remain strictly local
/// even when remote workers are connected to the Hub.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerPoolPolicy {
    #[default]
    LocalOnly,
    Auto,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RedispatchPolicy {
    /// Permit re-dispatch after lease expiry while fencing stale publication in SQLite.
    #[default]
    FencedLease,
    /// Require verified process-tree stop confirmation (or new host `boot_id`) before re-dispatch.
    RequireVerifiedStop,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<TargetOs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<TargetArch>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub labels: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

impl Placement {
    pub fn validate(&self) -> anyhow::Result<()> {
        crate::hub::validate_labels(&self.labels)?;
        anyhow::ensure!(self.node.as_deref().is_none_or(crate::hub::valid_label), "invalid placement node ID");
        Ok(())
    }

    pub fn is_unconstrained(&self) -> bool {
        self.os.is_none() && self.arch.is_none() && self.labels.is_empty() && self.node.is_none()
    }

    pub fn allows_remote(&self, pool: WorkerPoolPolicy) -> bool {
        pool == WorkerPoolPolicy::Auto || !self.is_unconstrained()
    }

    pub fn matches_candidate(
        &self,
        pool: WorkerPoolPolicy,
        is_local_host: bool,
        os: TargetOs,
        arch: TargetArch,
        labels: &BTreeSet<String>,
        node_id: &str,
    ) -> bool {
        if !is_local_host && !self.allows_remote(pool) {
            return false;
        }
        self.os.is_none_or(|req| req == os)
            && self.arch.is_none_or(|req| req == arch)
            && self.node.as_deref().is_none_or(|req| req == node_id)
            && self.labels.is_subset(labels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unannotated_placement_stays_local_by_default_and_honors_explicit_pool_or_selector() {
        let default = Placement::default();
        let empty = BTreeSet::new();
        assert!(default.matches_candidate(
            WorkerPoolPolicy::LocalOnly,
            true,
            TargetOs::Macos,
            TargetArch::Aarch64,
            &empty,
            "local"
        ));
        assert!(!default.matches_candidate(
            WorkerPoolPolicy::LocalOnly,
            false,
            TargetOs::Windows,
            TargetArch::X86_64,
            &empty,
            "win-1"
        ));
        assert!(default.matches_candidate(
            WorkerPoolPolicy::Auto,
            false,
            TargetOs::Windows,
            TargetArch::X86_64,
            &empty,
            "win-1"
        ));

        let win_only = Placement {
            os: Some(TargetOs::Windows),
            arch: Some(TargetArch::X86_64),
            labels: BTreeSet::from(["msvc".to_owned()]),
            node: None,
        };
        assert!(!win_only.matches_candidate(
            WorkerPoolPolicy::LocalOnly,
            true,
            TargetOs::Macos,
            TargetArch::Aarch64,
            &empty,
            "local"
        ));
        assert!(win_only.matches_candidate(
            WorkerPoolPolicy::LocalOnly,
            false,
            TargetOs::Windows,
            TargetArch::X86_64,
            &BTreeSet::from(["msvc".to_owned(), "ssd".to_owned()]),
            "win-1"
        ));
    }
}

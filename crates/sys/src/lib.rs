//! Cross-platform OS primitives for Qiao: process-tree identity & containment,
//! Job Object / cgroup / session supervision, bounded regular-file reads and
//! sanitized Git environment setup.

pub mod fs_private;
pub mod git_env;
pub mod process_tree;
pub mod supervisor;
pub mod win_cmd;
#[cfg(unix)]
pub mod zlib;

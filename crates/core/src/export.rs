//! Reproducible, local export of **complete** UTF-8 objects. Slice/search/page
//! `sanitized_text`, never the input. Path/object-type checks precede this step.
mod patch;
mod policy;
mod scrub;

pub use patch::{
    unified_diff_paths, validate_patch_paths_against_snapshot,
    validate_unified_diff_against_snapshot,
};
pub use policy::{ExportPolicy, normalize_path};
pub(crate) use policy::Glob;

/// Even a single replacement makes the entire original file externally read-only.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ExportedFile {
    pub sanitized_text: String,
    pub redacted: bool,
    pub patch_writable: bool,
}

#[cfg(test)]
mod tests;

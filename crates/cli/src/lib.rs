//! Headless worker and control-plane entry points shared by the CLI, IPC and transport tests.
pub mod app;
#[cfg(unix)]
pub mod hub;
pub mod lan;
pub mod network;
#[cfg(unix)]
pub mod recipes;
pub mod relay;
pub mod worker;

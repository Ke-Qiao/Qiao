// The full Hub and SQLite control plane depend on Unix primitives.
#[cfg(unix)]
include!("main.rs");

#[cfg(windows)]
mod desktop;

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use clap::{Parser, Subcommand};
    #[derive(Parser)]
    #[command(version)]
    struct Cli {
        #[command(subcommand)]
        action: Action,
    }
    #[derive(Subcommand)]
    enum Action {
        /// Connect a desktop agent to the private local task queue.
        App(qiao::app::Options),
        #[command(subcommand)]
        Worker(qiao::worker::CommandLine),
        /// Run one local desktop request over stdin/stdout (JSON Lines).
        Desktop,
    }
    match Cli::parse().action {
        Action::App(options) => options.run()?,
        Action::Worker(cmd) => {
            let streams = cmd.streams_stdout();
            let value = cmd.run()?;
            if !streams {
                println!("{}", serde_json::to_string_pretty(&value)?);
            }
        }
        Action::Desktop => desktop::serve()?,
    }
    Ok(())
}

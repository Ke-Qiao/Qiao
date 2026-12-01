// The desktop control plane uses Unix process and filesystem primitives.
// Windows workers compile only the portable client and its dependencies.
#[cfg(unix)]
include!("main.rs");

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
        #[command(subcommand)]
        Worker(qiao::worker::CommandLine),
    }
    let Action::Worker(cmd) = Cli::parse().action;
    println!("{}", serde_json::to_string_pretty(&cmd.run()?)?);
    Ok(())
}

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "cli-assist",
    version,
    about = "Lean, token-efficient Rust coding agent harness"
)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}

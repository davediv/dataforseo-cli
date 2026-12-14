//! `dfs`: the whole DataForSEO v3 API on the command line.

use clap::Parser;

/// The whole DataForSEO v3 API on the command line, for AI agents and scripts.
#[derive(Debug, Parser)]
#[command(name = "dfs", version)]
struct Cli {}

fn main() {
    Cli::parse();
}

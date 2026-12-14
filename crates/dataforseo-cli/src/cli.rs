//! The command line's grammar: the flags every command accepts.

use clap::{Args, Parser, ValueEnum};

/// The whole DataForSEO v3 API on the command line, for AI agents and scripts.
#[derive(Debug, Parser)]
#[command(name = "dfs", version)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOptions,
}

/// The flags every command accepts, before or after the command's name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
pub struct GlobalOptions {
    /// Use the credentials and defaults of this profile
    #[arg(long, global = true, value_name = "NAME")]
    pub profile: Option<String>,

    /// Print results in this format
    #[arg(long, global = true, value_enum, value_name = "FORMAT")]
    pub format: Option<Format>,

    /// Log each request and its timing to stderr, without credentials
    #[arg(short, long, global = true)]
    pub verbose: bool,
}

/// A way to print a command's results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum Format {
    /// One JSON document
    Json,
    /// One JSON object per line
    Ndjson,
    /// Comma-separated values with a header row
    Csv,
    /// Aligned columns with a header
    Table,
}

//! The command line's grammar: the commands, and the flags every command accepts.
//!
//! Each command's own flags are defined beside what it does, in [`crate::commands`].

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::commands::api::ApiArgs;
use crate::commands::auth::AuthCommand;
use crate::commands::config::ConfigCommand;
use crate::commands::describe::DescribeArgs;
use crate::commands::geo::LookupArgs;
use crate::commands::runs::RunsCommand;
use crate::commands::search::SearchArgs;
use crate::commands::serp::SerpCommand;

/// The whole DataForSEO v3 API on the command line, for AI agents and scripts.
#[derive(Debug, Parser)]
#[command(name = "dfs", version)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOptions,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// The commands of `dfs`.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show the account's balance, total deposited, and rate and cost limits
    Account,
    /// Call any endpoint: dfs api <PATH> name=value ...
    Api(ApiArgs),
    /// Sign in, show who is signed in, and sign out
    #[command(subcommand)]
    Auth(AuthCommand),
    /// List, read and change settings: default location and language, cost cap, wait
    /// limit, concurrency and default profile
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Show one endpoint's method, family, kind and parameters, or one command's flags,
    /// compact fields and examples, offline
    Describe(DescribeArgs),
    /// Find a language code by name, in a search engine's cached list of languages
    #[command(after_help = "Examples:\n  dfs languages english\n  dfs languages de --engine bing")]
    Languages(LookupArgs),
    /// Find a location code by name, in a search engine's cached list of locations
    #[command(
        after_help = "Examples:\n  dfs locations jakarta\n  dfs locations \"united states\" --refresh"
    )]
    Locations(LookupArgs),
    /// List, show, resume and prune the runs the ledger keeps: resume collects a run's
    /// results again, and pays only for the inputs a cost cap left unsent
    #[command(subcommand)]
    Runs(RunsCommand),
    /// Find endpoints and commands by what they do, offline
    Search(SearchArgs),
    /// Search engine results as compact rows: organic results, Maps places, News articles,
    /// the AI Mode answer and autocomplete suggestions
    #[command(subcommand)]
    Serp(SerpCommand),
}

/// The flags every command accepts, before or after the command's name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
pub struct GlobalOptions {
    /// Use the credentials and defaults of this profile
    #[arg(long, global = true, value_name = "NAME")]
    pub profile: Option<String>,

    /// Print results in this format. Without it, a terminal gets readable text (indented
    /// JSON from `dfs api`) and a pipe gets JSON on one line; ndjson, csv and table print
    /// one line per row
    #[arg(long, global = true, value_enum, value_name = "FORMAT")]
    pub format: Option<Format>,

    /// Log each request and its timing to stderr, without credentials
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Send requests to DataForSEO's free sandbox, which answers with dummy data in the
    /// same shape
    #[arg(long, global = true)]
    pub sandbox: bool,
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

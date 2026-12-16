//! `dfs serp`: polished commands for search engine results pages (see [`crate::polished`]).
//!
//! `organic` returns Google's results for a query as compact rows: rank, type, title, URL,
//! domain and description.

use clap::{Args, Subcommand, ValueEnum};

use crate::failure::Failure;
use crate::locale::GeoArgs;
use crate::polished::{self, CallArgs, Field, Spec};
use crate::shell::Shell;

/// `dfs serp organic`.
pub static ORGANIC: Spec = Spec {
    name: "serp organic",
    about: "Google organic results for a query: rank, type, title, URL, domain and \
            description",
    endpoint: "serp/google/organic/live/advanced",
    queue: Some("serp/google/organic/task_post"),
    input: "keyword",
    fields: &[
        Field {
            name: "rank",
            from: "rank_absolute",
            about: "position among every element of the page, from 1",
        },
        Field {
            name: "type",
            from: "type",
            about: "the kind of element, such as organic, paid or people_also_ask",
        },
        Field {
            name: "title",
            from: "title",
            about: "the result's title",
        },
        Field {
            name: "url",
            from: "url",
            about: "the result's URL",
        },
        Field {
            name: "domain",
            from: "domain",
            about: "the result's domain",
        },
        Field {
            name: "description",
            from: "description",
            about: "the snippet shown under the title",
        },
    ],
    examples: &[
        "serp organic \"rust cli\" --location 2840 --language en",
        "serp organic \"best espresso\" --location 2826 --language en --depth 30 --device \
         mobile",
        "serp organic \"rust cli\" --location 2840 --language en --fields rank,url --format csv",
        "serp organic --input queries.txt --location 2840 --language en > rows.ndjson",
    ],
};

/// What `dfs serp` does.
#[derive(Debug, Subcommand)]
pub enum SerpCommand {
    #[command(about = ORGANIC.about, after_help = ORGANIC.help())]
    Organic(OrganicArgs),
}

/// The flags of `dfs serp organic`.
#[derive(Debug, Args)]
pub struct OrganicArgs {
    /// The search query. Leave it out to give many with --input
    #[arg(
        value_name = "QUERY",
        required_unless_present = "input",
        conflicts_with = "input"
    )]
    pub query: Option<String>,

    #[command(flatten)]
    pub geo: GeoArgs,

    /// How many results to ask for, 10 by default. Each 10 is billed as one page
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub depth: Option<u32>,

    /// The device to search from, desktop by default
    #[arg(long, value_enum, value_name = "DEVICE")]
    pub device: Option<Device>,

    #[command(flatten)]
    pub call: CallArgs,
}

/// A device a search is made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Device {
    Desktop,
    Mobile,
}

impl Device {
    /// The device as the API names it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
        }
    }
}

/// Runs `dfs serp`.
pub fn execute(command: SerpCommand, shell: &mut Shell) -> Result<(), Failure> {
    match command {
        SerpCommand::Organic(args) => organic(shell, &args),
    }
}

/// Runs `dfs serp organic`.
fn organic(shell: &mut Shell, args: &OrganicArgs) -> Result<(), Failure> {
    let base = |shell: &mut Shell| {
        let mut base = args.geo.resolve(shell, "google")?;
        if let Some(depth) = args.depth {
            base.insert("depth".to_owned(), depth.into());
        }
        if let Some(device) = args.device {
            base.insert("device".to_owned(), device.name().into());
        }
        Ok(base)
    };
    polished::run(shell, &ORGANIC, args.query.as_deref(), &args.call, base)
}

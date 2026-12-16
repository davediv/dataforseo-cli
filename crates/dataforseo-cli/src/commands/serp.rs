//! `dfs serp`: polished commands for search engine results pages (see [`crate::polished`]).
//!
//! `organic` returns the organic results of Google, Bing or Yahoo for a query as compact
//! rows: rank, type, title, URL, domain and description.

use clap::{Args, Subcommand, ValueEnum};

use crate::failure::Failure;
use crate::locale::GeoArgs;
use crate::polished::{self, CallArgs, Field, Spec};
use crate::shell::Shell;

/// `dfs serp organic`, on Google.
pub static ORGANIC: Spec = organic_on(
    "serp/google/organic/live/advanced",
    "serp/google/organic/task_post",
);

/// `dfs serp organic --engine bing`.
static ORGANIC_BING: Spec = organic_on(
    "serp/bing/organic/live/advanced",
    "serp/bing/organic/task_post",
);

/// `dfs serp organic --engine yahoo`.
static ORGANIC_YAHOO: Spec = organic_on(
    "serp/yahoo/organic/live/advanced",
    "serp/yahoo/organic/task_post",
);

/// `dfs serp organic` on the engine whose endpoints these are: the same command, compact
/// fields and examples on each.
const fn organic_on(endpoint: &'static str, queue: &'static str) -> Spec {
    Spec {
        name: "serp organic",
        about: "Organic results for a query from Google, Bing or Yahoo: rank, type, title, \
                URL, domain and description",
        endpoint,
        queue: Some(queue),
        input: "keyword",
        fields: ORGANIC_FIELDS,
        examples: ORGANIC_EXAMPLES,
    }
}

/// The compact fields of an organic result.
const ORGANIC_FIELDS: &[Field] = &[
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
];

/// The examples `dfs serp organic --help` shows.
const ORGANIC_EXAMPLES: &[&str] = &[
    "serp organic \"rust cli\" --location 2840 --language en",
    "serp organic \"best espresso\" --location 2826 --language en --depth 30 --device \
     mobile",
    "serp organic \"rust cli\" --location 2840 --language en --fields rank,url --format csv",
    "serp organic \"rust cli\" --engine bing --location 2840 --language en",
    "serp organic --input queries.txt --location 2840 --language en > rows.ndjson",
];

/// A search engine `dfs serp organic` searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OrganicEngine {
    Google,
    Bing,
    Yahoo,
}

impl OrganicEngine {
    /// The engine as API paths name it.
    const fn name(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Bing => "bing",
            Self::Yahoo => "yahoo",
        }
    }

    /// `dfs serp organic` on this engine.
    const fn spec(self) -> &'static Spec {
        match self {
            Self::Google => &ORGANIC,
            Self::Bing => &ORGANIC_BING,
            Self::Yahoo => &ORGANIC_YAHOO,
        }
    }
}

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

    /// The search engine. Location and language names are looked up in its own lists
    #[arg(long, value_enum, value_name = "ENGINE", default_value_t = OrganicEngine::Google)]
    pub engine: OrganicEngine,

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
        let mut base = args.geo.resolve(shell, args.engine.name())?;
        if let Some(depth) = args.depth {
            base.insert("depth".to_owned(), depth.into());
        }
        if let Some(device) = args.device {
            base.insert("device".to_owned(), device.name().into());
        }
        Ok(base)
    };
    let spec = args.engine.spec();
    polished::run(shell, spec, args.query.as_deref(), &args.call, base)
}

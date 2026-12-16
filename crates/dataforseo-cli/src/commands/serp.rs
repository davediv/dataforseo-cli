//! `dfs serp`: polished commands for search engine results pages (see [`crate::polished`]).
//!
//! `organic` returns the organic results of Google, Bing or Yahoo for a query as compact
//! rows: rank, type, title, URL, domain and description. `maps` returns Google Maps places,
//! `news` Google News articles, `ai-mode` Google's AI Mode answer with the sources it
//! cites, and `autocomplete` the suggestions of Google's search box.

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value};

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
        answer: None,
        rows_in: None,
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

/// `dfs serp maps`.
pub static MAPS: Spec = Spec {
    name: "serp maps",
    about: "Google Maps places for a query: rank, title, rating, reviews, address, \
            category, website and phone",
    endpoint: "serp/google/maps/live/advanced",
    queue: Some("serp/google/maps/task_post"),
    input: "keyword",
    answer: None,
    rows_in: None,
    fields: &[
        Field {
            name: "rank",
            from: "rank_absolute",
            about: "position in the list of places, from 1",
        },
        Field {
            name: "title",
            from: "title",
            about: "the place's name",
        },
        Field {
            name: "rating",
            from: "rating.value",
            about: "its average rating",
        },
        Field {
            name: "reviews",
            from: "rating.votes_count",
            about: "how many reviews the rating is from",
        },
        Field {
            name: "address",
            from: "address",
            about: "its address",
        },
        Field {
            name: "category",
            from: "category",
            about: "its main category, such as Coffee shop",
        },
        Field {
            name: "website",
            from: "url",
            about: "its website",
        },
        Field {
            name: "phone",
            from: "phone",
            about: "its phone number",
        },
    ],
    examples: &[
        "serp maps \"coffee\" --location \"San Francisco,California,United States\" --language en",
        "serp maps \"dentist\" --location 2826 --language en --depth 20 --fields title,rating,phone",
        "serp maps --input places.txt --location 2840 --language en --format csv > places.csv",
    ],
};

/// `dfs serp news`.
pub static NEWS: Spec = Spec {
    name: "serp news",
    about: "Google News articles for a query: rank, title, source, domain, URL, publication \
            time and snippet",
    endpoint: "serp/google/news/live/advanced",
    queue: Some("serp/google/news/task_post"),
    input: "keyword",
    answer: None,
    rows_in: None,
    fields: &[
        Field {
            name: "rank",
            from: "rank_absolute",
            about: "position among the articles, from 1",
        },
        Field {
            name: "title",
            from: "title",
            about: "the article's headline",
        },
        Field {
            name: "source",
            from: "source",
            about: "the publication, such as The Verge",
        },
        Field {
            name: "domain",
            from: "domain",
            about: "the article's domain",
        },
        Field {
            name: "url",
            from: "url",
            about: "the article's URL",
        },
        Field {
            name: "published",
            from: "timestamp",
            about: "when it was published, in UTC, such as 2026-12-15 10:00:00 +00:00",
        },
        Field {
            name: "snippet",
            from: "snippet",
            about: "the text shown under the headline",
        },
    ],
    examples: &[
        "serp news \"rust\" --location 2840 --language en",
        "serp news \"interest rates\" --location 2826 --language en --depth 30 --format csv",
        "serp news --input topics.txt --location 2840 --language en > articles.ndjson",
    ],
};

/// `dfs serp ai-mode`.
pub static AI_MODE: Spec = Spec {
    name: "serp ai-mode",
    about: "Google's AI Mode answer to a query, as text, with the sources it cites: \
            position, title, source, domain and URL",
    endpoint: "serp/google/ai_mode/live/advanced",
    queue: Some("serp/google/ai_mode/task_post"),
    input: "keyword",
    answer: Some("markdown"),
    rows_in: Some("references"),
    fields: &[
        Field {
            name: "position",
            from: "position",
            about: "the source's place among those the answer cites, from 1",
        },
        Field {
            name: "title",
            from: "title",
            about: "the title of the cited page",
        },
        Field {
            name: "source",
            from: "source",
            about: "the site or publication, such as Wikipedia",
        },
        Field {
            name: "domain",
            from: "domain",
            about: "the cited page's domain",
        },
        Field {
            name: "url",
            from: "url",
            about: "the cited page's URL",
        },
    ],
    examples: &[
        "serp ai-mode \"what is rust\" --location 2840 --language en",
        "serp ai-mode \"best espresso grinder\" --location 2826 --language en --jq .answer",
        "serp ai-mode --input questions.txt --location 2840 --language en > answers.ndjson",
    ],
};

/// `dfs serp autocomplete`.
pub static AUTOCOMPLETE: Spec = Spec {
    name: "serp autocomplete",
    about: "The suggestions Google's search box offers for a query: rank and suggestion",
    endpoint: "serp/google/autocomplete/live/advanced",
    queue: Some("serp/google/autocomplete/task_post"),
    input: "keyword",
    answer: None,
    rows_in: None,
    fields: &[
        Field {
            name: "rank",
            from: "rank_absolute",
            about: "position in the list of suggestions, from 1",
        },
        Field {
            name: "suggestion",
            from: "suggestion",
            about: "the suggested search",
        },
    ],
    examples: &[
        "serp autocomplete \"rust\" --location 2840 --language en",
        "serp autocomplete \"how to\" --location 2826 --language en --format csv",
        "serp autocomplete --input seeds.txt --location 2840 --language en > suggestions.ndjson",
    ],
};

/// What `dfs serp` does.
#[derive(Debug, Subcommand)]
pub enum SerpCommand {
    #[command(about = ORGANIC.about, after_help = ORGANIC.help())]
    Organic(OrganicArgs),
    #[command(about = MAPS.about, after_help = MAPS.help())]
    Maps(MapsArgs),
    #[command(about = NEWS.about, after_help = NEWS.help())]
    News(NewsArgs),
    #[command(about = AI_MODE.about, after_help = AI_MODE.help())]
    AiMode(AiModeArgs),
    #[command(about = AUTOCOMPLETE.about, after_help = AUTOCOMPLETE.help())]
    Autocomplete(AutocompleteArgs),
}

/// The query of a search, which `--input` replaces with many.
#[derive(Debug, Args)]
pub struct QueryArg {
    /// The search query. Leave it out to give many with --input
    #[arg(
        value_name = "QUERY",
        required_unless_present = "input",
        conflicts_with = "input"
    )]
    pub query: Option<String>,
}

/// The flags of `dfs serp organic`.
#[derive(Debug, Args)]
pub struct OrganicArgs {
    #[command(flatten)]
    pub query: QueryArg,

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

/// The flags of `dfs serp maps`.
#[derive(Debug, Args)]
pub struct MapsArgs {
    #[command(flatten)]
    pub query: QueryArg,

    #[command(flatten)]
    pub geo: GeoArgs,

    /// How many places to ask for, 100 by default and 700 at most. Each 100 is billed as
    /// one page
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub depth: Option<u32>,

    /// The device to search from, desktop by default
    #[arg(long, value_enum, value_name = "DEVICE")]
    pub device: Option<Device>,

    #[command(flatten)]
    pub call: CallArgs,
}

/// The flags of `dfs serp news`.
#[derive(Debug, Args)]
pub struct NewsArgs {
    #[command(flatten)]
    pub query: QueryArg,

    #[command(flatten)]
    pub geo: GeoArgs,

    /// How many articles to ask for, 10 by default and 200 at most. Each 10 is billed as
    /// one page
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub depth: Option<u32>,

    #[command(flatten)]
    pub call: CallArgs,
}

/// The flags of `dfs serp ai-mode`.
#[derive(Debug, Args)]
pub struct AiModeArgs {
    #[command(flatten)]
    pub query: QueryArg,

    #[command(flatten)]
    pub geo: GeoArgs,

    /// The device to search from, desktop by default
    #[arg(long, value_enum, value_name = "DEVICE")]
    pub device: Option<Device>,

    #[command(flatten)]
    pub call: CallArgs,
}

/// The flags of `dfs serp autocomplete`.
#[derive(Debug, Args)]
pub struct AutocompleteArgs {
    #[command(flatten)]
    pub query: QueryArg,

    #[command(flatten)]
    pub geo: GeoArgs,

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
        SerpCommand::Organic(args) => {
            let extra = depth_and_device(args.depth, args.device);
            let search = Search {
                spec: args.engine.spec(),
                engine: args.engine.name(),
                query: &args.query,
                geo: &args.geo,
                call: &args.call,
            };
            search.run(shell, extra)
        }
        SerpCommand::Maps(args) => {
            let extra = depth_and_device(args.depth, args.device);
            Search::on_google(&MAPS, &args.query, &args.geo, &args.call).run(shell, extra)
        }
        SerpCommand::News(args) => {
            let extra = depth_and_device(args.depth, None);
            Search::on_google(&NEWS, &args.query, &args.geo, &args.call).run(shell, extra)
        }
        SerpCommand::AiMode(args) => {
            let extra = depth_and_device(None, args.device);
            Search::on_google(&AI_MODE, &args.query, &args.geo, &args.call).run(shell, extra)
        }
        SerpCommand::Autocomplete(args) => {
            Search::on_google(&AUTOCOMPLETE, &args.query, &args.geo, &args.call)
                .run(shell, Map::new())
        }
    }
}

/// One polished SERP command, as its flags give it.
struct Search<'a> {
    spec: &'static Spec,
    /// The engine whose lists location and language names are looked up in.
    engine: &'static str,
    query: &'a QueryArg,
    geo: &'a GeoArgs,
    call: &'a CallArgs,
}

impl<'a> Search<'a> {
    /// A command on Google.
    const fn on_google(
        spec: &'static Spec,
        query: &'a QueryArg,
        geo: &'a GeoArgs,
        call: &'a CallArgs,
    ) -> Self {
        Self {
            spec,
            engine: "google",
            query,
            geo,
            call,
        }
    }

    /// Runs it: each task carries the location, the language and `extra`.
    fn run(self, shell: &mut Shell, extra: Map<String, Value>) -> Result<(), Failure> {
        let base = |shell: &mut Shell| {
            let mut base = self.geo.resolve(shell, self.engine)?;
            base.extend(extra);
            Ok(base)
        };
        polished::run(
            shell,
            self.spec,
            self.query.query.as_deref(),
            self.call,
            base,
        )
    }
}

/// The `depth` and `device` parameters a search was given.
fn depth_and_device(depth: Option<u32>, device: Option<Device>) -> Map<String, Value> {
    let mut extra = Map::new();
    if let Some(depth) = depth {
        extra.insert("depth".to_owned(), depth.into());
    }
    if let Some(device) = device {
        extra.insert("device".to_owned(), device.name().into());
    }
    extra
}

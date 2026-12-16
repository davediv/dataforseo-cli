//! `dfs serp`: polished commands for search engine results pages (see [`crate::polished`]).
//!
//! `organic` returns Google's results for a query as compact rows: rank, type, title, URL,
//! domain and description.

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value};

use crate::failure::Failure;
use crate::polished::{self, CallArgs, Field, Spec};
use crate::shell::Shell;

/// `dfs serp organic`.
pub static ORGANIC: Spec = Spec {
    name: "serp organic",
    about: "Google organic results for a query: rank, type, title, URL, domain and \
            description",
    endpoint: "serp/google/organic/live/advanced",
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
    /// The search query
    #[arg(value_name = "QUERY")]
    pub query: String,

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

/// Where and in which language to search.
#[derive(Debug, Args)]
pub struct GeoArgs {
    /// Where to search: a location code such as 2840, or a full location name such as
    /// "London,England,United Kingdom"
    #[arg(long, value_name = "LOCATION")]
    pub location: Option<String>,

    /// The language of the search: a code such as en, or a name such as English
    #[arg(long, value_name = "LANGUAGE")]
    pub language: Option<String>,
}

impl GeoArgs {
    /// Adds the location and language to a task: a code as `location_code` or
    /// `language_code`, a name as `location_name` or `language_name`.
    pub fn add_to(&self, task: &mut Map<String, Value>) {
        if let Some(location) = self.location.as_deref().map(str::trim) {
            match location.parse::<u64>() {
                Ok(code) => task.insert("location_code".to_owned(), code.into()),
                Err(_) => task.insert("location_name".to_owned(), location.into()),
            };
        }
        if let Some(language) = self.language.as_deref().map(str::trim) {
            let field = if is_language_code(language) {
                "language_code"
            } else {
                "language_name"
            };
            task.insert(field.to_owned(), language.into());
        }
    }
}

/// Whether a language is given by its code, such as `en` or `zh-TW`, rather than its name.
fn is_language_code(language: &str) -> bool {
    let (base, region) = language.split_once('-').unwrap_or((language, ""));
    (2..=3).contains(&base.len())
        && base.chars().all(|c| c.is_ascii_alphabetic())
        && region.chars().all(|c| c.is_ascii_alphanumeric())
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
    let mut task = Map::new();
    task.insert("keyword".to_owned(), args.query.clone().into());
    args.geo.add_to(&mut task);
    if let Some(depth) = args.depth {
        task.insert("depth".to_owned(), depth.into());
    }
    if let Some(device) = args.device {
        task.insert("device".to_owned(), device.name().into());
    }
    polished::call(shell, &ORGANIC, task, &args.call)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_code_is_told_from_a_name() {
        for code in ["en", "pt", "zh-TW", "haw"] {
            assert!(is_language_code(code), "{code}");
        }
        for name in ["English", "Portuguese (Brazil)", "e", ""] {
            assert!(!is_language_code(name), "{name}");
        }
    }
}

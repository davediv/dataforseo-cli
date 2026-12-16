//! `dfs locations` and `dfs languages`: find a location or language code by name.
//!
//! Each search engine has its own lists, Google's unless `--engine` names another. A list
//! is fetched from its free reference endpoint on first use and then searched in the cache
//! (see [`crate::reference`]), offline. A name matches when it holds the text searched for,
//! whatever its case; a code matches when it is the text. The closest matches come first.
//!
//! A terminal gets a table; a pipe gets a JSON array, empty when nothing matches.

use clap::{Args, ValueEnum};
use serde_json::Value;

use crate::failure::Failure;
use crate::output::{self, RowFormat};
use crate::reference::{self, List};
use crate::shape::select_row;
use crate::shell::Shell;

/// A search engine whose lists are searched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum Engine {
    #[default]
    Google,
    Bing,
    Yahoo,
    Baidu,
    Seznam,
    Youtube,
}

impl Engine {
    /// The engine as the API's paths name it.
    const fn name(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Bing => "bing",
            Self::Yahoo => "yahoo",
            Self::Baidu => "baidu",
            Self::Seznam => "seznam",
            Self::Youtube => "youtube",
        }
    }
}

/// The flags of `dfs locations` and `dfs languages`.
#[derive(Debug, Args)]
pub struct LookupArgs {
    /// The name, or part of it, to look for, such as jakarta; or a code
    #[arg(value_name = "NAME")]
    pub name: String,

    /// The search engine whose list to search
    #[arg(long, value_enum, default_value_t, value_name = "ENGINE")]
    pub engine: Engine,

    /// Fetch the list again now, in place of the cached one
    #[arg(long)]
    pub refresh: bool,
}

/// The fields a lookup prints of each entry of `list`, in order: the name, the code, and for
/// a location its country and type.
const fn shown(list: List) -> &'static [&'static str] {
    match list {
        List::Locations => &[
            "location_name",
            "location_code",
            "country_iso_code",
            "location_type",
        ],
        List::Languages => &["language_name", "language_code"],
    }
}

/// Runs `dfs locations` or `dfs languages`.
pub fn execute(list: List, args: LookupArgs, shell: &mut Shell) -> Result<(), Failure> {
    let path = list.path(args.engine.name());
    let entries = reference::rows(shell, &path, args.refresh)?;
    let rows: Vec<Value> = reference::matching(&entries, list, &args.name)
        .into_iter()
        .map(|entry| select_row(entry, shown(list)))
        .collect();
    if rows.is_empty() {
        shell.note(&format!(
            "No {} of {} matches {:?}.",
            list.noun(),
            args.engine.name(),
            args.name
        ));
    }
    if shell.readable() {
        if rows.is_empty() {
            return Ok(());
        }
        return output::print_rows(shell, RowFormat::Table, rows, None);
    }
    output::data(shell, Value::Array(rows))
}

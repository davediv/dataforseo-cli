//! `dfs search`: find endpoints, and the polished commands that call them, by what they do,
//! in the built-in catalogue. It needs no network and no credentials.
//!
//! A phrase is split into words, and each endpoint scores by where it holds them: a word
//! of its path counts most, the start of a word of its path less, its description least.
//! A plural `s` is ignored, so `anchor` finds `anchors`. The phrase as a whole inside the
//! path scores extra. A polished command scores by its name and its endpoint's path, and
//! what it does. Equal scores go to a polished command first, then to the endpoint that
//! answers at once (Live) before the queued and reference ones, then to the shorter path.

use std::cmp::Reverse;
use std::fmt::Write as _;

use clap::Args;
use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind};
use serde_json::{Value, json};

use crate::failure::Failure;
use crate::output;
use crate::polished::{self, Spec};
use crate::shell::Shell;

/// The longest description a result carries, in characters.
const SUMMARY_LENGTH: usize = 160;

/// The flags of `dfs search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// What the endpoint does, such as "keyword difficulty"
    #[arg(required = true, value_name = "PHRASE")]
    pub phrase: Vec<String>,

    /// The most results to show
    #[arg(long, value_name = "N", default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: u32,
}

/// Runs `dfs search`.
pub fn execute(args: SearchArgs, shell: &mut Shell) -> Result<(), Failure> {
    let phrase = args.phrase.join(" ");
    let limit = usize::try_from(args.limit).unwrap_or(usize::MAX);
    let found = search(Catalogue::embedded(), &phrase, limit);
    if found.is_empty() && shell.readable() {
        shell.note(&format!("No endpoint matches \"{phrase}\"."));
        return Ok(());
    }
    let readable = || {
        let mut text = String::new();
        for found in &found {
            // Writing to a String cannot fail.
            let _ = match found {
                Found::Command(spec) => write!(
                    text,
                    "dfs {}  (command, calls {})\n    {}\n",
                    spec.name, spec.endpoint, spec.about
                ),
                Found::Endpoint(endpoint) => write!(
                    text,
                    "{}  ({})\n    {}\n",
                    endpoint.path(),
                    endpoint.kind(),
                    summary(endpoint.description())
                ),
            };
        }
        text
    };
    let data = || Value::Array(found.iter().map(row).collect());
    output::print(shell, readable, data)
}

/// What a search finds: a polished command or an endpoint.
#[derive(Debug, Clone, Copy)]
enum Found<'a> {
    Command(&'static Spec),
    Endpoint(&'a Endpoint),
}

impl Found<'_> {
    /// The text its path words come from: an endpoint's path, or a command's name and its
    /// endpoint's path.
    fn path(&self) -> String {
        match self {
            Self::Command(spec) => format!("{} {}", spec.name, spec.endpoint),
            Self::Endpoint(endpoint) => endpoint.path().to_owned(),
        }
    }

    /// What it does.
    fn description(&self) -> &str {
        match self {
            Self::Command(spec) => spec.about,
            Self::Endpoint(endpoint) => endpoint.description(),
        }
    }

    /// Its order among equal scores: a command first, then the endpoints by kind.
    fn rank(&self) -> u8 {
        match self {
            Self::Command(_) => 0,
            Self::Endpoint(endpoint) => 1 + kind_rank(endpoint.kind()),
        }
    }
}

/// The polished commands and endpoints that match `phrase`, best first, at most `limit`
/// of them.
fn search<'a>(catalogue: &'a Catalogue, phrase: &str, limit: usize) -> Vec<Found<'a>> {
    let terms: Vec<String> = words(phrase).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let joined = terms.join("_");
    let candidates = polished::COMMANDS
        .iter()
        .map(|spec| Found::Command(spec))
        .chain(catalogue.endpoints().iter().map(Found::Endpoint));
    let mut scored: Vec<(u32, usize, String, Found)> = candidates
        .filter_map(|found| {
            let path = found.path();
            let (points, matched) = score(&terms, &joined, &path, found.description())?;
            Some((points, matched, path, found))
        })
        .collect();
    // The most points first, then the most terms matched, a command before an endpoint,
    // and the shortest path, then the path itself.
    scored.sort_by(|a, b| order(a).cmp(&order(b)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, _, found)| found)
        .collect()
}

/// The key a scored result sorts by: see [`search`].
fn order<'s>(
    (points, matched, path, found): &'s (u32, usize, String, Found),
) -> (Reverse<u32>, Reverse<usize>, u8, usize, &'s str) {
    (
        Reverse(*points),
        Reverse(*matched),
        found.rank(),
        path.len(),
        path,
    )
}

/// How well a path and a description match the terms: their points and how many terms
/// they hold. `None` when they hold none. `joined` is the terms joined by `_`, which earns
/// more where the path holds them in that order.
fn score(terms: &[String], joined: &str, path: &str, description: &str) -> Option<(u32, usize)> {
    let path: Vec<String> = words(path).collect();
    let mut points = 0;
    let mut matched = 0;
    let mut unfound = Vec::new();
    for term in terms {
        let found = if path.contains(term) {
            3
        } else if path.iter().any(|word| word.starts_with(term.as_str())) {
            2
        } else {
            unfound.push(term);
            continue;
        };
        points += found;
        matched += 1;
    }
    // The description is read only for the terms the path lacks, and only as far as it
    // needs to be.
    for word in words(description) {
        if unfound.is_empty() {
            break;
        }
        let before = unfound.len();
        unfound.retain(|term| **term != word);
        let found = before - unfound.len();
        points += u32::try_from(found).unwrap_or(u32::MAX);
        matched += found;
    }
    if matched == 0 {
        return None;
    }
    if terms.len() > 1 && path.join("_").contains(joined) {
        points += 2;
    }
    Some((points, matched))
}

/// The words of a text: lower case, split at anything but a letter or a digit, with a
/// plural `s` dropped.
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| stem(word.to_lowercase()))
}

/// A word without its plural `s`: `anchors` is `anchor`, while `address` and `is` stay.
fn stem(mut word: String) -> String {
    if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
        word.pop();
    }
    word
}

/// The order of kinds among equal scores: what answers at once first.
fn kind_rank(kind: Kind) -> u8 {
    match kind {
        Kind::Live => 0,
        Kind::TaskPost => 1,
        Kind::Other => 2,
        Kind::Reference => 3,
        Kind::TaskResult => 4,
        Kind::Readiness => 5,
    }
}

/// One result: the endpoint's path, family, kind and a one-line description. A polished
/// command also has its `command`, the path is that of the endpoint it calls, and its kind
/// is `command`.
fn row(found: &Found) -> Value {
    match found {
        Found::Command(spec) => json!({
            "command": format!("dfs {}", spec.name),
            "path": spec.endpoint,
            "family": Catalogue::embedded().get(spec.endpoint).map(Endpoint::family),
            "kind": "command",
            "description": spec.about,
        }),
        Found::Endpoint(endpoint) => json!({
            "path": endpoint.path(),
            "family": endpoint.family(),
            "kind": endpoint.kind().as_str(),
            "description": summary(endpoint.description()),
        }),
    }
}

/// A description in one line: its first sentence, cut to [`SUMMARY_LENGTH`] characters.
fn summary(description: &str) -> String {
    let line = description.lines().next().unwrap_or_default().trim();
    let sentence = line.find(". ").map_or(line, |end| &line[..=end]);
    if sentence.chars().count() <= SUMMARY_LENGTH {
        return sentence.to_owned();
    }
    let cut: String = sentence.chars().take(SUMMARY_LENGTH - 1).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plural_s_is_dropped_from_words_long_enough_to_have_one() {
        assert_eq!(stem("anchors".to_owned()), "anchor");
        assert_eq!(stem("keywords".to_owned()), "keyword");
        assert_eq!(stem("address".to_owned()), "address");
        assert_eq!(stem("ads".to_owned()), "ads");
    }

    #[test]
    fn a_summary_is_the_first_sentence_on_one_line() {
        assert_eq!(summary("One thing. Another.\nMore."), "One thing.");
        assert_eq!(summary("No full stop"), "No full stop");
        let long = "word ".repeat(100);
        let cut = summary(&long);
        assert_eq!(cut.chars().count(), SUMMARY_LENGTH);
        assert!(cut.ends_with('…'));
    }
}

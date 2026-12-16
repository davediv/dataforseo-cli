//! Where and in which language a polished command searches: `--location` and `--language`,
//! or the profile's defaults, resolved to the codes the API takes.
//!
//! A location is a code, such as 2840, or a name, such as `United States` or `London`; a
//! language is a code, such as `en`, or a name, such as `English`. A code is sent as it
//! is. A name is looked up in the engine's reference list ([`crate::reference`], cached
//! for 30 days) and sent as its code: a name that is a whole entry's name wins, then a
//! name that only one entry holds. A name several entries hold is a usage error listing
//! them with their codes.
//!
//! A flag that is absent takes the selected profile's default (`dfs config set
//! default-location` and `default-language`). With neither, the command fails before any
//! request and names the flag: it never searches another country instead.

use std::fmt::Write as _;

use clap::Args;
use serde_json::{Map, Value};

use crate::config::{ConfigFile, Profile};
use crate::failure::Failure;
use crate::output::text_of;
use crate::reference::{self, List};
use crate::shell::Shell;

/// How many candidates an ambiguous name's error lists.
const CANDIDATES: usize = 10;

/// Where and in which language to search.
#[derive(Debug, Args)]
pub struct GeoArgs {
    /// Where to search: a location code such as 2840, or a name such as "United States".
    /// The profile's default-location when absent
    #[arg(long, value_name = "LOCATION")]
    pub location: Option<String>,

    /// The language of the search: a code such as en, or a name such as English. The
    /// profile's default-language when absent
    #[arg(long, value_name = "LANGUAGE")]
    pub language: Option<String>,
}

/// Whether `value` is already a code of `list`: digits for a location, and for a language
/// two or three letters with a region after a hyphen, such as `en` or `zh-TW`.
fn is_code(list: List, value: &str) -> bool {
    match list {
        List::Locations => !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
        List::Languages => {
            let (base, region) = value.split_once('-').unwrap_or((value, ""));
            (2..=3).contains(&base.len())
                && base.chars().all(|c| c.is_ascii_alphabetic())
                && region.chars().all(|c| c.is_ascii_alphanumeric())
        }
    }
}

impl GeoArgs {
    /// The location and language as the task's `location_code` and `language_code`, from
    /// the flags or else the profile's defaults, names looked up in `engine`'s lists.
    ///
    /// Both are checked to be there before anything is looked up, so a missing one sends
    /// nothing.
    pub fn resolve(&self, shell: &mut Shell, engine: &str) -> Result<Map<String, Value>, Failure> {
        let profile = if self.location.is_none() || self.language.is_none() {
            let (_, config, name) = ConfigFile::open(shell)?;
            let profile = config.profiles.get(&name).cloned().unwrap_or_default();
            Some((name, profile))
        } else {
            None
        };
        let defaults = profile.as_ref().map(|(_, profile)| profile);
        let location = given(&self.location, defaults, List::Locations)
            .ok_or_else(|| missing(List::Locations, profile.as_ref()))?;
        let language = given(&self.language, defaults, List::Languages)
            .ok_or_else(|| missing(List::Languages, profile.as_ref()))?;

        let mut task = Map::new();
        for (list, value) in [(List::Locations, location), (List::Languages, language)] {
            let code = code_of(shell, list, &value, engine)?;
            task.insert(list.code_field().to_owned(), code);
        }
        Ok(task)
    }
}

/// The value of the setting looked up in `list`: its flag, else the profile's default. A
/// blank flag is absent.
fn given(flag: &Option<String>, profile: Option<&Profile>, list: List) -> Option<String> {
    let flag = flag
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(flag) = flag {
        return Some(flag.to_owned());
    }
    let profile = profile?;
    match list {
        List::Locations => profile.default_location.as_ref().map(ToString::to_string),
        List::Languages => profile.default_language.clone(),
    }
}

/// The failure for the setting looked up in `list` when neither its flag nor the profile
/// gives it. Its flag is `--location` or `--language`, and its key in `dfs config set`
/// `default-location` or `default-language`.
fn missing(list: List, profile: Option<&(String, Profile)>) -> Failure {
    let name = profile.map_or("default", |(name, _)| name.as_str());
    let noun = list.noun();
    Failure::usage(format!(
        "no {noun}: pass --{noun}, or set a default for profile `{name}`"
    ))
    .with_hint(format!(
        "Pass --{noun} <name or code>, or run `dfs config set default-{noun} <name or code>` \
         once. Find one with `{} <name>`.",
        lookup(list)
    ))
}

/// The command that finds an entry of `list` by name: `dfs locations` or `dfs languages`.
fn lookup(list: List) -> String {
    format!("dfs {}s", list.noun())
}

/// The code to send for a value: the value itself when it is a code, else the code of the
/// one entry of `engine`'s list it names.
fn code_of(shell: &mut Shell, list: List, value: &str, engine: &str) -> Result<Value, Failure> {
    if is_code(list, value) {
        return Ok(match list {
            List::Locations => value
                .parse::<u64>()
                .map_or_else(|_| value.into(), Value::from),
            List::Languages => value.into(),
        });
    }
    let rows = reference::rows(shell, &list.path(engine), false)?;
    let entry = pick(&rows, list, value)?;
    entry.get(list.code_field()).cloned().ok_or_else(|| {
        Failure::unexpected(format!(
            "the {} list has an entry without a code",
            list.noun()
        ))
    })
}

/// The one entry a name means: the one whose whole name it is, else the only one holding
/// it. None or several is a usage error, several listed with their codes.
fn pick<'a>(rows: &'a [Value], list: List, name: &str) -> Result<&'a Value, Failure> {
    let found = reference::matching(rows, list, name);
    let whole: Vec<&Value> = found
        .iter()
        .copied()
        .filter(|entry| name_of(entry, list).eq_ignore_ascii_case(name))
        .collect();
    match (whole.as_slice(), found.as_slice()) {
        ([one], _) | ([], [one]) => Ok(one),
        (_, []) => Err(
            Failure::usage(format!("no {} is called \"{name}\"", list.noun())).with_hint(format!(
                "Find one with `{} <part of its name>`, and pass its name or code.",
                lookup(list)
            )),
        ),
        (_, several) => {
            let candidates = if whole.len() > 1 { &whole } else { several };
            let mut hint = format!(
                "\"{name}\" matches {} {}s; pass one of them by its full name or code:",
                candidates.len(),
                list.noun()
            );
            for entry in candidates.iter().take(CANDIDATES) {
                let code = entry.get(list.code_field()).unwrap_or(&Value::Null);
                // Writing to a String cannot fail.
                let _ = write!(hint, "\n  {}  {}", name_of(entry, list), text_of(code));
            }
            if candidates.len() > CANDIDATES {
                let _ = write!(
                    hint,
                    "\n  … and {} more: `{} {name}` lists them all.",
                    candidates.len() - CANDIDATES,
                    lookup(list)
                );
            }
            Err(
                Failure::usage(format!("\"{name}\" matches more than one {}", list.noun()))
                    .with_hint(hint),
            )
        }
    }
}

/// An entry's name.
fn name_of(entry: &Value, list: List) -> &str {
    entry
        .get(list.name_field())
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_code_is_told_from_a_name() {
        for code in ["en", "pt", "zh-TW", "haw"] {
            assert!(is_code(List::Languages, code), "{code}");
        }
        for name in ["English", "Portuguese (Brazil)", "e", ""] {
            assert!(!is_code(List::Languages, name), "{name}");
        }
        assert!(is_code(List::Locations, "2840"));
        assert!(!is_code(List::Locations, "United States"));
        assert!(!is_code(List::Locations, ""));
    }

    #[test]
    fn a_whole_name_wins_over_names_that_hold_it() {
        let rows = vec![
            json!({"location_name": "New York,New York,United States", "location_code": 1023191}),
            json!({"location_name": "United States", "location_code": 2840}),
        ];

        let found = pick(&rows, List::Locations, "united states").unwrap();

        assert_eq!(found["location_code"], 2840);
    }

    #[test]
    fn a_part_only_one_entry_holds_is_that_entry_and_several_are_an_error() {
        let rows = vec![
            json!({"location_name": "Springfield,Illinois,United States", "location_code": 1016367}),
            json!({"location_name": "Springfield,Missouri,United States", "location_code": 1016500}),
            json!({"location_name": "Jakarta,Jakarta,Indonesia", "location_code": 1007700}),
        ];

        assert_eq!(
            pick(&rows, List::Locations, "jakarta").unwrap()["location_code"],
            1007700
        );
        let error = pick(&rows, List::Locations, "Springfield").unwrap_err();
        let hint = error.hint().unwrap_or_default();
        assert!(
            hint.contains("Springfield,Illinois,United States  1016367"),
            "{hint}"
        );
        assert!(
            hint.contains("Springfield,Missouri,United States  1016500"),
            "{hint}"
        );
        assert!(pick(&rows, List::Locations, "Atlantis").is_err());
    }
}

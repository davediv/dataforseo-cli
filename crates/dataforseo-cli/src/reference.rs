//! The free reference lists, such as the locations and languages a search engine takes,
//! cached on disk.
//!
//! A list is fetched from its reference endpoint on first use, and kept as one JSON file in
//! the per-user cache directory for [`MAX_AGE`]: a lookup in a cached list sends no
//! request, needs no credentials and works offline. A list older than that is fetched
//! again on its next use, and a refresh fetches it at once. When a stale list cannot be
//! fetched again, the stale one is used, with a warning; with no list cached, the failure
//! to fetch it is the command's.
//!
//! Only reference endpoints, which are free, are cached: the result of a paid call is never
//! kept. The sandbox's lists, which hold dummy data, are kept apart from the real ones.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use dataforseo_client::catalogue::{Catalogue, Kind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::clock::unix_seconds;
use crate::failure::Failure;
use crate::files::{create_private_dir, replace_private};
use crate::shell::{self, Shell};
use crate::{credentials, output};

/// How long a cached list is used before it is fetched again: 30 days.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The folder of the reference lists inside the cache directory.
const LISTS_DIR: &str = "reference";

/// The folder of the sandbox's lists inside [`LISTS_DIR`].
const SANDBOX_DIR: &str = "sandbox";

/// A list of a search engine's: where it searches, or in which language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    Locations,
    Languages,
}

impl List {
    /// The reference endpoint of this list for `engine`, as the API's paths name it, such
    /// as `serp/google/locations`.
    pub fn path(self, engine: &str) -> String {
        format!("serp/{engine}/{}s", self.noun())
    }

    /// The field of an entry's name.
    pub const fn name_field(self) -> &'static str {
        match self {
            Self::Locations => "location_name",
            Self::Languages => "language_name",
        }
    }

    /// The field of an entry's code, which is also the task's.
    pub const fn code_field(self) -> &'static str {
        match self {
            Self::Locations => "location_code",
            Self::Languages => "language_code",
        }
    }

    /// What one entry is, for messages.
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Locations => "location",
            Self::Languages => "language",
        }
    }
}

/// A reference list as the cache keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Cached {
    /// The reference endpoint the list came from, such as `serp/google/locations`.
    endpoint: String,
    /// When it was fetched, in seconds since the Unix epoch.
    fetched_at: u64,
    /// Its entries, as the API gave them.
    rows: Vec<Value>,
}

/// The entries of the reference list at `path`: the cached ones while they are fresh and
/// `refresh` is not asked for, and otherwise those fetched from the API, which replace them
/// in the cache.
pub fn rows(shell: &mut Shell, path: &str, refresh: bool) -> Result<Vec<Value>, Failure> {
    let is_reference = Catalogue::embedded()
        .get(path)
        .is_some_and(|endpoint| endpoint.kind() == Kind::Reference);
    if !is_reference {
        return Err(Failure::unexpected(format!(
            "{path} is not a reference list, and only those are cached"
        )));
    }
    let file = file_of(shell, path);
    let mut cached = file.as_ref().and_then(|file| read(file, path));
    let now = unix_seconds(SystemTime::now());
    let fresh = |cached: &mut Cached| now.saturating_sub(cached.fetched_at) < MAX_AGE.as_secs();
    if let Some(cached) = cached.take_if(|cached| !refresh && fresh(cached)) {
        return Ok(cached.rows);
    }

    let fetched = fetch(shell, path);
    let rows = match (fetched, cached) {
        (Ok(rows), _) => rows,
        (Err(failure), Some(stale)) if !refresh => {
            shell.warn(&format!(
                "the cached list of {path} is older than {} days and cannot be fetched again \
                 ({}): it is used as it is",
                MAX_AGE.as_secs() / 86_400,
                failure.message()
            ));
            return Ok(stale.rows);
        }
        (Err(failure), _) => return Err(failure),
    };
    if let Some(file) = file {
        let cached = Cached {
            endpoint: path.to_owned(),
            fetched_at: now,
            rows,
        };
        if let Err(error) = write(&file, &cached) {
            shell.warn(&format!(
                "the list of {path} cannot be cached in {}: {error}",
                file.display()
            ));
        }
        return Ok(cached.rows);
    }
    Ok(rows)
}

/// Fetches the reference list at `path` from the API.
fn fetch(shell: &mut Shell, path: &str) -> Result<Vec<Value>, Failure> {
    let client = credentials::client(shell)?;
    let response = shell::block_on(client.get(path))??.into_checked()?;
    Ok(output::results(response))
}

/// The cache file of the list at `path`: its path with each `/` made `__`, inside the
/// sandbox's own folder when the call goes to the sandbox. `None` when there is no cache
/// directory.
fn file_of(shell: &Shell, path: &str) -> Option<PathBuf> {
    let mut dir = shell.env().cache_dir()?.join(LISTS_DIR);
    if shell.options().sandbox {
        dir = dir.join(SANDBOX_DIR);
    }
    Some(dir.join(format!("{}.json", path.replace('/', "__"))))
}

/// The cached list in `file`, when it holds the list at `path` and can be read.
fn read(file: &Path, path: &str) -> Option<Cached> {
    let text = fs::read(file).ok()?;
    let cached: Cached = serde_json::from_slice(&text).ok()?;
    (cached.endpoint == path).then_some(cached)
}

/// Writes a list to its cache file, in one step.
fn write(file: &Path, cached: &Cached) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        create_private_dir(dir)?;
    }
    let bytes = serde_json::to_vec(cached).map_err(std::io::Error::other)?;
    replace_private(file, &bytes)
}

/// The entries of a list whose name holds `query`, ignoring case, or whose code is
/// `query`. Those whose whole name is the query come first, then those whose name starts
/// with it, then the rest, each in the list's order.
pub fn matching<'a>(rows: &'a [Value], list: List, query: &str) -> Vec<&'a Value> {
    let query = query.trim().to_lowercase();
    let mut found: Vec<(u8, &Value)> = rows
        .iter()
        .filter_map(|row| {
            let name = row.get(list.name_field())?.as_str()?.to_lowercase();
            let code = output::text_of(row.get(list.code_field())?).to_lowercase();
            let rank = if name == query || code == query {
                0
            } else if name.starts_with(&query) {
                1
            } else if name.contains(&query) {
                2
            } else {
                return None;
            };
            Some((rank, row))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, row)| row).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn names(found: &[&Value]) -> Vec<String> {
        found
            .iter()
            .map(|row| row["location_name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn matches_ignore_case_take_part_of_a_name_and_put_the_closest_first() {
        let rows = vec![
            json!({"location_name": "South Jakarta,Jakarta,Indonesia", "location_code": 1}),
            json!({"location_name": "Jakarta,Jakarta,Indonesia", "location_code": 2}),
            json!({"location_name": "Jakarta", "location_code": 3}),
            json!({"location_name": "Berlin,Germany", "location_code": 4}),
        ];

        let found = matching(&rows, List::Locations, "JAKARTA");

        assert_eq!(
            names(&found),
            [
                "Jakarta",
                "Jakarta,Jakarta,Indonesia",
                "South Jakarta,Jakarta,Indonesia"
            ]
        );
        assert!(matching(&rows, List::Locations, "paris").is_empty());
    }

    #[test]
    fn a_code_finds_its_entry() {
        let rows = vec![
            json!({"language_name": "English", "language_code": "en"}),
            json!({"language_name": "Bengali", "language_code": "bn"}),
        ];

        let found = matching(&rows, List::Languages, "EN");

        assert_eq!(found[0]["language_name"], "English");
        let germany = [json!({"location_name": "Germany", "location_code": 2276})];
        let found = matching(&germany, List::Locations, "2276");
        assert_eq!(found.len(), 1);
    }
}

//! `dfs locations` and `dfs languages`: a reference list is fetched once, cached for 30
//! days and searched offline.

mod support;

use std::path::Path;

use serde_json::{Value, json};
use support::{Dfs, block_on, ok, requests};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer};

const LOCATIONS_PATH: &str = "/v3/serp/google/locations";
const LANGUAGES_PATH: &str = "/v3/serp/google/languages";

/// A response whose one task's result is `entries`.
fn list(entries: Value) -> Value {
    json!({
        "status_code": 20000,
        "status_message": "Ok.",
        "tasks": [{
            "id": "list",
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0,
            "result": entries,
        }],
    })
}

fn locations() -> Value {
    list(json!([
        {
            "location_code": 2360,
            "location_name": "Indonesia",
            "location_code_parent": null,
            "country_iso_code": "ID",
            "location_type": "Country",
        },
        {
            "location_code": 1007700,
            "location_name": "Jakarta,Jakarta,Indonesia",
            "location_code_parent": 20981,
            "country_iso_code": "ID",
            "location_type": "City",
        },
        {
            "location_code": 9070363,
            "location_name": "South Jakarta,Jakarta,Indonesia",
            "location_code_parent": 20981,
            "country_iso_code": "ID",
            "location_type": "City",
        },
        {
            "location_code": 2840,
            "location_name": "United States",
            "location_code_parent": null,
            "country_iso_code": "US",
            "location_type": "Country",
        },
    ]))
}

fn languages() -> Value {
    list(json!([
        {"language_name": "English", "language_code": "en"},
        {"language_name": "German", "language_code": "de"},
        {"language_name": "Indonesian", "language_code": "id"},
    ]))
}

/// A server holding Google's locations and languages.
fn server() -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(LOCATIONS_PATH))
            .respond_with(ok(locations()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(LANGUAGES_PATH))
            .respond_with(ok(languages()))
            .mount(&server)
            .await;
        server
    })
}

/// The files under `dir`, at any depth.
fn files_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                files_in(&path)
            } else {
                vec![path.display().to_string()]
            }
        })
        .collect()
}

/// The one cached list file.
fn cached_list(dfs: &Dfs) -> String {
    let files = files_in(&dfs.cache_dir());
    assert_eq!(files.len(), 1, "{files:?}");
    files[0].clone()
}

#[test]
fn the_first_lookup_fetches_the_list_once_and_later_ones_send_nothing() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);

    let first = dfs.run(&["locations", "jakarta"]);

    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(
        first.json(),
        json!([
            {
                "location_name": "Jakarta,Jakarta,Indonesia",
                "location_code": 1007700,
                "country_iso_code": "ID",
                "location_type": "City",
            },
            {
                "location_name": "South Jakarta,Jakarta,Indonesia",
                "location_code": 9070363,
                "country_iso_code": "ID",
                "location_type": "City",
            },
        ])
    );
    assert_eq!(requests(&server).len(), 1);
    assert!(cached_list(&dfs).ends_with("serp__google__locations.json"));

    let second = dfs.run(&["locations", "Indonesia"]);

    assert_eq!(second.code, 0, "{}", second.stderr);
    assert_eq!(second.json()[0]["location_code"], 2360);
    assert_eq!(
        requests(&server).len(),
        1,
        "the second lookup sends nothing"
    );
}

#[test]
fn a_cached_list_is_searched_offline_and_no_list_offline_exits_8() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);
    dfs.run_ok(&["locations", "jakarta"]);
    let dfs = dfs.offline();

    let cached = dfs.run(&["locations", "united"]);

    assert_eq!(cached.code, 0, "{}", cached.stderr);
    assert_eq!(cached.json()[0]["location_code"], 2840);

    let uncached = dfs.run(&["languages", "english"]);

    assert_eq!(uncached.code, 8, "{}", uncached.stderr);
    assert_eq!(uncached.last_error()["kind"], "network");
}

#[test]
fn a_list_older_than_30_days_is_fetched_again_and_refresh_fetches_at_once() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);
    dfs.run_ok(&["locations", "jakarta"]);

    // The list was fetched 31 days ago.
    let file = cached_list(&dfs);
    let mut list: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let fetched_at = list["fetched_at"].as_u64().unwrap();
    list["fetched_at"] = (fetched_at - 31 * 86_400).into();
    std::fs::write(&file, list.to_string()).unwrap();

    dfs.run_ok(&["locations", "jakarta"]);
    assert_eq!(requests(&server).len(), 2, "a stale list is fetched again");
    dfs.run_ok(&["locations", "jakarta"]);
    assert_eq!(requests(&server).len(), 2, "and then is fresh");

    dfs.run_ok(&["locations", "jakarta", "--refresh"]);
    assert_eq!(requests(&server).len(), 3, "--refresh fetches at once");
}

#[test]
fn a_stale_list_that_cannot_be_fetched_again_is_used_with_a_warning() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);
    dfs.run_ok(&["locations", "jakarta"]);
    let file = cached_list(&dfs);
    let mut list: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    list["fetched_at"] = 0.into();
    std::fs::write(&file, list.to_string()).unwrap();
    let dfs = dfs.offline();

    let ran = dfs.run(&["locations", "jakarta"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json().as_array().unwrap().len(), 2);
    assert!(ran.stderr.contains("older than 30 days"), "{}", ran.stderr);
}

#[test]
fn a_language_is_found_by_name_with_its_code() {
    let server = server();

    let ran = Dfs::signed_in_at(&server).run(&["languages", "english"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.json(),
        json!([{"language_name": "English", "language_code": "en"}])
    );
}

#[test]
fn matching_ignores_case_takes_part_of_a_name_and_no_match_is_an_empty_list() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);

    let partial = dfs.run_ok(&["locations", "JAKAR"]);
    assert_eq!(partial.json().as_array().unwrap().len(), 2);

    let none = dfs.run(&["locations", "atlantis"]);
    assert_eq!(none.code, 0, "{}", none.stderr);
    assert_eq!(none.json(), json!([]));
}

#[test]
fn each_engine_has_its_own_list() {
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v3/serp/bing/languages"))
            .respond_with(ok(list(
                json!([{"language_name": "English", "language_code": "en"}]),
            )))
            .mount(&server)
            .await;
        server
    });

    let ran = Dfs::signed_in_at(&server).run(&["languages", "english", "--engine", "bing"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(requests(&server)[0].url.path(), "/v3/serp/bing/languages");
}

#[test]
fn a_paid_call_is_never_cached() {
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ok(list(json!([{"items": [{"rank_absolute": 1}]}]))))
            .mount(&server)
            .await;
        server
    });
    let dfs = Dfs::signed_in_at(&server);

    dfs.run_ok(&["api", "serp/google/organic/live/advanced", "keyword=rust"]);

    assert!(files_in(&dfs.cache_dir()).is_empty());
}

#[test]
fn a_person_gets_a_table() {
    let server = server();

    let ran = Dfs::signed_in_at(&server)
        .on_terminal()
        .run(&["languages", "english"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert!(lines[0].contains("language_name"), "{}", ran.stdout);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("English") && line.contains("en"))
    );
}

//! Locations and languages of polished commands: by name or code, resolved through the
//! cached reference lists, and taken from the profile's defaults when the flags are absent.

mod support;

use serde_json::{Value, json};
use support::{Dfs, block_on, ok, requests};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer};

const ORGANIC_PATH: &str = "/v3/serp/google/organic/live/advanced";

/// A response whose one task's result is `result`.
fn answer(result: Value) -> Value {
    json!({
        "status_code": 20000,
        "status_message": "Ok.",
        "tasks": [{
            "id": "task",
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0,
            "result": result,
        }],
    })
}

/// A server with Google's locations and languages, and an organic search with no items.
fn server() -> MockServer {
    let locations = json!([
        {"location_code": 2840, "location_name": "United States", "location_type": "Country"},
        {
            "location_code": 1023191,
            "location_name": "New York,New York,United States",
            "location_type": "City",
        },
        {
            "location_code": 1016367,
            "location_name": "Springfield,Illinois,United States",
            "location_type": "City",
        },
        {
            "location_code": 1016500,
            "location_name": "Springfield,Missouri,United States",
            "location_type": "City",
        },
        {"location_code": 2826, "location_name": "United Kingdom", "location_type": "Country"},
    ]);
    let languages = json!([
        {"language_name": "English", "language_code": "en"},
        {"language_name": "German", "language_code": "de"},
    ]);
    block_on(async {
        let server = MockServer::start().await;
        for (list, entries) in [("locations", locations), ("languages", languages)] {
            Mock::given(method("GET"))
                .and(path(format!("/v3/serp/google/{list}")))
                .respond_with(ok(answer(entries)))
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path(ORGANIC_PATH))
            .respond_with(ok(answer(json!([{"keyword": "x", "items": []}]))))
            .mount(&server)
            .await;
        server
    })
}

/// The body of the one organic search the server received.
fn searched(server: &MockServer) -> Value {
    let searches: Vec<_> = requests(server)
        .into_iter()
        .filter(|request| request.url.path() == ORGANIC_PATH)
        .collect();
    assert_eq!(searches.len(), 1, "one search");
    serde_json::from_slice(&searches[0].body).unwrap()
}

#[test]
fn names_are_sent_as_the_codes_of_the_reference_lists() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);

    let ran = dfs.run(&[
        "serp",
        "organic",
        "x",
        "--location",
        "United States",
        "--language",
        "English",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        searched(&server),
        json!([{"keyword": "x", "location_code": 2840, "language_code": "en"}])
    );

    // The lists are cached: a second search by name looks nothing up again.
    let again = dfs.run(&[
        "serp",
        "organic",
        "x",
        "--location",
        "united states",
        "--language",
        "english",
    ]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    let lookups = requests(&server)
        .iter()
        .filter(|request| request.method.as_str() == "GET")
        .count();
    assert_eq!(lookups, 2, "each list once");
}

#[test]
fn a_dry_run_resolves_names_too() {
    let server = server();

    let ran = Dfs::signed_in_at(&server).run(&[
        "serp",
        "organic",
        "x",
        "--location",
        "United Kingdom",
        "--language",
        "German",
        "--dry-run",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.json()["body"],
        json!([{"keyword": "x", "location_code": 2826, "language_code": "de"}])
    );
    assert!(
        requests(&server)
            .iter()
            .all(|request| request.url.path() != ORGANIC_PATH)
    );
}

#[test]
fn a_name_several_locations_hold_exits_2_listing_them_with_their_codes() {
    let server = server();

    let ran = Dfs::signed_in_at(&server).run(&[
        "serp",
        "organic",
        "x",
        "--location",
        "Springfield",
        "--language",
        "en",
    ]);

    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let error = ran.error();
    assert_eq!(error["kind"], "usage");
    let hint = error["hint"].as_str().unwrap();
    assert!(
        hint.contains("Springfield,Illinois,United States  1016367"),
        "{hint}"
    );
    assert!(
        hint.contains("Springfield,Missouri,United States  1016500"),
        "{hint}"
    );
    assert!(
        requests(&server)
            .iter()
            .all(|request| request.url.path() != ORGANIC_PATH)
    );
}

#[test]
fn an_unknown_name_exits_2_and_points_at_the_lookup() {
    let server = server();

    let ran = Dfs::signed_in_at(&server).run(&[
        "serp",
        "organic",
        "x",
        "--location",
        "2840",
        "--language",
        "Klingon",
    ]);

    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let error = ran.error();
    assert!(
        error["message"].as_str().unwrap().contains("Klingon"),
        "{error}"
    );
    assert!(
        error["hint"].as_str().unwrap().contains("dfs languages"),
        "{error}"
    );
}

#[test]
fn the_profiles_defaults_fill_absent_flags_and_flags_override_them() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);
    dfs.run_ok(&["config", "set", "default-location", "United States"]);
    dfs.run_ok(&["config", "set", "default-language", "English"]);

    let ran = dfs.run(&["serp", "organic", "x"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        searched(&server),
        json!([{"keyword": "x", "location_code": 2840, "language_code": "en"}])
    );

    let planned = dfs.run_ok(&["serp", "organic", "x", "--location", "2826", "--dry-run"]);
    assert_eq!(
        planned.json()["body"],
        json!([{"keyword": "x", "location_code": 2826, "language_code": "en"}])
    );
}

#[test]
fn without_a_flag_or_a_default_it_exits_2_naming_the_flag_and_sends_nothing() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);

    let ran = dfs.run(&["serp", "organic", "x"]);
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let error = ran.error();
    assert!(
        error["message"].as_str().unwrap().contains("--location"),
        "{error}"
    );
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains("dfs config set default-location"),
        "{error}"
    );

    let ran = dfs.run(&["serp", "organic", "x", "--location", "United States"]);
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(
        ran.error()["message"]
            .as_str()
            .unwrap()
            .contains("--language"),
        "{}",
        ran.stderr
    );

    assert!(requests(&server).is_empty(), "nothing looked up or sent");
}

#[test]
fn one_profiles_defaults_are_not_used_by_another() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);
    dfs.run_ok(&[
        "--profile",
        "work",
        "config",
        "set",
        "default-location",
        "2840",
    ]);
    dfs.run_ok(&[
        "--profile",
        "work",
        "config",
        "set",
        "default-language",
        "en",
    ]);

    let work = dfs.run_ok(&["--profile", "work", "serp", "organic", "x", "--dry-run"]);
    assert_eq!(
        work.json()["body"],
        json!([{"keyword": "x", "location_code": 2840, "language_code": "en"}])
    );

    let other = dfs.run(&["serp", "organic", "x", "--dry-run"]);
    assert_eq!(other.code, 2, "{}", other.stderr);
    let message = other.error()["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("--location") && message.contains("`default`"),
        "{message}"
    );
}

//! `dfs search`: finding endpoints in the built-in catalogue, with no network and no
//! credentials.

mod support;

use serde_json::Value;
use support::Dfs;

/// The results for these arguments, with nothing configured.
fn found(arguments: &[&str]) -> Vec<Value> {
    let dfs = Dfs::new();
    let mut all = vec!["search"];
    all.extend_from_slice(arguments);
    let ran = dfs.run_ok(&all);
    assert!(!dfs.config_path().exists());
    ran.json()
        .as_array()
        .expect("the results are a JSON array")
        .clone()
}

/// The endpoint path of each search result, in order.
fn paths(results: &[Value]) -> Vec<&str> {
    results
        .iter()
        .map(|result| result["path"].as_str().unwrap())
        .collect()
}

#[test]
fn keyword_difficulty_finds_the_labs_bulk_keyword_difficulty_endpoint_in_the_first_five() {
    let results = found(&["keyword difficulty"]);

    let first_five = &paths(&results)[..5];
    assert!(
        first_five.contains(&"dataforseo_labs/google/bulk_keyword_difficulty/live"),
        "{first_five:?}"
    );
}

#[test]
fn backlinks_anchors_ranks_the_anchors_endpoint_first_or_second() {
    let results = found(&["backlinks", "anchors"]);

    let first_two = &paths(&results)[..2];
    assert!(
        first_two.contains(&"backlinks/anchors/live"),
        "{first_two:?}"
    );
}

#[test]
fn a_phrase_that_matches_nothing_prints_an_empty_list_and_exits_0() {
    let ran = Dfs::new().run(&["search", "zzzqqq"]);

    assert_eq!(ran.code, 0);
    assert_eq!(ran.stdout, "[]\n");
    assert_eq!(ran.stderr, "");
    assert!(found(&["!!!"]).is_empty());
}

#[test]
fn each_result_has_a_path_family_kind_and_one_line_description() {
    let results = found(&["serp", "google", "organic"]);

    assert!(!results.is_empty());
    for result in &results {
        let object = result.as_object().unwrap();
        let keys: &[&str] = if result["kind"] == "command" {
            &["command", "path", "family", "kind", "description"]
        } else {
            &["path", "family", "kind", "description"]
        };
        assert_eq!(object.keys().collect::<Vec<_>>(), keys);
        assert_eq!(result["family"], "serp");
        let description = result["description"].as_str().unwrap();
        assert!(!description.is_empty() && !description.contains('\n'));
        assert!(description.chars().count() <= 160, "{description}");
    }
}

#[test]
fn ten_results_by_default_and_the_limit_flag_changes_the_number() {
    assert_eq!(found(&["serp"]).len(), 10);
    assert_eq!(found(&["serp", "--limit", "3"]).len(), 3);
    assert_eq!(found(&["--limit", "25", "serp"]).len(), 25);

    let ran = Dfs::new().run(&["search", "serp", "--limit", "0"]);
    assert_eq!(ran.code, 2);
    assert_eq!(ran.error()["kind"], "usage");
}

#[test]
fn the_same_path_words_rank_the_live_endpoint_before_the_queued_ones() {
    let results = found(&["google", "organic", "serp"]);

    let endpoints: Vec<&Value> = results
        .iter()
        .filter(|result| result["kind"] != "command")
        .collect();
    assert_eq!(endpoints[0]["kind"], "live", "{:?}", paths(&results));
}

#[test]
fn a_polished_command_is_listed_beside_the_endpoints_and_first_among_equals() {
    let results = found(&["organic"]);

    assert_eq!(
        results[0]["command"],
        "dfs serp organic",
        "{:?}",
        paths(&results)
    );
    assert_eq!(results[0]["kind"], "command");
    assert_eq!(results[0]["path"], "serp/google/organic/live/advanced");
    assert!(results[1..].iter().any(|result| result["kind"] == "live"));

    let ran = Dfs::new().on_terminal().run(&["search", "organic"]);
    assert!(
        ran.stdout
            .starts_with("dfs serp organic  (command, calls serp/google/organic/"),
        "{}",
        ran.stdout
    );
}

#[test]
fn a_phrase_is_required() {
    let ran = Dfs::new().run(&["search"]);

    assert_eq!(ran.code, 2);
    assert_eq!(ran.error()["kind"], "usage");
}

#[test]
fn on_a_terminal_search_prints_a_readable_list() {
    let dfs = Dfs::new().on_terminal();

    let ran = dfs.run(&["search", "backlinks anchors", "--limit", "2"]);
    let none = dfs.run(&["search", "zzzqqq"]);

    assert_eq!(ran.code, 0);
    assert!(serde_json::from_str::<Value>(&ran.stdout).is_err());
    assert!(
        ran.stdout
            .starts_with("backlinks/anchors/live  (live)\n    "),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.stdout.lines().count(), 4);
    assert_eq!((none.code, none.stdout.as_str()), (0, ""));
    assert!(
        none.stderr.contains("No endpoint matches"),
        "{}",
        none.stderr
    );
}

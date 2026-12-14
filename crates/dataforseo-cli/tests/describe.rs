//! `dfs describe`: one endpoint from the built-in catalogue, with no network and no
//! credentials.

mod support;

use serde_json::Value;
use support::Dfs;

const LIVE: &str = "serp/google/organic/live/advanced";

/// Describes `path` with nothing configured: no credentials, no server, no config file.
fn described(path: &str) -> Value {
    let dfs = Dfs::new();
    let ran = dfs.run(&["describe", path]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stderr, "");
    assert!(!dfs.config_path().exists());
    ran.json()
}

fn parameter<'a>(endpoint: &'a Value, name: &str) -> &'a Value {
    endpoint["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|parameter| parameter["name"] == name)
        .unwrap_or_else(|| panic!("{name} is not a parameter of {}", endpoint["path"]))
}

#[test]
fn describe_prints_an_endpoints_method_family_kind_and_parameters_as_json() {
    let endpoint = described(LIVE);

    assert_eq!(endpoint["path"], LIVE);
    assert_eq!(endpoint["method"], "POST");
    assert_eq!(endpoint["family"], "serp");
    assert_eq!(endpoint["family_name"], "SERP");
    assert_eq!(endpoint["kind"], "live");
    assert!(endpoint["description"].as_str().unwrap().contains("SERP"));
    for (name, value_type) in [
        ("keyword", "string"),
        ("location_code", "integer"),
        ("language_code", "string"),
    ] {
        let parameter = parameter(&endpoint, name);
        assert_eq!(parameter["type"], value_type, "{name}");
        let description = parameter["description"].as_str().unwrap();
        assert!(!description.is_empty(), "{name}");
    }
}

#[test]
fn descriptions_are_plain_text() {
    let endpoint = described(LIVE);

    for parameter in endpoint["parameters"].as_array().unwrap() {
        let description = parameter["description"].as_str().unwrap_or_default();
        for tag in ["<p", "</", "<br", "<code", "<a ", "<strong"] {
            assert!(
                !description.contains(tag),
                "{} has HTML: {description}",
                parameter["name"]
            );
        }
    }
}

#[test]
fn describe_does_not_claim_to_know_which_parameters_are_required() {
    let endpoint = described(LIVE);

    assert!(endpoint.get("required").is_none());
    for parameter in endpoint["parameters"].as_array().unwrap() {
        assert!(parameter.get("required").is_none(), "{parameter}");
    }
}

#[test]
fn a_live_endpoint_says_that_limit_and_depth_default_to_10_without_full() {
    let endpoint = described("dataforseo_labs/google/ranked_keywords/live");

    assert_eq!(endpoint["trimmed"], true);
    let note = endpoint["note"].as_str().unwrap();
    for needed in ["limit", "depth", "10", "--full", ".ai"] {
        assert!(note.contains(needed), "{needed} is not in {note}");
    }
}

#[test]
fn an_endpoint_without_a_trimmed_response_has_no_note() {
    for path in [
        "serp/google/organic/task_post",
        "serp/google/organic/tasks_ready",
        "serp/google/locations",
        "appendix/user_data",
    ] {
        let endpoint = described(path);

        assert_eq!(endpoint["trimmed"], false, "{path}");
        assert!(endpoint.get("note").is_none(), "{path}");
    }
    assert_eq!(described("appendix/user_data")["method"], "GET");
}

#[test]
fn a_concrete_path_and_the_v3_prefix_find_the_endpoint() {
    let endpoint = described("/v3/serp/google/organic/task_get/advanced/0123-abcd");

    assert_eq!(
        endpoint["path"],
        "serp/google/organic/task_get/advanced/{id}"
    );
    assert_eq!(endpoint["kind"], "task_result");
    assert_eq!(endpoint["trimmed"], true);
    assert_eq!(parameter(&endpoint, "id")["in"], "path");
}

#[test]
fn an_unknown_path_exits_2_and_suggests_the_nearest_paths() {
    let ran = Dfs::new().run(&["describe", "serp/google/organik/live"]);
    let error = ran.error();
    let hint = error["hint"].as_str().unwrap();

    assert_eq!(ran.code, 2);
    assert_eq!(ran.stdout, "");
    assert_eq!(error["kind"], "usage");
    assert!(hint.contains(LIVE), "{hint}");
    assert!(hint.contains("dfs search"), "{hint}");
}

#[test]
fn a_path_like_nothing_in_the_catalogue_points_to_search() {
    let ran = Dfs::new().run(&["describe", "qqqqqq"]);
    let hint = ran.error()["hint"].as_str().unwrap().to_owned();

    assert_eq!(ran.code, 2);
    assert!(!hint.contains("Did you mean"), "{hint}");
    assert!(hint.contains("dfs search"), "{hint}");
}

#[test]
fn on_a_terminal_describe_prints_a_readable_layout() {
    let ran = Dfs::new().on_terminal().run(&["describe", LIVE]);
    let text = &ran.stdout;

    assert_eq!(ran.code, 0);
    assert!(serde_json::from_str::<Value>(text).is_err());
    assert!(
        text.starts_with(&format!("{LIVE}\nPOST · SERP · live\n")),
        "{text}"
    );
    assert!(
        text.contains("\n  keyword  (string)\n    keyword\n"),
        "{text}"
    );
    assert!(text.contains("\n  location_code  (integer)\n"), "{text}");
    assert!(text.contains("limit and depth default to 10"), "{text}");
}

#[test]
fn every_endpoint_in_the_catalogue_can_be_described() {
    let catalogue = dataforseo_client::catalogue::Catalogue::embedded();
    let dfs = Dfs::new();

    for endpoint in catalogue.endpoints() {
        let ran = dfs.run(&["describe", endpoint.path()]);
        assert_eq!(ran.code, 0, "{}: {}", endpoint.path(), ran.stderr);
        assert_eq!(ran.json()["path"], endpoint.path());
    }
}

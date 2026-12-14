//! `dfs config`: listing, reading and changing settings.

mod support;

use serde_json::{Value, json};
use support::{Dfs, TWO_PROFILES};

/// A config file with credentials, a setting and a value from a later version.
fn signed_in() -> String {
    format!("future_setting = \"kept\"\n{TWO_PROFILES}")
}

/// What `dfs` prints on stdout, after checking it succeeded.
fn stdout_of(dfs: &Dfs, arguments: &[&str]) -> String {
    dfs.run_ok(arguments).stdout
}

/// The rows of `dfs config list`, by key.
fn listed(dfs: &Dfs, arguments: &[&str]) -> Vec<(String, Value)> {
    dfs.run_ok(arguments)
        .json()
        .as_array()
        .expect("the list is a JSON array")
        .iter()
        .map(|row| (row["key"].as_str().unwrap().to_owned(), row.clone()))
        .collect()
}

#[test]
fn a_value_that_is_set_is_the_value_that_is_read() {
    let dfs = Dfs::new();

    let ran = dfs.run(&["config", "set", "cost-cap", "2.5"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert!(ran.stderr.contains("cost-cap"), "{}", ran.stderr);
    assert_eq!(stdout_of(&dfs, &["config", "get", "cost-cap"]), "2.5\n");
    stdout_of(&dfs, &["config", "set", "wait-limit", "30"]);
    assert_eq!(stdout_of(&dfs, &["config", "get", "wait-limit"]), "30\n");
    stdout_of(&dfs, &["config", "set", "concurrency", "30"]);
    assert_eq!(stdout_of(&dfs, &["config", "get", "concurrency"]), "30\n");
    stdout_of(&dfs, &["config", "set", "default-profile", "work"]);
    assert_eq!(
        stdout_of(&dfs, &["config", "get", "default-profile"]),
        "work\n"
    );
}

#[test]
fn list_shows_every_setting_with_its_default_as_json_when_piped() {
    let dfs = Dfs::new();

    let rows = listed(&dfs, &["config", "list"]);

    assert_eq!(
        rows.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
        [
            "default-location",
            "default-language",
            "cost-cap",
            "wait-limit",
            "concurrency",
            "default-profile",
        ]
    );
    let value = |key: &str| rows.iter().find(|(k, _)| k == key).unwrap().1.clone();
    assert_eq!(
        value("cost-cap"),
        json!({"key": "cost-cap", "is_default": true, "value": 1.0, "profile": null})
    );
    assert_eq!(value("wait-limit")["value"], 100);
    assert_eq!(value("concurrency")["value"], 5);
    assert_eq!(value("default-profile")["value"], "default");
    assert_eq!(
        value("default-location"),
        json!({"key": "default-location", "is_default": true, "value": null, "profile": "default"})
    );
    assert!(!dfs.config_path().exists(), "listing wrote the config file");
}

#[test]
fn list_shows_what_is_set_beside_the_defaults() {
    let dfs = Dfs::new();
    stdout_of(&dfs, &["config", "set", "cost-cap", "2.5"]);

    let rows = listed(&dfs, &["config", "list"]);

    let cost_cap = &rows.iter().find(|(key, _)| key == "cost-cap").unwrap().1;
    assert_eq!(cost_cap["value"], 2.5);
    assert_eq!(cost_cap["is_default"], false);
}

#[test]
fn on_a_terminal_list_is_aligned_lines() {
    let dfs = Dfs::new().on_terminal();
    stdout_of(&dfs, &["config", "set", "wait-limit", "30"]);

    let text = stdout_of(&dfs, &["config", "list"]);

    assert_eq!(
        text,
        "default-location  -        profile default, not set\n\
         default-language  -        profile default, not set\n\
         cost-cap          1.0      default\n\
         wait-limit        30\n\
         concurrency       5        default\n\
         default-profile   default  default\n"
    );
}

#[test]
fn an_unknown_key_or_an_invalid_value_exits_2_and_changes_nothing() {
    let dfs = Dfs::new();
    dfs.write_config(&signed_in());
    let before = std::fs::read(dfs.config_path()).unwrap();

    for arguments in [
        &["config", "set", "colour", "blue"][..],
        &["config", "get", "colour"],
        &["config", "set", "cost-cap", "-1"],
        &["config", "set", "cost-cap", "0"],
        &["config", "set", "cost-cap", "lots"],
        &["config", "set", "cost-cap", "inf"],
        &["config", "set", "concurrency", "31"],
        &["config", "set", "concurrency", "0"],
        &["config", "set", "wait-limit", "-5"],
        &["config", "set", "wait-limit", "1.5"],
        &["config", "set", "default-location", "0"],
        &["config", "set", "default-language", " "],
        &["config", "set", "default-profile", ""],
        &["config", "set", "cost-cap"],
    ] {
        let ran = dfs.run(arguments);

        assert_eq!(ran.code, 2, "dfs {arguments:?}: {}", ran.stderr);
        assert_eq!(ran.error()["kind"], "usage", "{arguments:?}");
        assert_eq!(ran.stdout, "");
    }
    assert_eq!(std::fs::read(dfs.config_path()).unwrap(), before);
}

#[test]
fn an_invalid_value_names_the_setting_and_what_it_takes() {
    let dfs = Dfs::new();

    let ran = dfs.run(&["config", "set", "concurrency", "31"]);
    let message = ran.error()["message"].as_str().unwrap().to_owned();

    assert!(message.contains("concurrency"), "{message}");
    assert!(message.contains("1 to 30"), "{message}");
}

#[test]
fn the_default_location_and_language_belong_to_the_selected_profile() {
    let dfs = Dfs::new();
    dfs.write_config(&signed_in());

    stdout_of(
        &dfs,
        &[
            "--profile",
            "work",
            "config",
            "set",
            "default-location",
            "2840",
        ],
    );
    stdout_of(
        &dfs,
        &[
            "config",
            "set",
            "default-language",
            "en",
            "--profile",
            "work",
        ],
    );

    let config = dfs.config();
    assert_eq!(
        config["profiles"]["work"]["default_location"].as_integer(),
        Some(2840)
    );
    assert_eq!(
        config["profiles"]["work"]["default_language"].as_str(),
        Some("en")
    );
    let default = config["profiles"]["default"].as_table().unwrap();
    assert!(default.get("default_location").is_none());
    assert!(default.get("default_language").is_none());

    assert_eq!(
        stdout_of(
            &dfs,
            &["config", "get", "default-location", "--profile", "work"]
        ),
        "2840\n"
    );
    assert_eq!(stdout_of(&dfs, &["config", "get", "default-location"]), "");
    let work = Dfs::new().var("DATAFORSEO_PROFILE", "work");
    std::fs::copy(dfs.config_path(), work.config_path()).unwrap();
    assert_eq!(
        stdout_of(&work, &["config", "get", "default-language"]),
        "en\n"
    );
}

#[test]
fn a_location_can_be_given_by_name() {
    let dfs = Dfs::new();

    stdout_of(
        &dfs,
        &["config", "set", "default-location", "United States"],
    );

    assert_eq!(
        dfs.config()["profiles"]["default"]["default_location"].as_str(),
        Some("United States")
    );
    assert_eq!(
        stdout_of(&dfs, &["config", "get", "default-location"]),
        "United States\n"
    );
}

#[test]
fn setting_a_value_keeps_the_rest_of_the_file() {
    let dfs = Dfs::new();
    dfs.write_config(&signed_in());

    stdout_of(&dfs, &["config", "set", "cost-cap", "2.5"]);
    stdout_of(&dfs, &["config", "set", "default-location", "2840"]);

    let config = dfs.config();
    assert_eq!(config["cost_cap"].as_float(), Some(2.5));
    assert_eq!(config["future_setting"].as_str(), Some("kept"));
    assert_eq!(
        config["profiles"]["default"]["password"].as_str(),
        Some("default-pw")
    );
    assert_eq!(
        config["profiles"]["work"]["login"].as_str(),
        Some("work@example.com")
    );
    assert_eq!(
        stdout_of(&dfs, &["auth", "status"]),
        "{\"profile\":\"default\",\"login\":\"default@example.com\",\"source\":\"profile\"}\n"
    );
}

#[cfg(unix)]
#[test]
fn setting_a_value_keeps_the_file_private() {
    use std::os::unix::fs::PermissionsExt;

    let dfs = Dfs::new();
    stdout_of(&dfs, &["config", "set", "wait-limit", "30"]);
    let mode = |dfs: &Dfs| {
        std::fs::metadata(dfs.config_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(&dfs), 0o600);

    dfs.write_config(&signed_in());
    stdout_of(&dfs, &["config", "set", "concurrency", "8"]);
    assert_eq!(mode(&dfs), 0o600);
}

#[test]
fn the_configured_default_profile_selects_the_profile() {
    let dfs = Dfs::new();
    dfs.write_config(&signed_in());

    let ran = dfs.run(&["config", "set", "default-profile", "work"]);

    assert_eq!(ran.code, 0);
    assert!(!ran.stderr.contains("warning"), "{}", ran.stderr);
    assert_eq!(
        dfs.run(&["auth", "status"]).json()["login"],
        "work@example.com"
    );
}

#[test]
fn a_default_profile_that_does_not_exist_yet_is_set_with_a_warning() {
    let dfs = Dfs::new();

    let ran = dfs.run(&["config", "set", "default-profile", "later"]);

    assert_eq!(ran.code, 0);
    assert!(ran.stderr.contains("warning: "), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("dfs auth login --profile later"),
        "{}",
        ran.stderr
    );
    assert_eq!(
        stdout_of(&dfs, &["config", "get", "default-profile"]),
        "later\n"
    );
}

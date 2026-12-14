//! `--format`: the same result as JSON, NDJSON, CSV and a table, checked against stored
//! snapshots.

mod support;

use serde_json::{Value, json};
use support::{Dfs, envelope, ok, server_with, user_data};
use wiremock::MockServer;

const LIVE: &str = "serp/google/organic/live/advanced";

/// A trimmed response with two items: text that CSV must quote, a nested object, a null.
fn answer() -> Value {
    json!({
        "id": "12191545-1535-0216-0000-46b7d9f7e8f4",
        "status_code": 20000,
        "status_message": "Ok.",
        "items": [
            {
                "type": "organic",
                "rank_absolute": 1,
                "title": "Rust, the language",
                "url": "https://www.rust-lang.org/",
                "rank_changes": {"previous": 2, "is_new": false},
            },
            {
                "type": "featured_snippet",
                "rank_absolute": 2,
                "title": "Say \"hi\"",
                "url": "https://rust-cli.github.io/book/",
                "rank_changes": null,
            },
        ],
    })
}

/// A trimmed response with no search results.
fn no_results() -> Value {
    json!({"id": "x", "status_code": 40102, "status_message": "No Search Results."})
}

/// Runs `dfs api LIVE keyword=x` with these arguments against a server giving `answer`,
/// and returns stdout, after checking the run succeeded.
fn printed(dfs: Dfs, answer: Value, arguments: &[&str]) -> String {
    let server: MockServer = server_with(ok(answer));
    let mut all = vec!["api", LIVE, "keyword=x"];
    all.extend_from_slice(arguments);
    let ran = dfs.signed_in_by_env().server(&server).run(&all);
    assert_eq!(ran.code, 0, "{all:?}: {}", ran.stderr);
    ran.stdout
}

fn piped(arguments: &[&str]) -> String {
    printed(Dfs::new(), answer(), arguments)
}

// --------------------------------------------------------------- snapshots

const JSON: &str = r#"[{"items":[{"type":"organic","rank_absolute":1,"title":"Rust, the language","url":"https://www.rust-lang.org/","rank_changes":{"previous":2,"is_new":false}},{"type":"featured_snippet","rank_absolute":2,"title":"Say \"hi\"","url":"https://rust-cli.github.io/book/","rank_changes":null}]}]
"#;

const JSON_ON_A_TERMINAL: &str = r#"[
  {
    "items": [
      {
        "type": "organic",
        "rank_absolute": 1,
        "title": "Rust, the language",
        "url": "https://www.rust-lang.org/",
        "rank_changes": {
          "previous": 2,
          "is_new": false
        }
      },
      {
        "type": "featured_snippet",
        "rank_absolute": 2,
        "title": "Say \"hi\"",
        "url": "https://rust-cli.github.io/book/",
        "rank_changes": null
      }
    ]
  }
]
"#;

const NDJSON: &str = r#"{"type":"organic","rank_absolute":1,"title":"Rust, the language","url":"https://www.rust-lang.org/","rank_changes":{"previous":2,"is_new":false}}
{"type":"featured_snippet","rank_absolute":2,"title":"Say \"hi\"","url":"https://rust-cli.github.io/book/","rank_changes":null}
"#;

const CSV: &str = r#"type,rank_absolute,title,url,rank_changes
organic,1,"Rust, the language",https://www.rust-lang.org/,"{""previous"":2,""is_new"":false}"
featured_snippet,2,"Say ""hi""",https://rust-cli.github.io/book/,
"#;

const TABLE: &str = r#"type              rank_absolute  title               url                               rank_changes
organic           1              Rust, the language  https://www.rust-lang.org/        {"previous":2,"is_new":false}
featured_snippet  2              Say "hi"            https://rust-cli.github.io/book/  -
"#;

const CSV_WITH_FIELDS: &str = "url,rank_absolute
https://www.rust-lang.org/,1
https://rust-cli.github.io/book/,2
";

const TABLE_WITH_FIELDS: &str = "url                               rank_absolute
https://www.rust-lang.org/        1
https://rust-cli.github.io/book/  2
";

#[test]
fn json_is_the_default_and_compact_when_piped() {
    assert_eq!(piped(&[]), JSON);
    assert_eq!(piped(&["--format", "json"]), JSON);
}

#[test]
fn json_is_indented_on_a_terminal() {
    assert_eq!(
        printed(Dfs::new().on_terminal(), answer(), &[]),
        JSON_ON_A_TERMINAL
    );
}

#[test]
fn ndjson_prints_one_object_per_line() {
    let text = piped(&["--format", "ndjson"]);

    assert_eq!(text, NDJSON);
    for line in text.lines() {
        assert!(
            serde_json::from_str::<Value>(line).unwrap().is_object(),
            "{line}"
        );
    }
}

#[test]
fn csv_prints_a_header_and_quoted_rows_with_nested_values_as_json() {
    assert_eq!(piped(&["--format", "csv"]), CSV);
}

#[test]
fn table_prints_aligned_columns_under_a_header() {
    assert_eq!(piped(&["--format", "table"]), TABLE);
}

#[test]
fn fields_set_the_columns_and_their_order() {
    assert_eq!(
        piped(&["--format", "csv", "--fields", "url,rank_absolute"]),
        CSV_WITH_FIELDS
    );
    assert_eq!(
        piped(&["--format", "table", "--fields", "url,rank_absolute"]),
        TABLE_WITH_FIELDS
    );
}

#[test]
fn jq_output_is_printed_as_rows() {
    assert_eq!(
        piped(&[
            "--format",
            "csv",
            "--jq",
            ".[0].items | map({url, rank: .rank_absolute})"
        ]),
        "url,rank\nhttps://www.rust-lang.org/,1\nhttps://rust-cli.github.io/book/,2\n"
    );
    assert_eq!(
        piped(&["--format", "csv", "--jq", ".[0].items[].rank_absolute"]),
        "value\n1\n2\n"
    );
}

#[test]
fn zero_rows_print_an_empty_result_in_every_format() {
    let empty = |arguments: &[&str]| printed(Dfs::new(), no_results(), arguments);

    assert_eq!(empty(&[]), "[]\n");
    assert_eq!(empty(&["--format", "ndjson"]), "");
    assert_eq!(
        empty(&["--format", "csv", "--fields", "url,rank_absolute"]),
        "url,rank_absolute\n"
    );
    assert_eq!(
        empty(&["--format", "table", "--fields", "url,rank_absolute"]),
        "url  rank_absolute\n"
    );
    assert_eq!(empty(&["--format", "csv"]), "");
    assert_eq!(empty(&["--format", "table"]), "");
}

#[test]
fn an_unknown_format_exits_2() {
    let ran = Dfs::new().run(&["api", LIVE, "keyword=x", "--format", "xml"]);

    assert_eq!(ran.code, 2);
    assert_eq!(ran.stdout, "");
}

#[test]
fn colour_appears_only_on_a_terminal_that_allows_it() {
    let bold = "\u{1b}[1m";

    let coloured = printed(
        Dfs::new().on_colour_terminal(),
        answer(),
        &["--format", "table"],
    );
    assert!(
        coloured.starts_with(&format!("{bold}type ")),
        "{coloured:?}"
    );
    assert_eq!(coloured.replace(bold, "").replace("\u{1b}[0m", ""), TABLE);

    let no_colour = printed(Dfs::new().on_terminal(), answer(), &["--format", "table"]);
    assert_eq!(no_colour, TABLE);
    assert!(!piped(&["--format", "table"]).contains('\u{1b}'));
}

// ------------------------------------------------------------ other commands

#[test]
fn every_command_takes_the_format() {
    let ran = Dfs::new().run(&[
        "search",
        "keyword",
        "difficulty",
        "--limit",
        "2",
        "--format",
        "csv",
    ]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout.starts_with("path,family,kind,description\n"),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.stdout.lines().count(), 3, "{}", ran.stdout);

    let ran =
        Dfs::new()
            .on_terminal()
            .run(&["describe", "appendix/user_data", "--format", "ndjson"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let described: Value = serde_json::from_str(ran.stdout.trim_end()).unwrap();
    assert_eq!(described["path"], "appendix/user_data");

    let ran = Dfs::new()
        .on_terminal()
        .run(&["config", "list", "--format", "table"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.starts_with("key "), "{}", ran.stdout);

    let server = server_with(ok(envelope(user_data())));
    let ran = Dfs::new()
        .signed_in_by_env()
        .server(&server)
        .on_terminal()
        .run(&["account", "--format", "csv"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout
            .starts_with("login,balance,total_deposited,rate_limits,cost_limits\n"),
        "{}",
        ran.stdout
    );
}

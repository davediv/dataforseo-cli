//! `dfs serp organic`: the first polished command, and the framework every later one
//! shares: compact rows, a table on a terminal, `--full`, `--raw`, required flags checked
//! first, help examples, and its place in `describe` and `search`.

mod support;

use serde_json::{Value, json};
use support::{Dfs, block_on, ok, requests};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer};

const ORGANIC_PATH: &str = "/v3/serp/google/organic/live/advanced";

/// The complete response of a SERP call with an organic result and a box without a URL
/// or a description.
fn serp() -> Value {
    json!({
        "version": "0.1.20250101",
        "status_code": 20000,
        "status_message": "Ok.",
        "cost": 0.002,
        "tasks_count": 1,
        "tasks_error": 0,
        "tasks": [{
            "id": "serp-task",
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.002,
            "data": {"keyword": "rust cli"},
            "result": [{
                "keyword": "rust cli",
                "items_count": 2,
                "items": [
                    {
                        "type": "organic",
                        "rank_group": 1,
                        "rank_absolute": 1,
                        "domain": "www.rust-lang.org",
                        "title": "Command Line Applications in Rust",
                        "url": "https://rust-cli.github.io/book/",
                        "description": "A book on writing CLI apps in Rust.",
                        "breadcrumb": "rust-cli.github.io › book",
                    },
                    {
                        "type": "people_also_ask",
                        "rank_group": 1,
                        "rank_absolute": 2,
                        "title": "People also ask",
                        "items": [],
                    },
                ],
            }],
        }],
    })
}

fn server() -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(ORGANIC_PATH))
            .respond_with(ok(serp()))
            .mount(&server)
            .await;
        server
    })
}

const SEARCH: [&str; 7] = [
    "serp",
    "organic",
    "rust cli",
    "--location",
    "2840",
    "--language",
    "en",
];

/// `dfs serp organic "rust cli" --location 2840 --language en` and `extra`.
fn organic(dfs: &Dfs, extra: &[&str]) -> support::Ran {
    let mut arguments = SEARCH.to_vec();
    arguments.extend_from_slice(extra);
    dfs.run(&arguments)
}

/// The rows of the mock response as the command prints them, in JSON.
const ROWS_JSON: &str = concat!(
    r#"[{"rank":1,"type":"organic","title":"Command Line Applications in Rust","#,
    r#""url":"https://rust-cli.github.io/book/","domain":"www.rust-lang.org","#,
    r#""description":"A book on writing CLI apps in Rust."},"#,
    r#"{"rank":2,"type":"people_also_ask","title":"People also ask","url":null,"#,
    r#""domain":null,"description":null}]"#,
    "\n"
);

#[test]
fn piped_rows_are_json_with_the_six_keys_and_null_where_a_value_is_absent() {
    let server = server();

    let ran = organic(&Dfs::signed_in_at(&server), &[]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, ROWS_JSON);
    let requests = requests(&server);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.path(),
        ORGANIC_PATH,
        "the complete response, never the trimmed one"
    );
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body,
        json!([{"keyword": "rust cli", "location_code": 2840, "language_code": "en"}])
    );
    assert!(ran.stderr.contains("0.002 USD"), "{}", ran.stderr);
}

#[test]
fn a_terminal_gets_a_table_and_format_says_otherwise_anywhere() {
    let server = server();

    let table = organic(&Dfs::signed_in_at(&server).on_terminal(), &[]);
    assert_eq!(table.code, 0, "{}", table.stderr);
    assert_eq!(table.stdout, TABLE);

    let json = organic(
        &Dfs::signed_in_at(&server).on_terminal(),
        &["--format", "json"],
    );
    assert_eq!(
        serde_json::from_str::<Value>(&json.stdout).unwrap(),
        serde_json::from_str::<Value>(ROWS_JSON).unwrap()
    );

    let piped_table = organic(&Dfs::signed_in_at(&server), &["--format", "table"]);
    assert_eq!(piped_table.stdout, TABLE);
}

/// The rows of the mock response as a table: the six columns in order, `-` for null.
const TABLE: &str = concat!(
    "rank  type             title                              url                               domain             description\n",
    "1     organic          Command Line Applications in Rust  https://rust-cli.github.io/book/  www.rust-lang.org  A book on writing CLI apps in Rust.\n",
    "2     people_also_ask  People also ask                    -                                 -                  -\n",
);

#[test]
fn full_prints_the_complete_result_and_raw_the_envelope() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);

    let full = organic(&dfs, &["--full"]);
    assert_eq!(full.code, 0, "{}", full.stderr);
    assert_eq!(full.json(), serp()["tasks"][0]["result"]);

    let raw = organic(&dfs, &["--raw"]);
    assert_eq!(raw.code, 0, "{}", raw.stderr);
    assert_eq!(raw.json(), serp());
}

#[test]
fn fields_jq_and_row_formats_work_on_the_compact_rows() {
    let server = server();
    let dfs = Dfs::signed_in_at(&server);

    let csv = organic(&dfs, &["--fields", "rank,url", "--format", "csv"]);
    assert_eq!(
        csv.stdout,
        "rank,url\n1,https://rust-cli.github.io/book/\n2,\n"
    );

    let jq = organic(&dfs, &["--jq", ".[0].domain"]);
    assert_eq!(jq.stdout, "\"www.rust-lang.org\"\n");
}

#[test]
fn without_a_query_it_exits_2_before_any_request_naming_the_query() {
    let server = server();

    let ran = Dfs::signed_in_at(&server).run(&["serp", "organic", "--location", "2840"]);

    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let error = ran.error();
    assert!(
        error["message"].as_str().unwrap().contains("<QUERY>"),
        "{error}"
    );
    assert!(requests(&server).is_empty());
}

#[test]
fn a_dry_run_prints_the_request_and_sends_nothing() {
    let ran = Dfs::new().run(&[
        "serp",
        "organic",
        "rust cli",
        "--location",
        "London,England,United Kingdom",
        "--language",
        "English",
        "--depth",
        "30",
        "--device",
        "mobile",
        "--dry-run",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let planned = ran.json();
    assert_eq!(planned["path"], ORGANIC_PATH);
    assert_eq!(
        planned["body"],
        json!([{
            "keyword": "rust cli",
            "location_name": "London,England,United Kingdom",
            "language_name": "English",
            "depth": 30,
            "device": "mobile",
        }])
    );
}

#[test]
fn the_help_shows_examples() {
    let ran = Dfs::new().run(&["serp", "organic", "--help"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let examples = ran
        .stdout
        .lines()
        .skip_while(|line| !line.starts_with("Examples:"))
        .filter(|line| line.trim_start().starts_with("dfs serp organic"))
        .count();
    assert!(examples >= 2, "{}", ran.stdout);
}

#[test]
fn describe_lists_the_commands_flags_and_compact_fields() {
    let described = Dfs::new().run_ok(&["describe", "serp", "organic"]).json();

    assert_eq!(described["command"], "serp organic");
    assert_eq!(described["endpoint"], "serp/google/organic/live/advanced");
    let fields: Vec<&str> = described["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        fields,
        ["rank", "type", "title", "url", "domain", "description"]
    );
    let flags: Vec<&str> = described["flags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|flag| flag["name"].as_str().unwrap())
        .collect();
    for flag in [
        "<QUERY>",
        "--location",
        "--language",
        "--depth",
        "--device",
        "--full",
        "--raw",
    ] {
        assert!(flags.contains(&flag), "{flag} is not in {flags:?}");
    }

    let readable = Dfs::new()
        .on_terminal()
        .run_ok(&["describe", "serp", "organic"]);
    assert!(
        readable.stdout.starts_with("dfs serp organic\n"),
        "{}",
        readable.stdout
    );
    assert!(
        readable.stdout.contains("Compact fields:"),
        "{}",
        readable.stdout
    );
    assert!(
        readable.stdout.contains("--location <LOCATION>"),
        "{}",
        readable.stdout
    );
}

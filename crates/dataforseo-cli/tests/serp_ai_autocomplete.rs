//! `dfs serp ai-mode` and `dfs serp autocomplete`: Google's AI Mode answer with the sources
//! it cites, and the suggestions of Google's search box.

mod support;

use serde_json::{Value, json};
use support::{Dfs, block_on, body_of, ok, requests, serp, tasks, with_items};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Where AI Mode and autocomplete are requested.
const AI_MODE_PATH: &str = "/v3/serp/google/ai_mode/live/advanced";
const AUTOCOMPLETE_PATH: &str = "/v3/serp/google/autocomplete/live/advanced";

/// An AI Mode answer citing two sources.
fn ai_mode() -> Value {
    with_items(
        0.004,
        json!([{
            "type": "ai_overview",
            "rank_group": 1,
            "rank_absolute": 1,
            "markdown": "Rust is a systems programming language.\n\nIt is fast and memory-safe.",
            "items": [{"type": "ai_overview_element", "text": "Rust is a systems language."}],
            "references": [
                {
                    "type": "ai_overview_reference",
                    "source": "Wikipedia",
                    "domain": "en.wikipedia.org",
                    "url": "https://en.wikipedia.org/wiki/Rust",
                    "title": "Rust (programming language)",
                    "text": "Rust is a general-purpose language.",
                },
                {
                    "type": "ai_overview_reference",
                    "source": "rust-lang.org",
                    "domain": "www.rust-lang.org",
                    "url": "https://www.rust-lang.org/",
                    "title": "Rust Programming Language",
                },
            ],
        }]),
    )
}

/// Three suggestions.
fn suggestions() -> Value {
    with_items(
        0.004,
        json!([
            {"type": "autocomplete", "rank_group": 1, "rank_absolute": 1, "relevance": 601, "suggestion": "rust"},
            {"type": "autocomplete", "rank_group": 2, "rank_absolute": 2, "relevance": 600, "suggestion": "rust game"},
            {"type": "autocomplete", "rank_group": 3, "rank_absolute": 3, "relevance": 550, "suggestion": "rust language"},
        ]),
    )
}

/// A server answering AI Mode with `ai`, and autocomplete with [`suggestions`].
fn api_with(ai: Value) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(AI_MODE_PATH))
            .respond_with(ok(ai))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(AUTOCOMPLETE_PATH))
            .respond_with(ok(suggestions()))
            .mount(&server)
            .await;
        server
    })
}

/// A server answering AI Mode with [`ai_mode`], and autocomplete with [`suggestions`].
fn api() -> MockServer {
    api_with(ai_mode())
}

/// `dfs serp <command> x --location 2840 --language en` and `extra`.
fn search(dfs: &Dfs, command: &str, extra: &[&str]) -> support::Ran {
    serp(dfs, &[command, "x"], extra)
}

/// [`ai_mode`] as `dfs serp ai-mode` prints it in JSON.
const AI_MODE_JSON: &str = concat!(
    r#"{"answer":"Rust is a systems programming language.\n\nIt is fast and memory-safe.","#,
    r#""sources":[{"position":1,"title":"Rust (programming language)","source":"Wikipedia","#,
    r#""domain":"en.wikipedia.org","url":"https://en.wikipedia.org/wiki/Rust"},"#,
    r#"{"position":2,"title":"Rust Programming Language","source":"rust-lang.org","#,
    r#""domain":"www.rust-lang.org","url":"https://www.rust-lang.org/"}]}"#,
    "\n"
);

/// [`ai_mode`] on a terminal: the answer, then a table of its sources.
const AI_MODE_TERMINAL: &str = concat!(
    "Rust is a systems programming language.\n",
    "\n",
    "It is fast and memory-safe.\n",
    "\n",
    "position  title                        source         domain             url\n",
    "1         Rust (programming language)  Wikipedia      en.wikipedia.org   https://en.wikipedia.org/wiki/Rust\n",
    "2         Rust Programming Language    rust-lang.org  www.rust-lang.org  https://www.rust-lang.org/\n",
);

/// [`suggestions`] as `dfs serp autocomplete` prints them in JSON.
const SUGGESTIONS_JSON: &str = concat!(
    r#"[{"rank":1,"suggestion":"rust"},{"rank":2,"suggestion":"rust game"},"#,
    r#"{"rank":3,"suggestion":"rust language"}]"#,
    "\n"
);

/// [`suggestions`] as a table.
const SUGGESTIONS_TABLE: &str =
    "rank  suggestion\n1     rust\n2     rust game\n3     rust language\n";

#[test]
fn ai_mode_prints_the_answer_with_its_sources_in_one_fixed_key_set() {
    let server = api();

    let ran = search(&Dfs::signed_in_at(&server), "ai-mode", &[]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, AI_MODE_JSON);
    let sent = requests(&server);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url.path(), AI_MODE_PATH);
}

#[test]
fn autocomplete_prints_rank_and_suggestion() {
    let server = api();

    let ran = search(&Dfs::signed_in_at(&server), "autocomplete", &[]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, SUGGESTIONS_JSON);
    let sent = requests(&server);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url.path(), AUTOCOMPLETE_PATH);
}

#[test]
fn a_terminal_gets_the_answer_text_and_tables() {
    let server = api();

    let ai = search(&Dfs::signed_in_at(&server).on_terminal(), "ai-mode", &[]);
    assert_eq!(ai.stdout, AI_MODE_TERMINAL);

    let suggestions = search(
        &Dfs::signed_in_at(&server).on_terminal(),
        "autocomplete",
        &[],
    );
    assert_eq!(suggestions.stdout, SUGGESTIONS_TABLE);
}

#[test]
fn a_response_with_no_answer_is_zero_rows_and_exit_0() {
    for items in [json!([]), Value::Null] {
        let server = api_with(with_items(0.004, items));

        let piped = search(&Dfs::signed_in_at(&server), "ai-mode", &[]);
        assert_eq!(piped.code, 0, "{}", piped.stderr);
        assert_eq!(piped.json(), json!({"answer": null, "sources": []}));

        let terminal = search(&Dfs::signed_in_at(&server).on_terminal(), "ai-mode", &[]);
        assert_eq!(terminal.code, 0, "{}", terminal.stderr);
        assert_eq!(terminal.stdout, "");
    }
}

#[test]
fn full_prints_the_complete_result_of_each() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server);

    let ai = search(&dfs, "ai-mode", &["--full"]);
    assert_eq!(ai.json(), ai_mode()["tasks"][0]["result"]);

    let listed = search(&dfs, "autocomplete", &["--full"]);
    assert_eq!(listed.json(), suggestions()["tasks"][0]["result"]);
}

#[test]
fn jq_reads_the_answer_and_a_row_format_prints_the_sources_with_a_note() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server);

    let answer = search(&dfs, "ai-mode", &["--jq", ".answer"]);
    assert_eq!(
        answer.json(),
        "Rust is a systems programming language.\n\nIt is fast and memory-safe."
    );

    let csv = search(
        &dfs,
        "ai-mode",
        &["--format", "csv", "--fields", "position,url"],
    );
    assert_eq!(
        csv.stdout,
        "position,url\n1,https://en.wikipedia.org/wiki/Rust\n2,https://www.rust-lang.org/\n"
    );
    assert!(
        csv.stderr.contains("answer text is left out"),
        "{}",
        csv.stderr
    );
}

#[test]
fn a_bulk_run_prints_one_answer_per_input() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server).stdin("one\ntwo\n");

    let ran = Dfs::run(
        &dfs,
        &[
            "serp",
            "ai-mode",
            "--input",
            "-",
            "--live",
            "--location",
            "2840",
            "--language",
            "en",
        ],
    );

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let mut lines: Vec<Value> = ran
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    lines.sort_by_key(|line| line["input"].as_str().unwrap_or_default().to_owned());
    assert_eq!(lines.len(), 2);
    for (line, input) in lines.iter().zip(["one", "two"]) {
        let keys: Vec<&String> = line.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["input", "answer", "sources"]);
        assert_eq!(line["input"], input);
        assert_eq!(line["sources"].as_array().map(Vec::len), Some(2));
    }
}

#[test]
fn each_help_shows_examples_and_describe_and_search_know_both() {
    for (command, field) in [("ai-mode", "position"), ("autocomplete", "suggestion")] {
        let help = Dfs::new().run(&["serp", command, "--help"]);
        let examples = help
            .stdout
            .lines()
            .skip_while(|line| !line.starts_with("Examples:"))
            .filter(|line| {
                line.trim_start()
                    .starts_with(&format!("dfs serp {command}"))
            })
            .count();
        assert!(examples >= 2, "{}", help.stdout);

        let described = Dfs::new().run_ok(&["describe", "serp", command]).json();
        assert_eq!(described["command"], format!("serp {command}"));
        let fields: Vec<&str> = described["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field["name"].as_str().unwrap())
            .collect();
        assert!(fields.contains(&field), "{fields:?}");

        let phrase = command.replace('-', " ");
        let found = Dfs::new().run_ok(&["search", &phrase]).json();
        assert!(
            found
                .as_array()
                .unwrap()
                .iter()
                .any(|result| result["command"] == format!("dfs serp {command}")),
            "{found}"
        );
    }
}

#[test]
fn the_geo_rule_holds_for_both() {
    for command in ["ai-mode", "autocomplete"] {
        let server = api();
        let missing = Dfs::signed_in_at(&server).run(&["serp", command, "x"]);
        assert_eq!(missing.code, 2, "{}", missing.stderr);
        assert!(requests(&server).is_empty());
    }
}

/// Answers AI Mode with [`ai_mode`], and rejects a query that starts with `bad`.
struct RejectsBad;

impl Respond for RejectsBad {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let keyword = body_of(request)[0]["keyword"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if keyword.starts_with("bad") {
            ok(tasks(&[(
                40501,
                "Invalid Field: 'keyword'.",
                0.0,
                Value::Null,
            )]))
        } else {
            ok(ai_mode())
        }
    }
}

#[test]
fn a_bulk_run_prints_no_answer_for_an_input_that_failed() {
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(AI_MODE_PATH))
            .respond_with(RejectsBad)
            .mount(&server)
            .await;
        server
    });
    let dfs = Dfs::signed_in_at(&server).stdin("good\nbad one\n");

    let ran = serp(&dfs, &["ai-mode", "--input", "-", "--live"], &[]);

    assert_eq!(ran.code, 5, "{}", ran.stderr);
    let lines: Vec<Value> = ran
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{}", ran.stdout);
    assert_eq!(lines[0]["input"], "good");
    assert!(ran.stderr.contains("40501"), "{}", ran.stderr);
}

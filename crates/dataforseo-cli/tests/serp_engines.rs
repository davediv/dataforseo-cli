//! `dfs serp organic --engine`: the same compact rows from Bing and Yahoo, names looked up
//! in each engine's own lists, and bulk input and the queue on each.

mod support;

use serde_json::{Value, json};
use support::{Dfs, block_on, ok, requests};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The keys of a compact organic row, in order.
const KEYS: [&str; 6] = ["rank", "type", "title", "url", "domain", "description"];

/// A complete response with one task holding `result`.
fn envelope(id: &str, result: Value) -> Value {
    json!({
        "status_code": 20000,
        "status_message": "Ok.",
        "tasks": [{
            "id": id,
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.002,
            "result": result,
        }],
    })
}

/// One organic result of `engine`.
fn result(engine: &str) -> Value {
    json!([{
        "keyword": "x",
        "se_domain": format!("{engine}.com"),
        "items": [{
            "type": "organic",
            "rank_group": 1,
            "rank_absolute": 1,
            "title": format!("From {engine}"),
            "url": format!("https://{engine}.example/"),
            "domain": format!("{engine}.example"),
            "description": "A result.",
        }],
    }])
}

/// Answers each task post with one task per task posted.
struct Posts;

impl Respond for Posts {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).expect("JSON");
        let tasks: Vec<Value> = body
            .as_array()
            .expect("a list")
            .iter()
            .map(|task| {
                json!({
                    "id": format!("task-{}", task["keyword"].as_str().unwrap_or_default()),
                    "status_code": 20100,
                    "status_message": "Task Created.",
                    "cost": 0.0006,
                    "data": task,
                    "result": null,
                })
            })
            .collect();
        ok(json!({"status_code": 20000, "status_message": "Ok.", "tasks": tasks}))
    }
}

/// A server with each engine's organic endpoints and its own location and language lists.
fn api() -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        for engine in ["google", "bing", "yahoo"] {
            Mock::given(method("POST"))
                .and(path(format!("/v3/serp/{engine}/organic/live/advanced")))
                .respond_with(ok(envelope("live", result(engine))))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path(format!("/v3/serp/{engine}/organic/task_post")))
                .respond_with(Posts)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path_regex(format!(
                    "^/v3/serp/{engine}/organic/task_get/advanced/"
                )))
                .respond_with(ok(envelope("task", result(engine))))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/v3/serp/{engine}/locations")))
                .respond_with(ok(envelope(
                    "list",
                    json!([{"location_code": 2840, "location_name": "United States"}]),
                )))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/v3/serp/{engine}/languages")))
                .respond_with(ok(envelope(
                    "list",
                    json!([{"language_code": "en", "language_name": "English"}]),
                )))
                .mount(&server)
                .await;
        }
        server
    })
}

/// The paths the server received, in order.
fn paths(server: &MockServer) -> Vec<String> {
    requests(server)
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect()
}

/// `dfs serp organic x` on `engine` with codes, and `extra`.
fn on(dfs: &Dfs, engine: &str, extra: &[&str]) -> support::Ran {
    let mut arguments = vec![
        "serp",
        "organic",
        "--engine",
        engine,
        "--location",
        "2840",
        "--language",
        "en",
    ];
    arguments.extend_from_slice(extra);
    dfs.run(&arguments)
}

#[test]
fn each_engine_has_its_own_endpoint_and_the_same_six_keys() {
    for engine in ["bing", "yahoo"] {
        let server = api();

        let ran = on(&Dfs::signed_in_at(&server), engine, &["x"]);

        assert_eq!(ran.code, 0, "{engine}: {}", ran.stderr);
        assert_eq!(
            paths(&server),
            [format!("/v3/serp/{engine}/organic/live/advanced")]
        );
        let rows = ran.json();
        let keys: Vec<&String> = rows[0].as_object().unwrap().keys().collect();
        assert_eq!(keys, KEYS);
        assert_eq!(rows[0]["url"], format!("https://{engine}.example/"));
    }
}

#[test]
fn google_is_the_default_engine() {
    let server = api();

    let ran = Dfs::signed_in_at(&server).run(&[
        "serp",
        "organic",
        "x",
        "--location",
        "2840",
        "--language",
        "en",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(paths(&server), ["/v3/serp/google/organic/live/advanced"]);
}

#[test]
fn names_are_looked_up_in_the_chosen_engines_own_lists() {
    let server = api();

    let ran = Dfs::signed_in_at(&server).run(&[
        "serp",
        "organic",
        "x",
        "--engine",
        "bing",
        "--location",
        "United States",
        "--language",
        "English",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let mut fetched = paths(&server);
    fetched.sort();
    assert_eq!(
        fetched,
        [
            "/v3/serp/bing/languages",
            "/v3/serp/bing/locations",
            "/v3/serp/bing/organic/live/advanced",
        ]
    );
}

#[test]
fn an_unknown_engine_exits_2_listing_the_three() {
    let ran = Dfs::new().run(&["serp", "organic", "x", "--engine", "altavista"]);

    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let message = ran.error()["message"].as_str().unwrap().to_owned();
    for engine in ["google", "bing", "yahoo"] {
        assert!(message.contains(engine), "{message}");
    }
}

#[test]
fn bulk_input_and_the_queue_work_on_each_engine() {
    for engine in ["bing", "yahoo"] {
        let server = api();
        let dfs = Dfs::signed_in_at(&server).stdin("a\nb\n");

        let bulk = on(&dfs, engine, &["--input", "-"]);

        assert_eq!(bulk.code, 0, "{engine}: {}", bulk.stderr);
        let post = format!("/v3/serp/{engine}/organic/task_post");
        assert_eq!(
            paths(&server).iter().filter(|path| **path == post).count(),
            1
        );
        assert_eq!(bulk.stdout.lines().count(), 2, "{}", bulk.stdout);
        for line in bulk.stdout.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["url"], format!("https://{engine}.example/"));
        }
        assert_eq!(
            dfs.runs()[0].endpoint,
            format!("serp/{engine}/organic/task_post")
        );

        let server = api();
        let queued = on(&Dfs::signed_in_at(&server), engine, &["x", "--queue"]);
        assert_eq!(queued.code, 0, "{engine}: {}", queued.stderr);
        let fetched = paths(&server);
        assert_eq!(fetched[0], post);
        assert!(
            fetched[1].starts_with(&format!("/v3/serp/{engine}/organic/task_get/advanced/")),
            "{fetched:?}"
        );
        assert_eq!(queued.json()[0]["domain"], format!("{engine}.example"));
    }
}

#[test]
fn a_dry_run_shows_the_engines_path() {
    let ran = on(&Dfs::new(), "bing", &["test", "--dry-run"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json()["path"], "/v3/serp/bing/organic/live/advanced");
}

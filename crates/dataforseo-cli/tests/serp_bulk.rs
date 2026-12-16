//! Bulk input on a polished command, and how it picks between Live and the queue: shown on
//! `dfs serp organic`, which later polished commands inherit.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dataforseo_cli::ledger::RunStatus;
use serde_json::{Value, json};
use support::{
    Dfs, LIVE_PATH, Posts, TASK_POST_PATH, block_on, body_of, ndjson, ok, requests_at, requests_by,
    serp,
};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The keys of a bulk run's compact row, in order.
const BULK_KEYS: [&str; 7] = [
    "input",
    "rank",
    "type",
    "title",
    "url",
    "domain",
    "description",
];

/// `dfs serp organic` with `extra`, in the United States in English.
fn organic(dfs: &Dfs, extra: &[&str]) -> support::Ran {
    serp(dfs, &["organic"], extra)
}

/// The lines of an input of these queries.
fn lines(queries: &[&str]) -> String {
    queries.iter().map(|query| format!("{query}\n")).collect()
}

/// An input of `count` queries, `q0` on.
fn numbered(count: usize) -> String {
    (0..count).map(|n| format!("q{n}\n")).collect()
}

/// The one item the mock API finds for a query.
fn item(query: &str) -> Value {
    json!({
        "type": "organic",
        "rank_group": 1,
        "rank_absolute": 1,
        "title": format!("About {query}"),
        "url": format!("https://{query}.example/"),
        "domain": format!("{query}.example"),
    })
}

/// A complete response with one task.
fn envelope(task: Value) -> Value {
    json!({"status_code": 20000, "status_message": "Ok.", "tasks": [task]})
}

/// Answers each Live search with one item for its query.
struct Live;

impl Respond for Live {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let query = body_of(request)[0]["keyword"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        ok(envelope(json!({
            "id": format!("live-{query}"),
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.002,
            "result": [{"keyword": query, "items": [item(&query)]}],
        })))
    }
}

/// Answers a task's complete result with one item for its query. A task whose query starts
/// with `slow` stays queued until `released`.
struct Results {
    released: Arc<AtomicBool>,
}

impl Respond for Results {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let id = request.url.path().rsplit('/').next().unwrap_or_default();
        let query = id.splitn(3, '-').nth(2).unwrap_or_default();
        if query.starts_with("slow") && !self.released.load(Ordering::SeqCst) {
            return ok(envelope(json!({
                "id": id,
                "status_code": 40602,
                "status_message": "Task In Queue.",
                "result": null,
            })));
        }
        ok(envelope(json!({
            "id": id,
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0,
            "result": [{"keyword": query, "items": [item(query)]}],
        })))
    }
}

/// A server that answers Live searches, takes task posts at `cost` a task, and has each
/// queued task ready at the first poll, except those `released` holds back.
fn server_with(cost: f64, released: Arc<AtomicBool>) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LIVE_PATH))
            .respond_with(Live)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(TASK_POST_PATH))
            .respond_with(Posts::costing(cost))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("^/v3/serp/google/organic/task_get/advanced/"))
            .respond_with(Results { released })
            .mount(&server)
            .await;
        server
    })
}

/// A server whose task posts cost 0.0006 USD a task, and whose results are all ready.
fn api() -> MockServer {
    server_with(0.0006, Arc::new(AtomicBool::new(true)))
}

#[test]
fn a_single_query_goes_live_and_a_bulk_run_is_queued_100_tasks_to_a_post() {
    let server = api();
    let single = organic(&Dfs::signed_in_at(&server), &["one query"]);
    assert_eq!(single.code, 0, "{}", single.stderr);
    assert_eq!(requests_at(&server, LIVE_PATH).len(), 1);
    assert!(requests_at(&server, TASK_POST_PATH).is_empty());

    let server = api();
    let dfs = Dfs::signed_in_at(&server).stdin(&numbered(250));
    let ran = organic(&dfs, &["--input", "-"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let posts: Vec<usize> = requests_at(&server, TASK_POST_PATH)
        .iter()
        .map(|post| body_of(post).as_array().map_or(0, Vec::len))
        .collect();
    assert_eq!(posts, [100, 100, 50]);
    assert!(
        requests_at(&server, LIVE_PATH).is_empty(),
        "no Live request"
    );
    let polls = requests_by(&server, "GET");
    assert_eq!(polls.len(), 250);
    assert!(
        polls.iter().all(|poll| !poll.url.path().ends_with(".ai")),
        "the complete results are collected"
    );

    let rows = ndjson(&ran.stdout);
    assert_eq!(rows.len(), 250);
    for row in &rows {
        let keys: Vec<&String> = row.as_object().unwrap().keys().collect();
        assert_eq!(keys, BULK_KEYS, "{row}");
        let input = row["input"].as_str().unwrap();
        assert_eq!(row["url"], format!("https://{input}.example/"));
    }
}

#[test]
fn live_sends_a_bulk_run_as_parallel_live_requests() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server).stdin(&lines(&["a", "b", "c"]));

    let ran = organic(&dfs, &["--input", "-", "--live"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(requests_at(&server, LIVE_PATH).len(), 3);
    assert!(requests_at(&server, TASK_POST_PATH).is_empty());
    let mut inputs: Vec<String> = ndjson(&ran.stdout)
        .iter()
        .map(|row| row["input"].as_str().unwrap().to_owned())
        .collect();
    inputs.sort();
    assert_eq!(inputs, ["a", "b", "c"]);
    assert_eq!(dfs.runs()[0].command.as_deref(), Some("serp organic"));
}

#[test]
fn queue_posts_a_single_query_waits_and_prints_its_compact_rows() {
    let server = api();

    let ran = organic(&Dfs::signed_in_at(&server), &["one", "--queue"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(requests_at(&server, LIVE_PATH).is_empty());
    assert_eq!(requests_at(&server, TASK_POST_PATH).len(), 1);
    assert_eq!(
        ran.json(),
        json!([{
            "rank": 1,
            "type": "organic",
            "title": "About one",
            "url": "https://one.example/",
            "domain": "one.example",
            "description": null,
        }])
    );
}

#[test]
fn queued_tasks_have_normal_priority_unless_high_is_asked() {
    let posted = |extra: &[&str]| {
        let server = api();
        let mut arguments = vec!["x"];
        arguments.extend_from_slice(extra);
        let ran = organic(&Dfs::signed_in_at(&server), &arguments);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        let posts = requests_at(&server, TASK_POST_PATH);
        assert_eq!(posts.len(), 1, "{extra:?} queues the task");
        body_of(&posts[0])[0].clone()
    };

    assert!(posted(&["--queue"]).get("priority").is_none(), "normal");
    assert!(
        posted(&["--queue", "--priority", "normal"])
            .get("priority")
            .is_none()
    );
    assert_eq!(posted(&["--priority", "high"])["priority"], 2);

    let conflict = organic(&Dfs::new(), &["x", "--live", "--priority", "high"]);
    assert_eq!(conflict.code, 2, "{}", conflict.stderr);
}

#[test]
fn bulk_rows_carry_their_input_and_csv_prints_them_with_an_input_column() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server).stdin(&lines(&["alpha", "beta", "alpha"]));

    let ran = organic(&dfs, &["--input", "-", "--format", "csv"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let mut lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines.remove(0),
        "input,rank,type,title,url,domain,description"
    );
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            "alpha,1,organic,About alpha,https://alpha.example/,alpha.example,",
            "beta,1,organic,About beta,https://beta.example/,beta.example,",
        ]
    );
    assert!(ran.stderr.contains("repeated line"), "{}", ran.stderr);
}

#[test]
fn at_the_wait_limit_it_exits_6_and_a_resume_prints_the_compact_rows() {
    let released = Arc::new(AtomicBool::new(false));
    let server = server_with(0.0006, Arc::clone(&released));
    let dfs = Dfs::signed_in_at(&server).stdin(&lines(&["quick", "slow"]));

    let ran = organic(&dfs, &["--input", "-", "--wait-limit", "1"]);

    assert_eq!(ran.code, 6, "{}", ran.stderr);
    let run = &dfs.runs()[0];
    assert!(
        ran.stderr.contains(&format!("dfs runs resume {}", run.id)),
        "{}",
        ran.stderr
    );
    let rows = ndjson(&ran.stdout);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["input"], "quick");

    released.store(true, Ordering::SeqCst);
    let resumed = dfs.run(&["runs", "resume", &run.id]);

    assert_eq!(resumed.code, 0, "{}", resumed.stderr);
    let mut rows = ndjson(&resumed.stdout);
    rows.sort_by_key(|row| row["input"].as_str().unwrap_or_default().to_owned());
    assert_eq!(rows.len(), 2);
    for (row, input) in rows.iter().zip(["quick", "slow"]) {
        let keys: Vec<&String> = row.as_object().unwrap().keys().collect();
        assert_eq!(keys, BULK_KEYS, "{row}");
        assert_eq!(row["input"], input);
    }
    assert_eq!(dfs.runs()[0].status, RunStatus::Complete);
}

#[test]
fn the_cost_cap_stops_a_bulk_run_with_exit_7() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server).stdin(&numbered(250));

    let ran = organic(&dfs, &["--input", "-", "--max-cost", "0.1"]);

    assert_eq!(ran.code, 7, "{}", ran.stderr);
    assert_eq!(
        requests_at(&server, TASK_POST_PATH).len(),
        2,
        "200 tasks at 0.06 a post"
    );
    assert_eq!(ndjson(&ran.stdout).len(), 200);
    assert_eq!(dfs.runs()[0].status, RunStatus::StoppedAtCostCap);
}

#[test]
fn a_task_the_api_rejects_is_reported_and_the_run_exits_5() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server).stdin(&lines(&["one", "bad", "two"]));

    let ran = organic(&dfs, &["--input", "-"]);

    assert_eq!(ran.code, 5, "{}", ran.stderr);
    let mut inputs: Vec<String> = ndjson(&ran.stdout)
        .iter()
        .map(|row| row["input"].as_str().unwrap().to_owned())
        .collect();
    inputs.sort();
    assert_eq!(inputs, ["one", "two"]);
    assert!(ran.stderr.contains("40501"), "{}", ran.stderr);
}

#[test]
fn a_bulk_dry_run_plans_a_task_post_and_sends_nothing() {
    let dfs = Dfs::new().stdin(&lines(&["a", "b", "c"]));

    let ran = organic(&dfs, &["--input", "-", "--dry-run"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let planned = ran.json();
    assert_eq!(planned.as_array().map(Vec::len), Some(1), "{planned}");
    assert_eq!(planned[0]["path"], TASK_POST_PATH);
    assert_eq!(
        planned[0]["body"],
        json!([
            {"keyword": "a", "location_code": 2840, "language_code": "en"},
            {"keyword": "b", "location_code": 2840, "language_code": "en"},
            {"keyword": "c", "location_code": 2840, "language_code": "en"},
        ])
    );
    assert!(dfs.runs().is_empty());
}

#[test]
fn the_run_is_recorded_with_its_command() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server).stdin(&lines(&["a", "b"]));

    organic(&dfs, &["--input", "-"]);

    let runs = dfs.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].command.as_deref(), Some("serp organic"));
    assert!(runs[0].bulk);
    let listed = dfs.run_ok(&["runs", "list"]).json();
    assert_eq!(listed[0]["id"], runs[0].id.as_str());
}

#[test]
fn a_query_and_an_input_together_are_a_usage_error() {
    let ran = organic(&Dfs::new().stdin("a\n"), &["x", "--input", "-"]);
    assert_eq!(ran.code, 2, "{}", ran.stderr);

    let empty = organic(&Dfs::new().stdin("\n  \n"), &["--input", "-"]);
    assert_eq!(empty.code, 2, "{}", empty.stderr);
    assert!(
        empty.error()["message"]
            .as_str()
            .unwrap()
            .contains("no input")
    );
}

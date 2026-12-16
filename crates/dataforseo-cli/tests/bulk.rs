//! `dfs api --input`: many tasks from one command, against a mock server.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dataforseo_cli::ledger::{RunStatus, TaskStatus};
use serde_json::{Value, json};
use support::{Dfs, TASK_POST, TASK_POST_PATH, block_on, ok, requests, requests_by};
use tempfile::TempDir;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The Live endpoint the bulk tests call.
const LIVE: &str = "serp/google/organic/live/advanced";

/// The lines of an input of `count` keywords, `kw0` on.
fn keywords(count: usize) -> String {
    (0..count)
        .map(|n| format!("{{\"keyword\":\"kw{n}\"}}\n"))
        .collect()
}

/// The JSON body of a request.
fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("the body is JSON")
}

/// stdout as NDJSON: one JSON object per line.
fn ndjson(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("not JSON: {line}")))
        .collect()
}

/// The keyword of each row's input, in the order of the rows.
fn input_keywords(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            row["input"]["keyword"]
                .as_str()
                .expect("a keyword")
                .to_owned()
        })
        .collect()
}

/// How the mock API ends a task, by its keyword: one starting with `bad` is rejected as
/// invalid, one starting with `gone` fails once queued, one starting with `none` finds no
/// results (`40102`), and any other succeeds.
fn ending_of(keyword: &str) -> (u32, &'static str) {
    if keyword.starts_with("bad") {
        (40501, "Invalid Field: 'keyword'.")
    } else if keyword.starts_with("gone") {
        (40404, "Target page not found.")
    } else if keyword.starts_with("none") {
        (40102, "No Search Results.")
    } else {
        (20000, "Ok.")
    }
}

/// The input lines of these keywords.
fn lines_of(keywords: &[&str]) -> String {
    keywords
        .iter()
        .map(|keyword| format!("{{\"keyword\":\"{keyword}\"}}\n"))
        .collect()
}

/// The JSON lines of stderr that report a failed task: those with an `input`.
fn failed_tasks(stderr: &str) -> Vec<Value> {
    stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line.get("input").is_some())
        .collect()
}

// ------------------------------------------------------------ task posts

/// Answers each task post with one task per task posted, every id new and ending in the
/// task's keyword. A task [`ending_of`] rejects is rejected; any other is created.
struct Posts {
    made: AtomicUsize,
}

impl Respond for Posts {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body = body_of(request);
        let tasks: Vec<Value> = body
            .as_array()
            .expect("a list")
            .iter()
            .map(|task| {
                let n = self.made.fetch_add(1, Ordering::SeqCst);
                let keyword = task["keyword"].as_str().unwrap_or_default();
                let (code, message) = match ending_of(keyword) {
                    rejected @ (40501, _) => rejected,
                    _ => (20100, "Task Created."),
                };
                json!({
                    "id": format!("task-{n}-{keyword}"),
                    "status_code": code,
                    "status_message": message,
                    "cost": if code == 20100 { 0.0006 } else { 0.0 },
                    "data": task,
                    "result": null,
                })
            })
            .collect();
        ok(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "tasks": tasks,
        }))
    }
}

/// Answers a task's trimmed result with one item naming the task, or as [`ending_of`]
/// ends the task its id names.
struct Results;

impl Respond for Results {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let id = request
            .url
            .path()
            .rsplit('/')
            .next()
            .and_then(|last| last.strip_suffix(".ai"))
            .expect("a task id")
            .to_owned();
        let keyword = id.splitn(3, '-').nth(2).unwrap_or_default();
        match ending_of(keyword) {
            (20000, _) => {}
            (code, message) => {
                return ok(json!({"id": id, "status_code": code, "status_message": message}));
            }
        }
        ok(json!({
            "id": id,
            "status_code": 20000,
            "status_message": "Ok.",
            "items": [{"type": "organic", "rank_absolute": 1, "url": format!("https://{id}.example/")}],
        }))
    }
}

/// A server that queues tasks and has each one ready at the first poll.
fn queue_server() -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TASK_POST_PATH))
            .respond_with(Posts {
                made: AtomicUsize::new(0),
            })
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("^/v3/serp/google/organic/task_get/advanced/"))
            .respond_with(Results)
            .mount(&server)
            .await;
        server
    })
}

#[test]
fn tasks_are_posted_100_to_a_request_and_every_result_streams_with_its_input() {
    let server = queue_server();
    let dfs = Dfs::signed_in_at(&server).stdin(&keywords(250));

    let ran = dfs.run(&[
        "api",
        TASK_POST,
        "location_code=2840",
        "language_code=en",
        "--input",
        "-",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let posts: Vec<usize> = requests_by(&server, "POST")
        .iter()
        .map(|post| body_of(post).as_array().expect("a list").len())
        .collect();
    assert_eq!(posts, [100, 100, 50]);
    let rows = ndjson(&ran.stdout);
    assert_eq!(rows.len(), 250);
    let mut keywords = input_keywords(&rows);
    keywords.sort();
    let mut expected: Vec<String> = (0..250).map(|n| format!("kw{n}")).collect();
    expected.sort();
    assert_eq!(keywords, expected, "every input has its row");
    assert_eq!(
        rows[0]["input"]["location_code"], 2840,
        "the parameters of the command line are merged into each task"
    );
    assert_eq!(rows[0]["type"], "organic", "a row is an item of the result");

    let runs = dfs.runs();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert!(run.bulk);
    assert_eq!(run.inputs.len(), 250);
    assert_eq!(run.tasks.len(), 250);
    for (input, task) in run.inputs.iter().zip(&run.tasks) {
        assert_eq!(input["language_code"], "en");
        assert_eq!(task.inputs.len(), 1);
    }
    assert_eq!(run.tasks[249].inputs, [249]);
    assert_eq!(run.inputs[249]["keyword"], "kw249");
    let summary = ran.stderr.lines().last().unwrap_or_default();
    assert!(
        summary.contains("250 of 250 tasks collected") && summary.contains("0.15 USD"),
        "{summary}"
    );
}

#[test]
fn the_input_is_read_from_a_file_and_each_task_is_tagged_with_the_run() {
    let server = queue_server();
    let dir = TempDir::new().expect("a temporary directory");
    let file = dir.path().join("keywords.ndjson");
    std::fs::write(&file, keywords(3)).expect("the input is written");
    let dfs = Dfs::signed_in_at(&server);

    let ran = dfs.run(&[
        "api",
        TASK_POST,
        "location_code=2840",
        "--input",
        file.to_str().expect("a UTF-8 path"),
        "--wait",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ndjson(&ran.stdout).len(), 3);
    let run = &dfs.runs()[0];
    let posted = body_of(&requests_by(&server, "POST")[0]);
    for task in posted.as_array().expect("a list") {
        assert_eq!(task["tag"], run.id.as_str());
    }
}

#[test]
fn a_repeated_task_is_sent_once_with_a_note() {
    let server = queue_server();
    let input =
        "{\"keyword\":\"a\"}\n{\"keyword\":\"b\"}\n{\"keyword\":\"a\"}\n\n{\"keyword\":\"a\"}\n";

    let ran = Dfs::signed_in_at(&server).stdin(input).run(&[
        "api",
        TASK_POST,
        "location_code=2840",
        "--input",
        "-",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let posted = body_of(&requests_by(&server, "POST")[0]);
    assert_eq!(posted.as_array().expect("a list").len(), 2);
    assert!(
        ran.stderr.contains("left out 2 repeated lines"),
        "{}",
        ran.stderr
    );
    assert_eq!(ndjson(&ran.stdout).len(), 2);
}

#[test]
fn a_line_that_is_not_an_object_stops_the_run_before_anything_is_sent() {
    let server = queue_server();
    for input in [
        "{\"keyword\":\"a\"}\n\"b\"\n",
        "{\"keyword\":\"a\"}\nkeyword=b\n",
    ] {
        let ran = Dfs::signed_in_at(&server)
            .stdin(input)
            .run(&["api", TASK_POST, "--input", "-"]);

        assert_eq!(ran.code, 2, "{}", ran.stderr);
        let error = ran.error();
        assert!(
            error["message"].as_str().unwrap().contains("line 2"),
            "{error}"
        );
    }
    assert!(requests(&server).is_empty());
}

#[test]
fn a_field_the_endpoint_does_not_take_is_named_with_its_line() {
    let server = queue_server();

    let ran = Dfs::signed_in_at(&server)
        .stdin("{\"keyword\":\"a\"}\n{\"keywrd\":\"b\"}\n")
        .run(&["api", TASK_POST, "--input", "-"]);

    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let message = ran.error()["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("line 2") && message.contains("keywrd"),
        "{message}"
    );
    assert!(requests(&server).is_empty());
}

#[test]
fn a_dry_run_prints_one_post_per_batch() {
    let ran = Dfs::new().stdin(&keywords(150)).run(&[
        "api",
        TASK_POST,
        "location_code=2840",
        "--input",
        "-",
        "--dry-run",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let planned = ran.json();
    let planned = planned.as_array().expect("a list");
    assert_eq!(planned.len(), 2);
    assert_eq!(planned[0]["method"], "POST");
    assert_eq!(planned[0]["body"].as_array().unwrap().len(), 100);
    assert_eq!(planned[1]["body"].as_array().unwrap().len(), 50);
    assert_eq!(planned[1]["body"][49]["keyword"], "kw149");
}

// ------------------------------------------------------------ Live requests

/// Answers each Live request with one task for its keyword, after the delay `delay_of`
/// gives the keyword, noting when each request arrived.
struct Live {
    arrivals: Arc<Mutex<Vec<Instant>>>,
    delay_of: fn(&str) -> Duration,
}

impl Respond for Live {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.arrivals.lock().unwrap().push(Instant::now());
        let body = body_of(request);
        let keyword = body[0]["keyword"].as_str().expect("a keyword").to_owned();
        let (code, message) = ending_of(&keyword);
        let result = if code == 20000 {
            json!([{"keyword": keyword, "items": [{"type": "organic", "rank_absolute": 1}]}])
        } else {
            Value::Null
        };
        ok(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "tasks": [{
                "id": format!("live-{keyword}"),
                "status_code": code,
                "status_message": message,
                "cost": 0.002,
                "data": body[0],
                "result": result,
            }],
        }))
        .set_delay((self.delay_of)(&keyword))
    }
}

/// A server answering Live requests as [`Live`] does, and the arrival times it notes.
fn live_server(delay_of: fn(&str) -> Duration) -> (MockServer, Arc<Mutex<Vec<Instant>>>) {
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path_regex("^/v3/serp/google/organic/live/advanced"))
            .respond_with(Live {
                arrivals: Arc::clone(&arrivals),
                delay_of,
            })
            .mount(&server)
            .await;
        server
    });
    (server, arrivals)
}

/// Every request is answered after this long.
const ANSWER_TIME: Duration = Duration::from_millis(150);

fn answer_time(_: &str) -> Duration {
    ANSWER_TIME
}

/// The most requests in flight at once: those that arrived within one answer time of each
/// other, since each stays in flight at least that long.
fn most_in_flight(arrivals: &[Instant]) -> usize {
    arrivals
        .iter()
        .map(|&at| {
            arrivals
                .iter()
                .filter(|&&other| other <= at && at.duration_since(other) < ANSWER_TIME)
                .count()
        })
        .max()
        .unwrap_or(0)
}

#[test]
fn live_requests_go_five_at_a_time_by_default() {
    let (server, arrivals) = live_server(answer_time);
    let dfs = Dfs::signed_in_at(&server).stdin(&keywords(20));

    let ran = dfs.run(&["api", LIVE, "location_code=2840", "--input", "-"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ndjson(&ran.stdout).len(), 20);
    assert_eq!(requests(&server).len(), 20, "one request per task");
    assert_eq!(most_in_flight(&arrivals.lock().unwrap()), 5);
    let run = &dfs.runs()[0];
    assert_eq!(run.tasks.len(), 20);
    assert!(run.results.is_empty(), "a Live run has nothing to collect");
    let summary = ran.stderr.lines().last().unwrap_or_default();
    assert!(
        summary.contains("20 of 20 tasks sent") && summary.contains("0.04 USD"),
        "{summary}"
    );
}

#[test]
fn the_concurrency_flag_and_setting_change_how_many_go_at_once() {
    let (server, arrivals) = live_server(answer_time);
    let ran = Dfs::signed_in_at(&server).stdin(&keywords(24)).run(&[
        "api",
        LIVE,
        "--input",
        "-",
        "--concurrency",
        "8",
    ]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(most_in_flight(&arrivals.lock().unwrap()), 8);

    let (server, arrivals) = live_server(answer_time);
    let dfs = Dfs::signed_in_at(&server).stdin(&keywords(6));
    dfs.write_config("concurrency = 2\n");
    let ran = dfs.run(&["api", LIVE, "--input", "-"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(most_in_flight(&arrivals.lock().unwrap()), 2);
}

#[test]
fn a_concurrency_above_30_is_a_usage_error() {
    let ran = Dfs::new().stdin(&keywords(1)).run(&[
        "api",
        LIVE,
        "--input",
        "-",
        "--concurrency",
        "30",
        "--dry-run",
    ]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);

    let (server, _) = live_server(answer_time);
    let ran = Dfs::signed_in_at(&server).stdin(&keywords(1)).run(&[
        "api",
        LIVE,
        "--input",
        "-",
        "--concurrency",
        "31",
    ]);
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(requests(&server).is_empty());
}

/// `slow` takes longest, `quick` least.
fn staggered(keyword: &str) -> Duration {
    Duration::from_millis(match keyword {
        "slow" => 400,
        "middle" => 200,
        _ => 10,
    })
}

#[test]
fn rows_come_in_the_order_the_tasks_complete() {
    let (server, _) = live_server(staggered);

    // The run's first request goes alone (see the cost cap), and the next three at once.
    let ran = Dfs::signed_in_at(&server)
        .stdin(&lines_of(&["first", "slow", "middle", "quick"]))
        .run(&["api", LIVE, "--input", "-"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let rows = ndjson(&ran.stdout);
    assert_eq!(input_keywords(&rows), ["first", "quick", "middle", "slow"]);
    assert_eq!(
        rows[1],
        json!({"input": {"keyword": "quick"}, "type": "organic", "rank_absolute": 1})
    );
}

#[test]
fn fields_and_format_shape_the_rows_of_a_bulk_run() {
    let (server, _) = live_server(answer_time);

    let ran = Dfs::signed_in_at(&server).stdin(&keywords(2)).run(&[
        "api",
        LIVE,
        "--input",
        "-",
        "--fields",
        "input.keyword,rank_absolute",
        "--format",
        "csv",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let mut lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(lines.remove(0), "input.keyword,rank_absolute");
    lines.sort_unstable();
    assert_eq!(lines, ["kw0,1", "kw1,1"]);
}

// ------------------------------------------------------------ partial failure

/// 100 keywords, of which those at 10, 50 and 90 are named `failing`, such as `bad`.
fn hundred_with_three(failing: &str) -> Vec<String> {
    (0..100)
        .map(|n| match n {
            10 | 50 | 90 => format!("{failing}{n}"),
            _ => format!("kw{n}"),
        })
        .collect()
}

fn lines_of_owned(keywords: &[String]) -> String {
    lines_of(&keywords.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Checks a run of 100 tasks of which 3 failed: 97 rows on stdout, one line per failure on
/// stderr with its input, code and message, and exit 5.
fn assert_three_of_100_failed(ran: &support::Ran, failing: &str, code: u32) {
    assert_eq!(ran.code, 5, "{}", ran.stderr);
    let rows = ndjson(&ran.stdout);
    assert_eq!(rows.len(), 97);
    assert!(
        input_keywords(&rows)
            .iter()
            .all(|keyword| keyword.starts_with("kw"))
    );
    let mut failed = failed_tasks(&ran.stderr);
    failed.sort_by_key(|line| {
        line["input"]["keyword"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    });
    let keywords: Vec<&str> = failed
        .iter()
        .map(|line| line["input"]["keyword"].as_str().expect("an input"))
        .collect();
    assert_eq!(
        keywords,
        [
            format!("{failing}10"),
            format!("{failing}50"),
            format!("{failing}90")
        ]
    );
    for line in &failed {
        assert_eq!(line["api_code"], code, "{line}");
        assert!(
            line["message"].as_str().is_some_and(|m| !m.is_empty()),
            "{line}"
        );
    }
    let error = ran.last_error();
    assert_eq!(error["kind"], "partial_failure", "{error}");
}

#[test]
fn tasks_rejected_at_posting_are_reported_and_the_rest_printed_with_exit_5() {
    let server = queue_server();
    let dfs = Dfs::signed_in_at(&server).stdin(&lines_of_owned(&hundred_with_three("bad")));

    let ran = dfs.run(&["api", TASK_POST, "--input", "-"]);

    assert_three_of_100_failed(&ran, "bad", 40501);
    let run = &dfs.runs()[0];
    assert_eq!(run.status, RunStatus::Complete);
    let failed: Vec<&str> = run
        .tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Failed)
        .map(|task| task.id.as_str())
        .collect();
    assert_eq!(failed, ["task-10-bad10", "task-50-bad50", "task-90-bad90"]);
    assert_eq!(
        requests_by(&server, "GET").len(),
        97,
        "a rejected task is not collected"
    );
}

#[test]
fn tasks_that_fail_once_queued_are_reported_and_a_resume_gives_the_same_split() {
    let server = queue_server();
    let dfs = Dfs::signed_in_at(&server).stdin(&lines_of_owned(&hundred_with_three("gone")));

    let ran = dfs.run(&["api", TASK_POST, "--input", "-"]);

    assert_three_of_100_failed(&ran, "gone", 40404);
    let run = &dfs.runs()[0];
    assert_eq!(run.status, RunStatus::Complete);
    assert_eq!(
        run.tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Failed)
            .count(),
        3
    );

    let resumed = dfs.run(&["runs", "resume", &run.id]);
    assert_three_of_100_failed(&resumed, "gone", 40404);
}

#[test]
fn a_task_with_no_results_is_a_success_with_zero_rows() {
    let server = queue_server();
    let dfs = Dfs::signed_in_at(&server).stdin(&lines_of(&["kw1", "none2", "kw3"]));

    let ran = dfs.run(&["api", TASK_POST, "--input", "-"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(input_keywords(&ndjson(&ran.stdout)).len(), 2);
    assert!(failed_tasks(&ran.stderr).is_empty(), "{}", ran.stderr);
    assert!(
        dfs.runs()[0]
            .tasks
            .iter()
            .all(|task| task.status == TaskStatus::Collected)
    );
}

#[test]
fn a_run_whose_every_task_is_rejected_exits_4() {
    let server = queue_server();

    let ran = Dfs::signed_in_at(&server)
        .stdin(&lines_of(&["bad1", "bad2", "bad3"]))
        .run(&["api", TASK_POST, "--input", "-"]);

    assert_eq!(ran.code, 4, "{}", ran.stderr);
    assert_eq!(failed_tasks(&ran.stderr).len(), 3);
    assert_eq!(ran.last_error()["kind"], "api_rejection");
    assert!(ran.stdout.is_empty());
}

#[test]
fn live_tasks_that_fail_are_reported_with_exit_5_and_no_results_is_no_failure() {
    let (server, _) = live_server(|_| Duration::ZERO);
    let dfs = Dfs::signed_in_at(&server).stdin(&lines_of(&["kw1", "bad2", "none3", "kw4"]));

    let ran = dfs.run(&["api", LIVE, "--input", "-"]);

    assert_eq!(ran.code, 5, "{}", ran.stderr);
    let mut keywords = input_keywords(&ndjson(&ran.stdout));
    keywords.sort();
    assert_eq!(keywords, ["kw1", "kw4"]);
    let failed = failed_tasks(&ran.stderr);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["input"], json!({"keyword": "bad2"}));
    assert_eq!(failed[0]["api_code"], 40501);
    let run = &dfs.runs()[0];
    assert_eq!(run.status, RunStatus::Complete);

    let (server, _) = live_server(|_| Duration::ZERO);
    let ran = Dfs::signed_in_at(&server)
        .stdin(&lines_of(&["bad1", "bad2"]))
        .run(&["api", LIVE, "--input", "-"]);
    assert_eq!(ran.code, 4, "{}", ran.stderr);
}

#[test]
fn a_person_reads_each_failed_task_on_one_line() {
    let (server, _) = live_server(|_| Duration::ZERO);

    let ran = Dfs::signed_in_at(&server)
        .on_terminal()
        .stdin(&lines_of(&["kw1", "bad2"]))
        .run(&["api", LIVE, "--input", "-"]);

    assert_eq!(ran.code, 5, "{}", ran.stderr);
    assert!(
        ran.stderr
            .lines()
            .any(|line| line.starts_with("failed: {\"keyword\":\"bad2\"}")
                && line.contains("Invalid Field")),
        "{}",
        ran.stderr
    );
}

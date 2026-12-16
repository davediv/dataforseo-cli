//! The per-run cost cap: a run sends no further request once the cost the API reported for
//! it reaches the cap, exits 7 naming the run and how to go on, and a resume sends only the
//! inputs it never sent. The account's own cost limit (`40203`) exits 4.

mod support;

use std::sync::{Arc, Mutex};

use dataforseo_cli::ledger::RunStatus;
use serde_json::{Value, json};
use support::{Dfs, LIVE, LIVE_PATH, TASK_POST, TASK_POST_PATH, block_on, ok, requests};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The input lines of `count` keywords, `kw0` on.
fn keywords(count: usize) -> String {
    (0..count)
        .map(|n| format!("{{\"keyword\":\"kw{n}\"}}\n"))
        .collect()
}

fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("the body is JSON")
}

/// The keywords of each task post `server` received, post by post.
fn posts(server: &MockServer) -> Vec<Vec<String>> {
    requests(server)
        .iter()
        .filter(|request| request.url.path() == TASK_POST_PATH)
        .map(|request| {
            body_of(request)
                .as_array()
                .expect("a list")
                .iter()
                .map(|task| task["keyword"].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .collect()
}

/// Answers a task post, each task costing `per_task` USD.
struct Posts {
    per_task: f64,
    made: Mutex<usize>,
}

impl Respond for Posts {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut made = self.made.lock().unwrap();
        let tasks: Vec<Value> = body_of(request)
            .as_array()
            .expect("a list")
            .iter()
            .map(|task| {
                *made += 1;
                json!({
                    "id": format!("task-{made}-{}", task["keyword"].as_str().unwrap_or_default()),
                    "status_code": 20100,
                    "status_message": "Task Created.",
                    "cost": self.per_task,
                    "data": task,
                    "result": null,
                })
            })
            .collect();
        ok(json!({"status_code": 20000, "status_message": "Ok.", "tasks": tasks}))
    }
}

/// Answers a task's trimmed result with one item.
struct Ready;

impl Respond for Ready {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let id = request.url.path().rsplit('/').next().unwrap_or_default();
        ok(json!({
            "id": id.trim_end_matches(".ai"),
            "status_code": 20000,
            "status_message": "Ok.",
            "items": [{"type": "organic", "rank_absolute": 1}],
        }))
    }
}

/// A server whose task posts cost `per_task` USD a task, and whose results are ready.
fn queue_server(per_task: f64) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TASK_POST_PATH))
            .respond_with(Posts {
                per_task,
                made: Mutex::new(0),
            })
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("^/v3/serp/google/organic/task_get/"))
            .respond_with(Ready)
            .mount(&server)
            .await;
        server
    })
}

/// `dfs` signed in at `server`, with `lines` keywords on stdin.
fn with_input(server: &MockServer, lines: usize) -> Dfs {
    Dfs::signed_in_at(server).stdin(&keywords(lines))
}

/// A bulk run of the keywords on stdin to the task-post endpoint, with `extra` arguments.
fn bulk(dfs: &Dfs, extra: &[&str]) -> support::Ran {
    let mut arguments = vec!["api", TASK_POST, "location_code=2840", "--input", "-"];
    arguments.extend_from_slice(extra);
    dfs.run(&arguments)
}

// --------------------------------------------------------------- task posts

#[test]
fn posting_stops_once_the_cost_reaches_the_cap_and_exits_7() {
    // Each post of 100 tasks costs 0.06 USD.
    let server = queue_server(0.0006);
    let dfs = with_input(&server, 500);

    let ran = bulk(&dfs, &["--max-cost", "0.15"]);

    assert_eq!(ran.code, 7, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 3, "no fourth post");
    assert_eq!(
        ran.stdout.lines().count(),
        300,
        "what was posted is collected"
    );
    let run = &dfs.runs()[0];
    assert_eq!(run.status, RunStatus::StoppedAtCostCap);
    assert_eq!(run.tasks.len(), 300);
    assert_eq!(run.unposted_inputs().len(), 200);
    assert!((run.cost - 0.18).abs() < 1e-9, "{}", run.cost);

    let error = ran.last_error();
    assert_eq!(error["kind"], "cost_cap", "{error}");
    let message = error["message"].as_str().unwrap();
    for named in [run.id.as_str(), "0.18 USD", "0.15 USD"] {
        assert!(message.contains(named), "{named} is not in {message}");
    }
    let hint = error["hint"].as_str().unwrap();
    let resume = format!("dfs runs resume {} --max-cost <n>", run.id);
    assert!(hint.contains(&resume), "{hint}");
}

#[test]
fn a_run_passes_its_cap_by_at_most_one_post() {
    // The cost of one post of 100 tasks, and the posts a cap of 0.15 lets go.
    for (post_cost, posted) in [(0.04, 4), (0.07, 3), (0.15, 1), (0.2, 1)] {
        let server = queue_server(post_cost / 100.0);
        let dfs = with_input(&server, 500);

        let ran = bulk(&dfs, &["--max-cost", "0.15"]);

        assert_eq!(ran.code, 7, "{post_cost}: {}", ran.stderr);
        assert_eq!(posts(&server).len(), posted, "posts of {post_cost} USD");
        let cost = dfs.runs()[0].cost;
        assert!(cost >= 0.15 - 1e-9, "{post_cost}: {cost}");
        assert!(cost < 0.15 + post_cost + 1e-9, "{post_cost}: {cost}");
    }
}

#[test]
fn a_single_request_that_costs_more_than_the_cap_still_goes() {
    let server = queue_server(0.5);

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        TASK_POST,
        "keyword=rust",
        "--wait",
        "--max-cost",
        "0.1",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 1);
    assert_eq!(
        ran.json(),
        json!([{"items": [{"type": "organic", "rank_absolute": 1}]}])
    );
}

#[test]
fn a_cap_of_0_lets_the_first_post_go_alone() {
    let server = queue_server(0.0006);
    let dfs = with_input(&server, 250);

    let ran = bulk(&dfs, &["--wait", "--max-cost", "0"]);

    assert_eq!(ran.code, 7, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 1);
    let run = &dfs.runs()[0];
    assert_eq!(run.tasks.len(), 100);
    assert_eq!(run.unposted_inputs().len(), 150);
    let shown = dfs.run_ok(&["runs", "show", &run.id]).json();
    assert_eq!(shown["status"], "stopped_at_cost_cap");
    assert_eq!(shown["inputs"].as_array().unwrap().len(), 250);
    let with_task: usize = shown["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["inputs"].as_array().unwrap().len())
        .sum();
    assert_eq!(with_task, 100, "100 inputs have a task id, 150 do not");
}

#[test]
fn a_resume_posts_only_the_inputs_never_sent_and_collects_everything() {
    let server = queue_server(0.0006);
    let dfs = with_input(&server, 500);
    let stopped = bulk(&dfs, &["--max-cost", "0.15"]);
    assert_eq!(stopped.code, 7, "{}", stopped.stderr);
    let id = dfs.runs()[0].id.clone();

    let ran = dfs.run(&["runs", "resume", &id, "--max-cost", "1"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let posts = posts(&server);
    assert_eq!(posts.len(), 5, "two more posts");
    let mut sent: Vec<String> = posts.into_iter().flatten().collect();
    sent.sort();
    let mut every: Vec<String> = (0..500).map(|n| format!("kw{n}")).collect();
    every.sort();
    assert_eq!(sent, every, "each input is posted once");
    assert_eq!(
        ran.stdout.lines().count(),
        500,
        "every result, those before included"
    );
    let run = &dfs.runs()[0];
    assert_eq!(run.status, RunStatus::Complete);
    assert!(run.unposted_inputs().is_empty());
    assert!((run.cost - 0.3).abs() < 1e-9, "{}", run.cost);
}

#[test]
fn a_resume_under_the_same_cap_posts_nothing_more() {
    let server = queue_server(0.0006);
    let dfs = with_input(&server, 500);
    bulk(&dfs, &["--max-cost", "0.15"]);
    let id = dfs.runs()[0].id.clone();

    let ran = dfs.run(&["runs", "resume", &id, "--max-cost", "0.15"]);

    assert_eq!(ran.code, 7, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 3);
    assert_eq!(ran.stdout.lines().count(), 300);
    assert_eq!(dfs.runs()[0].status, RunStatus::StoppedAtCostCap);
}

#[test]
fn the_cap_is_1_usd_unless_the_setting_or_the_flag_changes_it() {
    // Each post of 100 tasks costs 0.4 USD.
    let per_task = 0.004;

    let server = queue_server(per_task);
    let ran = bulk(&with_input(&server, 500), &[]);
    assert_eq!(ran.code, 7, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 3, "0.4, 0.8, then 1.2 reaches 1");

    for (flag, posted) in [(None, 2), (Some("2"), 5)] {
        let server = queue_server(per_task);
        let dfs = with_input(&server, 500);
        dfs.run_ok(&["config", "set", "cost-cap", "0.5"]);
        let ran = bulk(
            &dfs,
            &flag.map_or(Vec::new(), |cap| vec!["--max-cost", cap]),
        );
        assert_eq!(
            ran.code,
            if flag.is_some() { 0 } else { 7 },
            "{}",
            ran.stderr
        );
        // 0.4, then 0.8 reaches the setting's 0.5; the flag's 2 wins over it.
        assert_eq!(posts(&server).len(), posted, "--max-cost {flag:?}");
    }
}

#[test]
fn a_cap_that_is_not_a_number_of_usd_is_a_usage_error() {
    let server = queue_server(0.0006);
    for cap in ["-1", "two", "inf"] {
        let ran = bulk(&with_input(&server, 5), &["--max-cost", cap]);
        assert_eq!(ran.code, 2, "{cap}: {}", ran.stderr);
    }
    assert!(requests(&server).is_empty());
}

// ------------------------------------------------- the account's cost limit

/// The answer of an account whose own cost limit was reached.
fn account_limit() -> ResponseTemplate {
    ok(json!({
        "status_code": 40203,
        "status_message": "Cost limit exceeded.",
        "tasks_count": 0,
        "tasks_error": 0,
        "tasks": [],
    }))
}

fn assert_account_limit(ran: &support::Ran) {
    assert_eq!(ran.code, 4, "{}", ran.stderr);
    let error = ran.last_error();
    assert_eq!(error["api_code"], 40203, "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("account's own cost limit"), "{message}");
    assert!(message.contains("DataForSEO dashboard"), "{message}");
}

#[test]
fn the_accounts_own_cost_limit_exits_4_and_says_so() {
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(account_limit())
            .mount(&server)
            .await;
        server
    });
    let dfs = Dfs::signed_in_at(&server);

    assert_account_limit(&dfs.run(&["api", TASK_POST, "keyword=rust", "--wait"]));
    assert_account_limit(&dfs.run(&["api", LIVE, "keyword=rust"]));
    assert!(
        dfs.runs().is_empty(),
        "a run that posted nothing is not kept"
    );
}

// ------------------------------------------------------------- Live fan-outs

/// Answers each Live call at a cost of `cost` USD, and keeps the keywords it was sent.
struct Live {
    cost: f64,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Respond for Live {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let keyword = body_of(request)[0]["keyword"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.sent.lock().unwrap().push(keyword);
        ok(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "tasks": [{
                "id": "live",
                "status_code": 20000,
                "status_message": "Ok.",
                "cost": self.cost,
                "result": [{"items": [{"rank_absolute": 1}]}],
            }],
        }))
    }
}

fn live_server(cost: f64) -> (MockServer, Arc<Mutex<Vec<String>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LIVE_PATH))
            .respond_with(Live {
                cost,
                sent: Arc::clone(&sent),
            })
            .mount(&server)
            .await;
        server
    });
    (server, sent)
}

#[test]
fn a_live_fan_out_stops_at_the_cap_and_a_resume_sends_the_rest() {
    let (server, sent) = live_server(0.3);
    let dfs = Dfs::signed_in_at(&server).stdin(&keywords(20));

    let ran = dfs.run(&["api", LIVE, "--input", "-"]);

    assert_eq!(ran.code, 7, "{}", ran.stderr);
    let first = sent.lock().unwrap().len();
    // The first request goes alone; then as many as the cost so far leaves room for.
    assert_eq!(first, 4, "{}", ran.stderr);
    assert_eq!(ran.stdout.lines().count(), first);
    let run = &dfs.runs()[0];
    assert_eq!(run.status, RunStatus::StoppedAtCostCap);
    assert!(run.cost < 1.0 + 0.3 + 1e-9, "{}", run.cost);
    assert!(
        requests(&server)
            .iter()
            .all(|request| request.url.path() == LIVE_PATH),
        "a fan-out asks for the complete response, which reports its cost"
    );

    let resumed = dfs.run(&["runs", "resume", &run.id, "--max-cost", "100"]);

    assert_eq!(resumed.code, 0, "{}", resumed.stderr);
    assert_eq!(resumed.stdout.lines().count(), 16, "only the rest is sent");
    let mut every = sent.lock().unwrap().clone();
    every.sort();
    let mut expected: Vec<String> = (0..20).map(|n| format!("kw{n}")).collect();
    expected.sort();
    assert_eq!(every, expected, "each input is sent once");
    assert_eq!(dfs.runs()[0].status, RunStatus::Complete);
}

#[test]
fn a_live_fan_out_under_its_cap_sends_every_task() {
    let (server, sent) = live_server(0.002);

    let ran = Dfs::signed_in_at(&server)
        .stdin(&keywords(20))
        .run(&["api", LIVE, "--input", "-"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(sent.lock().unwrap().len(), 20);
    assert!(ran.stderr.contains("0.04 USD"), "{}", ran.stderr);
}

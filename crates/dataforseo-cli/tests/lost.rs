//! The lost-reply check: a post whose reply never comes is looked up in the task list
//! before anything is posted again, against a mock server that accepts a post and then
//! holds its reply back past the client's timeout.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dataforseo_cli::ledger::RunStatus;
use serde_json::{Value, json};
use support::{
    Dfs, LIVE, ReadyResult, TASK_POST, TASK_POST_PATH, block_on, body_of, keywords, ok, requests,
    requests_at,
};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// How long `dfs` waits for a reply in these tests.
const TIMEOUT: Duration = Duration::from_millis(300);

/// How long the mock holds back a reply it means to lose: well past [`TIMEOUT`].
const HELD_BACK: Duration = Duration::from_secs(2);

/// What the mock API has done: the tasks it made, by id, and how many posts it received.
#[derive(Default)]
struct Api {
    /// Every task it made, with the parameters it was posted with.
    made: Mutex<Vec<(String, Value)>>,
    /// The posts it received.
    posts: AtomicUsize,
    /// How many tasks of the post [`Api::lost_post`] names it makes before losing the
    /// reply; `None` answers every post.
    lose_after: Option<usize>,
    /// Which post, counting from 0, loses its reply.
    lost_post: usize,
}

impl Api {
    fn make(&self, task: &Value) -> String {
        let mut made = self.made.lock().unwrap();
        let id = format!("task-{}", made.len());
        made.push((id.clone(), task.clone()));
        id
    }

    /// How many tasks it made in all.
    fn made(&self) -> usize {
        self.made.lock().unwrap().len()
    }
}

/// Answers a task post: the one the API is set to lose makes some tasks and holds the reply
/// back; any other makes every task and answers at once.
struct Posts(Arc<Api>);

impl Respond for Posts {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body = body_of(request);
        let tasks = body.as_array().expect("a list");
        let lost = self.0.posts.fetch_add(1, Ordering::SeqCst) == self.0.lost_post;
        if let (true, Some(made)) = (lost, self.0.lose_after) {
            for task in tasks.iter().take(made) {
                self.0.make(task);
            }
            return ok(json!({"status_code": 20000, "status_message": "Ok.", "tasks": []}))
                .set_delay(HELD_BACK);
        }
        let created: Vec<Value> = tasks
            .iter()
            .map(|task| {
                json!({
                    "id": self.0.make(task),
                    "status_code": 20100,
                    "status_message": "Task Created.",
                    "cost": 0.0006,
                    "data": task,
                    "result": null,
                })
            })
            .collect();
        ok(json!({"status_code": 20000, "status_message": "Ok.", "tasks": created}))
    }
}

/// Answers the task list with every task the API made, its parameters as metadata.
struct TaskList(Arc<Api>);

impl Respond for TaskList {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let asked = body_of(request);
        assert_eq!(asked[0]["include_metadata"], true, "{asked}");
        assert!(asked[0]["datetime_from"].is_string(), "{asked}");
        let listed: Vec<Value> = self
            .0
            .made
            .lock()
            .unwrap()
            .iter()
            .map(|(id, task)| json!({"id": id, "cost": 0.0006, "metadata": task}))
            .collect();
        ok(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "tasks": [{"id": "list", "status_code": 20000, "status_message": "Ok.", "result": listed}],
        }))
    }
}

/// A server for `api`, whose task list answers `task_list`, or as [`TaskList`] does.
fn server(api: &Arc<Api>, task_list: Option<ResponseTemplate>) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TASK_POST_PATH))
            .respond_with(Posts(Arc::clone(api)))
            .mount(&server)
            .await;
        let list = Mock::given(method("POST")).and(path("/v3/serp/id_list"));
        match task_list {
            Some(answer) => list.respond_with(answer).mount(&server).await,
            None => {
                list.respond_with(TaskList(Arc::clone(api)))
                    .mount(&server)
                    .await
            }
        }
        Mock::given(method("GET"))
            .and(path_regex("^/v3/serp/google/organic/task_get/"))
            .respond_with(ReadyResult)
            .mount(&server)
            .await;
        server
    })
}

/// The task posts `server` received: the number of tasks of each.
fn posts(server: &MockServer) -> Vec<Vec<Value>> {
    requests_at(server, TASK_POST_PATH)
        .iter()
        .map(|request| body_of(request).as_array().expect("a list").clone())
        .collect()
}

/// How many times `server` was asked for the task list.
fn lookups(server: &MockServer) -> usize {
    requests_at(server, "/v3/serp/id_list").len()
}

/// Posts the tasks of stdin with `--input` and waits for them, logging each request.
fn bulk(dfs: &Dfs) -> support::Ran {
    dfs.run(&[
        "api",
        TASK_POST,
        "location_code=2840",
        "--input",
        "-",
        "--wait",
        "--verbose",
    ])
}

#[test]
fn a_post_the_api_carried_out_without_a_reply_is_not_posted_again() {
    let api = Arc::new(Api {
        lose_after: Some(100),
        ..Api::default()
    });
    let server = server(&api, None);
    let dfs = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .stdin(&keywords(100));

    let ran = bulk(&dfs);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.lines().count(), 100);
    assert_eq!(posts(&server).len(), 1, "nothing is posted again");
    assert_eq!(lookups(&server), 1);
    assert_eq!(api.made(), 100, "the API made 100 tasks in all");
    let log: Vec<&str> = ran
        .stderr
        .lines()
        .filter(|line| line.starts_with("request: POST"))
        .collect();
    assert_eq!(log.len(), 2, "{}", ran.stderr);
    assert!(log[0].ends_with("/task_post") && log[1].ends_with("/serp/id_list"));
    let run = &dfs.runs()[0];
    assert_eq!(run.status, RunStatus::Complete);
    assert_eq!(run.tasks.len(), 100);
    assert_eq!(run.tasks[99].inputs, [99]);
}

#[test]
fn only_the_tasks_the_api_did_not_make_are_posted_again() {
    let api = Arc::new(Api {
        lose_after: Some(60),
        ..Api::default()
    });
    let server = server(&api, None);
    let dfs = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .stdin(&keywords(100));

    let ran = bulk(&dfs);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.lines().count(), 100);
    let posts = posts(&server);
    assert_eq!(posts.len(), 2);
    let again: Vec<&str> = posts[1]
        .iter()
        .map(|task| task["keyword"].as_str().unwrap())
        .collect();
    let missing: Vec<String> = (60..100).map(|n| format!("kw{n}")).collect();
    assert_eq!(again, missing);
    assert_eq!(api.made(), 100, "no task is made twice");
    let run = &dfs.runs()[0];
    assert!(run.tasks.iter().all(|task| task.inputs.len() == 1));
    let mut covered: Vec<usize> = run.tasks.iter().map(|task| task.inputs[0]).collect();
    covered.sort_unstable();
    assert_eq!(covered, (0..100).collect::<Vec<_>>());
}

#[test]
fn a_batch_the_task_list_does_not_hold_is_posted_once_more() {
    let api = Arc::new(Api {
        lose_after: Some(0),
        ..Api::default()
    });
    let server = server(&api, None);
    let dfs = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .stdin(&keywords(100));

    let ran = bulk(&dfs);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let posts = posts(&server);
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0], posts[1], "the same batch, once more");
    assert_eq!(api.made(), 100);
}

#[test]
fn when_the_task_list_cannot_be_read_nothing_is_posted_again() {
    let api = Arc::new(Api {
        lose_after: Some(100),
        ..Api::default()
    });
    let server = server(&api, Some(ResponseTemplate::new(500)));
    let dfs = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .stdin(&keywords(100));

    let ran = bulk(&dfs);

    assert_eq!(ran.code, 8, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 1);
    let run = &dfs.runs()[0];
    let error = ran.last_error();
    assert!(
        error["message"].as_str().unwrap().contains(&run.id),
        "{error}"
    );
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("dfs runs resume {}", run.id)),
        "{error}"
    );
    assert_eq!(run.status, RunStatus::Posting);
}

#[test]
fn tasks_tagged_by_the_caller_are_not_posted_again_as_the_task_list_cannot_find_them() {
    let api = Arc::new(Api {
        lose_after: Some(3),
        ..Api::default()
    });
    let server = server(&api, None);
    let lines: String = (0..3)
        .map(|n| format!("{{\"keyword\":\"kw{n}\",\"tag\":\"mine-{n}\"}}\n"))
        .collect();
    let dfs = Dfs::signed_in_at(&server).timeout(TIMEOUT).stdin(&lines);

    let ran = bulk(&dfs);

    assert_eq!(ran.code, 8, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 1, "nothing is posted again");
    assert_eq!(
        lookups(&server),
        0,
        "the task list cannot be searched by these tags"
    );
    assert_eq!(api.made(), 3, "no task is paid for twice");
    assert!(
        ran.last_error()["message"]
            .as_str()
            .unwrap()
            .contains("tags of their own"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_resume_whose_post_got_no_reply_never_posts_that_batch_again() {
    // 150 inputs: the first batch of 100 reaches the cap, and the resume's post of the
    // other 50 is carried out but its reply is lost, and the task list cannot be read.
    let api = Arc::new(Api {
        lose_after: Some(50),
        lost_post: 1,
        ..Api::default()
    });
    let server = server(&api, Some(ResponseTemplate::new(500)));
    let dfs = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .stdin(&keywords(150));
    let capped = dfs.run(&[
        "api",
        TASK_POST,
        "location_code=2840",
        "--input",
        "-",
        "--wait",
        "--max-cost",
        "0.01",
    ]);
    assert_eq!(capped.code, 7, "{}", capped.stderr);
    let id = dfs.runs()[0].id.clone();

    let resumed = dfs.run(&["runs", "resume", &id, "--max-cost", "1"]);
    assert_eq!(resumed.code, 8, "{}", resumed.stderr);
    assert_eq!(dfs.runs()[0].status, RunStatus::Posting);

    let again = dfs.run(&["runs", "resume", &id, "--max-cost", "1"]);

    assert_eq!(
        posts(&server).len(),
        2,
        "the lost batch is not posted again"
    );
    assert_eq!(api.made(), 150, "no task is paid for twice");
    assert_eq!(again.code, 5, "{}", again.stderr);
    assert!(
        again.last_error()["message"]
            .as_str()
            .unwrap()
            .contains("50 of 150 inputs were never sent"),
        "{}",
        again.stderr
    );
}

#[test]
fn a_single_post_with_a_lost_reply_is_looked_up_too() {
    let api = Arc::new(Api {
        lose_after: Some(1),
        ..Api::default()
    });
    let server = server(&api, None);

    let ran = Dfs::signed_in_at(&server).timeout(TIMEOUT).run(&[
        "api",
        TASK_POST,
        "keyword=rust",
        "--wait",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(posts(&server).len(), 1);
    assert_eq!(api.made(), 1);
}

// ------------------------------------------------------------ Live calls

/// Answers a Live call, holding back the replies to the first `lost` calls.
struct Live {
    calls: AtomicUsize,
    lost: usize,
}

impl Respond for Live {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = ok(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "tasks": [{
                "id": "live",
                "status_code": 20000,
                "status_message": "Ok.",
                "cost": 0.002,
                "result": [{"items": [{"rank_absolute": 1}]}],
            }],
        }));
        if call < self.lost {
            answer.set_delay(HELD_BACK)
        } else {
            answer
        }
    }
}

/// A server whose Live calls lose the replies to the first `lost` calls (see [`Live`]).
fn live_server(lost: usize) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path_regex("^/v3/serp/google/organic/live/advanced"))
            .respond_with(Live {
                calls: AtomicUsize::new(0),
                lost,
            })
            .mount(&server)
            .await;
        server
    })
}

#[test]
fn a_live_call_without_a_reply_is_sent_once_more() {
    let server = live_server(1);

    let ran = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .run(&["api", LIVE, "keyword=rust"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(requests(&server).len(), 2);
    assert_eq!(ran.json(), json!([{"items": [{"rank_absolute": 1}]}]));
}

#[test]
fn a_live_call_that_gets_no_reply_twice_exits_8() {
    let server = live_server(2);

    let ran = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .run(&["api", LIVE, "keyword=rust"]);

    assert_eq!(ran.code, 8, "{}", ran.stderr);
    assert_eq!(requests(&server).len(), 2);
}

#[test]
fn a_bulk_live_call_without_a_reply_is_sent_once_more() {
    let server = live_server(1);

    let ran = Dfs::signed_in_at(&server)
        .timeout(TIMEOUT)
        .stdin(&keywords(1))
        .run(&["api", LIVE, "--input", "-"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(requests(&server).len(), 2);
    assert_eq!(ran.stdout.lines().count(), 1);
}

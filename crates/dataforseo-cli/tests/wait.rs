//! `dfs api <…/task_post> --wait`: the Standard task workflow, against a mock server.

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dataforseo_cli::ledger::{RunStatus, TaskStatus};
use serde_json::{Value, json};
use support::{
    Dfs, RESULT_AI, RESULT_FULL, TASK_ID, TASK_POST, WAIT, ok, printed_result, queued, ready,
    ready_after_two_polls, requests, requests_by, task_server,
};
use wiremock::{MockServer, Request, Respond, ResponseTemplate};

fn dfs(server: &MockServer) -> Dfs {
    Dfs::new().signed_in_by_env().server(server)
}

/// The JSON body of the one task post `server` received.
fn posted_body(server: &MockServer) -> Value {
    let posts = requests_by(server, "POST");
    assert_eq!(posts.len(), 1, "one task post");
    serde_json::from_slice(&posts[0].body).expect("the body is JSON")
}

// ------------------------------------------------------------- the workflow

#[test]
fn the_task_is_posted_once_polled_and_its_result_printed() {
    let server = ready_after_two_polls();

    let ran = dfs(&server).run(&WAIT);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), printed_result());
    assert_eq!(requests_by(&server, "POST").len(), 1);
    let polls = requests_by(&server, "GET");
    assert_eq!(
        polls.len(),
        3,
        "two polls find it queued, the third fetches it"
    );
    assert!(polls.iter().all(|poll| poll.url.path() == RESULT_AI));
    assert_eq!(
        posted_body(&server)[0]["keyword"],
        "rust cli",
        "the parameters are posted"
    );
    let summary = ran.stderr.lines().last().unwrap_or_default();
    assert!(
        summary.contains("1 of 1 task collected") && summary.contains("2 items"),
        "{summary}"
    );
    assert!(summary.contains("0.0006 USD"), "the post's cost: {summary}");
}

/// Answers a poll with the task queued, noting whether the run was in the ledger by then.
struct NotesTheLedger {
    dir: PathBuf,
    recorded: Arc<AtomicBool>,
}

impl Respond for NotesTheLedger {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let recorded = std::fs::read_dir(&self.dir).is_ok_and(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(TASK_ID))
            })
        });
        self.recorded.fetch_or(recorded, Ordering::SeqCst);
        queued(40602)
    }
}

#[test]
fn the_run_is_recorded_and_its_id_printed_before_the_first_poll() {
    let recorded = Arc::new(AtomicBool::new(false));
    let unserved = Dfs::new().signed_in_by_env();
    let first_poll = NotesTheLedger {
        dir: unserved.ledger_dir(),
        recorded: Arc::clone(&recorded),
    };
    let server = task_server(RESULT_AI, 1, first_poll, ready());
    let dfs = unserved.server(&server);

    let ran = dfs.run(&WAIT);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        recorded.load(Ordering::SeqCst),
        "the run is in the ledger at the first poll"
    );
    let runs = dfs.runs();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    let first = ran.stderr.lines().next().unwrap_or_default();
    assert!(first.starts_with(&format!("run {}:", run.id)), "{first}");
    assert!(
        first.contains("waiting up to 100 s"),
        "the default limit: {first}"
    );
    assert_eq!(run.endpoint, TASK_POST);
    assert_eq!(run.tag, run.id);
    assert_eq!(run.status, RunStatus::Complete);
    assert_eq!(run.results, "serp/google/organic/task_get/advanced/{id}");
    assert_eq!(run.tasks.len(), 1);
    assert_eq!(run.tasks[0].id, TASK_ID);
    assert_eq!(run.tasks[0].status, TaskStatus::Collected);
    assert_eq!(run.cost, 0.0006);
}

#[test]
fn every_task_is_tagged_with_the_run_id() {
    let server = ready_after_two_polls();
    let dfs = dfs(&server);

    dfs.run_ok(&WAIT);

    let runs = dfs.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(posted_body(&server)[0]["tag"], runs[0].id.as_str());
    assert_eq!(runs[0].tag, runs[0].id);
}

#[test]
fn a_tag_the_caller_gave_is_sent_unchanged() {
    let server = ready_after_two_polls();
    let dfs = dfs(&server);

    dfs.run_ok(&[&WAIT[..], &["tag=my-batch"]].concat());

    assert_eq!(posted_body(&server)[0]["tag"], "my-batch");
    let runs = dfs.runs();
    assert_eq!(runs[0].tag, "my-batch");
    assert_ne!(runs[0].id, "my-batch");
}

#[test]
fn the_still_queued_codes_mean_keep_waiting() {
    for code in [40601, 40602] {
        let server = task_server(RESULT_AI, 3, queued(code), ready());

        let ran = dfs(&server).run(&WAIT);

        assert_eq!(ran.code, 0, "{code}: {}", ran.stderr);
        assert_eq!(ran.json(), printed_result());
        assert_eq!(requests_by(&server, "GET").len(), 4, "{code}");
    }
}

#[test]
fn the_complete_result_is_requested_with_full() {
    // Without the trimmed suffix the API answers in its envelope, the task's status inside.
    let envelope = |code: u32, message: &str, result: Value| {
        ok(support::tasks(&[(code, message, 0.0, result)]))
    };
    let server = task_server(
        RESULT_FULL,
        2,
        envelope(40601, "Task Handed.", Value::Null),
        envelope(20000, "Ok.", json!([{"keyword": "rust cli", "items": []}])),
    );

    let ran = dfs(&server).run(&[&WAIT[..], &["--full"]].concat());

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), json!([{"keyword": "rust cli", "items": []}]));
    let polls = requests_by(&server, "GET");
    assert_eq!(polls.len(), 3);
    assert!(polls.iter().all(|poll| poll.url.path() == RESULT_FULL));
}

#[test]
fn a_task_never_ready_stops_at_the_wait_limit_with_exit_6() {
    let server = task_server(RESULT_AI, 0, queued(40602), queued(40602));
    let dfs = dfs(&server);
    let started = Instant::now();

    let ran = dfs.run(&[&WAIT[..], &["--wait-limit", "2"]].concat());

    let took = started.elapsed();
    assert_eq!(ran.code, 6, "{}", ran.stderr);
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_millis(2_500),
        "the limit plus one request at most: {took:?}"
    );
    assert_eq!(ran.stdout, "", "nothing was collected");
    let runs = dfs.runs();
    let id = &runs[0].id;
    assert_eq!(runs[0].status, RunStatus::Waiting);
    assert_eq!(runs[0].tasks[0].status, TaskStatus::Queued);
    assert_eq!(runs[0].tasks[0].status_code, Some(40602));
    let error = support::json_error(ran.stderr.lines().last().unwrap_or_default());
    assert_eq!(error["kind"], "wait_limit");
    assert!(
        error["message"].as_str().unwrap().contains(id.as_str()),
        "{error}"
    );
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("`dfs runs resume {id}`")),
        "{error}"
    );
}

#[test]
fn the_wait_limit_is_the_flags_else_the_configs() {
    let server = task_server(RESULT_AI, 0, queued(40602), queued(40602));
    let dfs = dfs(&server);
    dfs.write_config("wait_limit = 1\n");

    let configured = dfs.run(&WAIT);
    let flagged = dfs.run(&[&WAIT[..], &["--wait-limit", "2"]].concat());

    assert_eq!((configured.code, flagged.code), (6, 6));
    let limit = |ran: &support::Ran| {
        let error = support::json_error(ran.stderr.lines().last().unwrap_or_default());
        error["message"].as_str().unwrap().to_owned()
    };
    assert!(
        limit(&configured).contains("wait limit of 1 s"),
        "{}",
        limit(&configured)
    );
    assert!(
        limit(&flagged).contains("wait limit of 2 s"),
        "{}",
        limit(&flagged)
    );
}

#[test]
fn the_ledger_never_holds_a_result() {
    let server = ready_after_two_polls();
    let dfs = dfs(&server);

    dfs.run_ok(&WAIT);

    let records: Vec<String> = std::fs::read_dir(dfs.ledger_dir())
        .expect("the ledger exists")
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    assert!(records[0].contains(TASK_ID), "{}", records[0]);
    for result in ["rust-lang.org", "items", "rank_absolute", "\"result\""] {
        assert!(!records[0].contains(result), "{result}: {}", records[0]);
    }
}

// ---------------------------------------------------------- without --wait

#[test]
fn without_wait_a_task_post_prints_its_task_ids_and_returns() {
    let server = task_server(RESULT_AI, 0, queued(40602), ready());
    let dfs = dfs(&server);

    let ran = dfs.run(&WAIT[..5]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), json!([{"id": TASK_ID}]));
    assert_eq!(requests(&server).len(), 1, "the task post alone");
    assert!(!dfs.ledger_dir().exists(), "no run is recorded");
}

// ---------------------------------------------------------------- refusals

#[test]
fn wait_runs_only_on_a_task_post_endpoint() {
    let server = ready_after_two_polls();

    for arguments in [
        &[
            "api",
            "serp/google/organic/live/advanced",
            "keyword=x",
            "--wait",
        ][..],
        &[
            "api",
            "not/in/the/catalogue/task_post",
            "keyword=x",
            "--wait",
        ],
        &["api", TASK_POST, "keyword=x", "--wait-limit", "5"],
        &["api", TASK_POST, "keyword=x", "--wait", "--wait-limit", "0"],
        &["api", TASK_POST, "keyword=x", "--wait", "--result", "fancy"],
    ] {
        let ran = dfs(&server).run(arguments);
        assert_eq!(ran.code, 2, "{arguments:?}: {}", ran.stderr);
    }
    assert!(requests(&server).is_empty(), "nothing is sent");
}

#[test]
fn a_rejected_post_leaves_no_run() {
    let rejected = ok(support::tasks(&[(
        40501,
        "Invalid Field: 'keyword'.",
        0.0,
        Value::Null,
    )]));
    let server = support::server_with(rejected);
    let dfs = dfs(&server);

    let ran = dfs.run(&WAIT);

    assert_eq!(ran.code, 4, "{}", ran.stderr);
    assert_eq!(requests(&server).len(), 1, "no poll");
    assert!(dfs.runs().is_empty());
}

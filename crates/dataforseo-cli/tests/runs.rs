//! `dfs runs`: listing, showing, resuming and pruning the runs of the ledger, against a mock
//! server.

mod support;

use std::time::{Duration, SystemTime};

use dataforseo_cli::ledger::{Ledger, NewRun, Run, RunStatus, TaskRecord, TaskStatus};
use serde_json::json;
use support::{
    Dfs, RESULT_AI, RESULT_FULL, TASK_ID, TASK_POST, WAIT, block_on, ok, printed_result, queued,
    ready, ready_after_two_polls, requests, requests_by, task_server,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The task-result endpoint the runs here collect from.
const RESULTS: &str = "serp/google/organic/task_get/advanced/{id}";
/// A second task, and where its trimmed result is requested.
const OTHER_ID: &str = "12191545-1535-0216-0000-46b7d9f7e8f1";
const OTHER_AI: &str =
    "/v3/serp/google/organic/task_get/advanced/12191545-1535-0216-0000-46b7d9f7e8f1.ai";

/// Answers every request to `at` with `answer` from now on.
fn answer(server: &MockServer, at: &str, answer: ResponseTemplate) {
    block_on(
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(answer)
            .mount(server),
    );
}

/// Forgets every answer and every request so far.
fn reset(server: &MockServer) {
    block_on(server.reset());
}

/// A new run of [`TASK_POST`] over these inputs, collecting from [`RESULTS`].
fn new_run(inputs: Vec<serde_json::Value>) -> NewRun {
    NewRun {
        endpoint: TASK_POST.to_owned(),
        results: RESULTS.to_owned(),
        inputs,
        ..NewRun::default()
    }
}

/// Records a run waiting for tasks with these ids, one input each.
fn recorded(dfs: &Dfs, ids: &[&str]) -> Run {
    let ledger = Ledger::open(dfs.ledger_dir()).expect("the ledger opens");
    let inputs = ids.iter().map(|id| json!({"keyword": id})).collect();
    let mut run = ledger.create(new_run(inputs)).expect("the run is created");
    run.tasks = ids
        .iter()
        .enumerate()
        .map(|(input, id)| TaskRecord::queued(*id, [input]))
        .collect();
    run.status = RunStatus::Waiting;
    ledger.save(&mut run).expect("the run is saved");
    run
}

/// The run of this id, as the ledger holds it now.
fn run_of(dfs: &Dfs, id: &str) -> Run {
    let runs = dfs.runs();
    runs.into_iter()
        .find(|run| run.id == id)
        .expect("the run is in the ledger")
}

// ------------------------------------------------------------------ resume

#[test]
fn a_run_stopped_at_the_wait_limit_is_resumed_without_posting_again() {
    let server = task_server(RESULT_AI, 0, queued(40602), queued(40602));
    let dfs = Dfs::signed_in_at(&server);
    let waited = dfs.run(&[&WAIT[..], &["--wait-limit", "1"]].concat());
    assert_eq!(waited.code, 6, "{}", waited.stderr);
    let id = dfs.runs()[0].id.clone();

    reset(&server);
    answer(&server, RESULT_AI, ready());
    let ran = dfs.run(&["runs", "resume", &id]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), printed_result());
    assert!(requests_by(&server, "POST").is_empty(), "nothing is posted");
    assert_eq!(requests_by(&server, "GET").len(), 1);
    let run = run_of(&dfs, &id);
    assert_eq!(run.status, RunStatus::Complete);
    assert_eq!(run.tasks[0].status, TaskStatus::Collected);
}

#[test]
fn resuming_a_complete_run_fetches_its_whole_output_again() {
    let server = ready_after_two_polls();
    let dfs = Dfs::signed_in_at(&server);
    let first = dfs.run_ok(&WAIT);
    let id = dfs.runs()[0].id.clone();

    reset(&server);
    answer(&server, RESULT_AI, ready());
    let again = dfs.run_ok(&["runs", "resume", &id]);

    assert_eq!(again.stdout, first.stdout);
    assert_eq!(
        requests_by(&server, "GET").len(),
        1,
        "fetched from the API, not from disk"
    );
    assert!(requests_by(&server, "POST").is_empty());
}

#[test]
fn resuming_with_tasks_still_queued_prints_the_ready_ones_and_exits_6() {
    let server = task_server(RESULT_AI, 0, queued(40602), ready());
    answer(&server, OTHER_AI, queued(40602));
    let dfs = Dfs::signed_in_at(&server);
    let body = r#"[{"keyword": "rust cli"}, {"keyword": "clap"}]"#;
    let waited = dfs.run(&[
        "api",
        TASK_POST,
        "--data",
        body,
        "--wait",
        "--wait-limit",
        "1",
    ]);
    assert_eq!(waited.code, 6, "{}", waited.stderr);
    assert_eq!(waited.json(), printed_result());
    let id = dfs.runs()[0].id.clone();
    assert_eq!(run_of(&dfs, &id).status, RunStatus::PartlyCollected);

    let ran = dfs.run(&["runs", "resume", &id, "--wait-limit", "1"]);

    assert_eq!(ran.code, 6, "{}", ran.stderr);
    assert_eq!(ran.json(), printed_result(), "the ready task's result");
    let error = ran.last_error();
    assert_eq!(error["kind"], "wait_limit");
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("`dfs runs resume {id}`")),
        "{error}"
    );
    assert_eq!(
        requests_by(&server, "POST").len(),
        1,
        "posted once, by the first run"
    );
    let run = run_of(&dfs, &id);
    assert_eq!(run.status, RunStatus::PartlyCollected);
    assert_eq!(run.tasks[0].status, TaskStatus::Collected);
    assert_eq!(run.tasks[1].id, OTHER_ID);
    assert_eq!(run.tasks[1].status, TaskStatus::Queued);
}

#[test]
fn a_run_whose_results_expired_is_marked_expired_and_resume_exits_4() {
    let expired = ok(json!({
        "id": TASK_ID,
        "status_code": 40403,
        "status_message": "Results Expired.",
    }));
    let server = support::server_with(expired);
    let dfs = Dfs::signed_in_at(&server);
    let run = recorded(&dfs, &[TASK_ID]);

    let ran = dfs.run(&["runs", "resume", &run.id]);

    assert_eq!(ran.code, 4, "{}", ran.stderr);
    let error = ran.last_error();
    assert_eq!(error["api_code"], 40403);
    assert!(
        error["message"].as_str().unwrap().contains("expired"),
        "{error}"
    );
    assert_eq!(run_of(&dfs, &run.id).status, RunStatus::Expired);

    // The ledger knows now: a second resume asks the API nothing.
    let again = dfs.run(&["runs", "resume", &run.id]);
    assert_eq!(again.code, 4, "{}", again.stderr);
    assert_eq!(requests(&server).len(), 1);
}

#[test]
fn fields_jq_format_and_full_shape_what_resume_prints() {
    let server = block_on(MockServer::start());
    answer(&server, RESULT_AI, ready());
    answer(
        &server,
        RESULT_FULL,
        ok(support::tasks(&[(
            20000,
            "Ok.",
            0.0,
            json!([{"keyword": "full", "items": [{"url": "https://a.example/"}]}]),
        )])),
    );
    let dfs = Dfs::signed_in_at(&server);
    let id = recorded(&dfs, &[TASK_ID]).id;

    let fields = dfs.run_ok(&["runs", "resume", &id, "--fields", "rank_absolute"]);
    let jq = dfs.run_ok(&["runs", "resume", &id, "--jq", ".[0].keyword"]);
    let ndjson = dfs.run_ok(&["runs", "resume", &id, "--format", "ndjson"]);
    let full = dfs.run_ok(&["runs", "resume", &id, "--full"]);

    assert_eq!(
        fields.json(),
        json!([{"rank_absolute": 1}, {"rank_absolute": 2}])
    );
    assert_eq!(jq.json(), json!("rust cli"));
    assert_eq!(ndjson.stdout.lines().count(), 2, "{}", ndjson.stdout);
    assert_eq!(
        full.json(),
        json!([{"keyword": "full", "items": [{"url": "https://a.example/"}]}])
    );
    let paths: Vec<String> = requests_by(&server, "GET")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(paths.last().map(String::as_str), Some(RESULT_FULL));
}

#[test]
fn a_run_whose_post_got_no_reply_is_left_as_it_is() {
    let server = block_on(MockServer::start());
    let dfs = Dfs::signed_in_at(&server);
    let ledger = Ledger::open(dfs.ledger_dir()).unwrap();
    let run = ledger
        .create(new_run(vec![json!({"keyword": "a"})]))
        .unwrap();

    let ran = dfs.run(&["runs", "resume", &run.id]);

    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let error = ran.error();
    assert!(
        error["hint"].as_str().unwrap().contains(&run.tag),
        "{error}"
    );
    assert_eq!(run_of(&dfs, &run.id).status, RunStatus::Posting);
    assert!(requests(&server).is_empty());
}

// --------------------------------------------------------------- list, show

#[test]
fn runs_are_listed_newest_first_as_json_when_piped() {
    let dfs = Dfs::new();
    let ledger = Ledger::open(dfs.ledger_dir()).unwrap();
    let now = SystemTime::now();
    let older = ledger
        .create_at(
            new_run(vec![json!({"keyword": "a"})]),
            now - Duration::from_secs(3600),
        )
        .unwrap();
    let mut newer = ledger
        .create_at(new_run(vec![json!({"keyword": "b"})]), now)
        .unwrap();
    newer.tasks = vec![TaskRecord::queued(TASK_ID, [0])];
    newer.cost = 0.0006;
    newer.status = RunStatus::Waiting;
    ledger.save(&mut newer).unwrap();

    let listed = dfs.run_ok(&["runs", "list"]).json();

    let rows = listed.as_array().expect("a list");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], newer.id.as_str());
    assert_eq!(rows[1]["id"], older.id.as_str());
    assert_eq!(
        rows[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "id",
            "endpoint",
            "status",
            "task_count",
            "cost",
            "started_at"
        ]
    );
    assert_eq!(rows[0]["endpoint"], TASK_POST);
    assert_eq!(rows[0]["status"], "waiting");
    assert_eq!(rows[0]["task_count"], 1);
    assert_eq!(rows[0]["cost"], 0.0006);
    let started = rows[0]["started_at"].as_str().unwrap();
    assert!(started.ends_with('Z') && started.len() == 20, "{started}");
}

#[test]
fn runs_are_a_table_on_a_terminal() {
    let dfs = Dfs::new().on_terminal();
    assert_eq!(dfs.run_ok(&["runs", "list"]).stderr, "No runs.\n");
    let run = recorded(&dfs, &[TASK_ID]);

    let listed = dfs.run_ok(&["runs", "list"]).stdout;

    let mut lines = listed.lines();
    let header = lines.next().unwrap_or_default();
    assert!(
        header.starts_with("id") && header.contains("started_at"),
        "{listed}"
    );
    assert!(
        lines.next().unwrap_or_default().starts_with(&run.id),
        "{listed}"
    );
}

#[test]
fn show_prints_a_runs_whole_record() {
    let dfs = Dfs::new();
    let run = recorded(&dfs, &[TASK_ID]);

    let shown = dfs.run_ok(&["runs", "show", &run.id]).json();

    assert_eq!(shown["id"], run.id.as_str());
    assert_eq!(shown["endpoint"], TASK_POST);
    assert_eq!(shown["results"], RESULTS);
    assert_eq!(shown["status"], "waiting");
    assert_eq!(shown["inputs"], json!([{"keyword": TASK_ID}]));
    assert_eq!(shown["tasks"][0]["id"], TASK_ID);
    assert_eq!(shown["tasks"][0]["status"], "queued");
    assert_eq!(shown["cost"], 0.0);
    assert!(
        shown["started_at"].as_str().unwrap().ends_with('Z'),
        "{shown}"
    );
    assert!(
        shown["updated_at"].as_str().unwrap().ends_with('Z'),
        "{shown}"
    );
}

#[test]
fn an_unknown_run_is_a_usage_error() {
    let server = ready_after_two_polls();
    let dfs = Dfs::signed_in_at(&server);

    for arguments in [
        ["runs", "show", "nosuchrun"],
        ["runs", "resume", "nosuchrun"],
        ["runs", "show", "../config"],
    ] {
        let ran = dfs.run(&arguments);
        assert_eq!(ran.code, 2, "{arguments:?}: {}", ran.stderr);
        assert!(
            ran.error()["hint"]
                .as_str()
                .unwrap()
                .contains("dfs runs list")
        );
    }
    assert!(requests(&server).is_empty());
}

// ------------------------------------------------------------------- prune

#[test]
fn prune_removes_the_runs_older_than_the_age_given() {
    let dfs = Dfs::new();
    let ledger = Ledger::open(dfs.ledger_dir()).unwrap();
    let ten_days = Duration::from_secs(10 * 24 * 60 * 60);
    let old = ledger
        .create_at(new_run(Vec::new()), SystemTime::now() - ten_days)
        .unwrap();
    let new = ledger.create(new_run(Vec::new())).unwrap();

    let pruned = dfs.run_ok(&["runs", "prune", "--older-than", "7d"]);

    assert_eq!(pruned.json(), json!([old.id]));
    assert_eq!(pruned.stderr, "Removed 1 run.\n");
    let left: Vec<String> = dfs.runs().into_iter().map(|run| run.id).collect();
    assert_eq!(left, [new.id]);
    let without_age = dfs.run(&["runs", "prune"]);
    assert_eq!(without_age.code, 2, "{}", without_age.stderr);
    let wrong_age = dfs.run(&["runs", "prune", "--older-than", "a week"]);
    assert_eq!(wrong_age.code, 2, "{}", wrong_age.stderr);
}

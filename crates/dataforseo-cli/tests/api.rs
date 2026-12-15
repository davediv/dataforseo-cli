//! `dfs api`: the generic call, against a mock server.

mod support;

use serde_json::{Value, json};
use support::{
    Dfs, LIVE, LIVE_PATH, block_on, envelope, no_results, not_found, ok, requests, sent,
    server_with, status_envelope, tasks,
};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The path a Live call requests by default: its trimmed response.
const LIVE_AI: &str = "/v3/serp/google/organic/live/advanced.ai";

/// A SERP result with two items.
fn serp_result() -> Value {
    json!([{
        "keyword": "rust cli",
        "type": "organic",
        "se_domain": "google.com",
        "location_code": 2840,
        "language_code": "en",
        "items_count": 2,
        "items": [
            {"type": "organic", "rank_absolute": 1, "url": "https://www.rust-lang.org/"},
            {"type": "organic", "rank_absolute": 2, "url": "https://rust-cli.github.io/book/"},
        ],
    }])
}

/// A server answering every request with one successful SERP task.
fn serp_server() -> MockServer {
    server_with(ok(tasks(&[(20000, "Ok.", 0.002, serp_result())])))
}

/// Signed in by the environment and pointed at `server`.

// ------------------------------------------------------------ the request

#[test]
fn a_post_body_is_one_task_with_values_of_the_catalogues_types() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        LIVE,
        "keyword=rust cli",
        "location_code=2840",
        "language_code=en",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let (method, path, query, body) = sent(&server);
    assert_eq!(
        (method.as_str(), path.as_str(), query),
        ("POST", LIVE_AI, None)
    );
    assert_eq!(
        body,
        Some(json!([{"keyword": "rust cli", "location_code": 2840, "language_code": "en"}]))
    );
}

#[test]
fn a_get_endpoint_is_sent_as_get_without_a_body() {
    let server = server_with(ok(envelope(support::user_data())));

    let ran = Dfs::signed_in_at(&server).run(&["api", "appendix/user_data"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let (method, path, _, body) = sent(&server);
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("GET", "/v3/appendix/user_data")
    );
    assert_eq!(body, None);
}

#[test]
fn a_concrete_path_is_sent_to_that_path() {
    let server = serp_server();

    let ran =
        Dfs::signed_in_at(&server).run(&["api", "serp/google/organic/task_get/advanced/0123-abcd"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let (method, path, _, body) = sent(&server);
    assert_eq!(method, "GET");
    assert_eq!(
        path,
        "/v3/serp/google/organic/task_get/advanced/0123-abcd.ai"
    );
    assert_eq!(body, None);
}

#[test]
fn a_path_parameter_fills_its_segment_and_a_query_parameter_goes_in_the_query() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        "serp/google/organic/task_get/advanced/{id}",
        "id=0123-abcd",
        "resolve_goto_urls=true",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let (_, path, query, _) = sent(&server);
    assert_eq!(
        path,
        "/v3/serp/google/organic/task_get/advanced/0123-abcd.ai"
    );
    assert_eq!(query.as_deref(), Some("resolve_goto_urls=true"));
}

#[test]
fn a_template_path_without_its_parameter_is_a_usage_error() {
    let server = serp_server();

    let ran =
        Dfs::signed_in_at(&server).run(&["api", "serp/google/organic/task_get/advanced/{id}"]);

    assert_eq!(ran.code, 2);
    assert!(ran.error()["hint"].as_str().unwrap().contains("id=<value>"));
    assert!(requests(&server).is_empty());
}

#[test]
fn the_data_flag_sends_its_body_unchanged_from_text_a_file_or_stdin() {
    let body = r#"[{"keyword":"rust cli","location_code":2840,"tag":"x","priority":2}]"#;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), body).unwrap();
    let at_file = format!("@{}", file.path().display());

    for (data, stdin) in [(body, ""), (at_file.as_str(), ""), ("-", body)] {
        let server = serp_server();
        let ran = Dfs::signed_in_at(&server)
            .stdin(stdin)
            .run(&["api", LIVE, "--data", data]);

        assert_eq!(ran.code, 0, "--data {data}: {}", ran.stderr);
        let received = &requests(&server)[0].body;
        assert_eq!(String::from_utf8_lossy(received), body, "--data {data}");
    }
}

#[test]
fn a_body_that_is_not_json_or_a_body_beside_parameters_is_a_usage_error() {
    let server = serp_server();

    for arguments in [
        &["api", LIVE, "--data", "[{"][..],
        &["api", LIVE, "--data", "[]", "keyword=x"],
        &["api", LIVE, "--data", "@/no/such/file.json"],
        &["api", "appendix/user_data", "--data", "[]"],
        &["api", LIVE, "location_code=abc"],
        &["api", LIVE, "keyword"],
        &["api", LIVE, "keyword=a", "keyword=b"],
    ] {
        let ran = Dfs::signed_in_at(&server).run(arguments);
        assert_eq!(ran.code, 2, "{arguments:?}: {}", ran.stderr);
        assert_eq!(ran.error()["kind"], "usage", "{arguments:?}");
    }
    assert!(requests(&server).is_empty());
}

#[test]
fn a_value_of_the_wrong_type_names_the_parameter_and_its_type() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x", "location_code=abc"]);
    let message = ran.error()["message"].as_str().unwrap().to_owned();

    assert_eq!(ran.code, 2);
    assert!(
        message.contains("location_code") && message.contains("integer"),
        "{message}"
    );
}

// ------------------------------------------------------- checks before sending

#[test]
fn an_unknown_parameter_name_suggests_the_nearest_and_sends_nothing() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keywrd=x"]);
    let error = ran.error();

    assert_eq!(ran.code, 2);
    assert_eq!(error["message"], format!("{LIVE} has no parameter keywrd"));
    let hint = error["hint"].as_str().unwrap();
    assert!(hint.starts_with("Did you mean: keyword"), "{hint}");
    assert!(requests(&server).is_empty());
}

#[test]
fn a_missing_required_parameter_is_left_for_the_api_to_reject() {
    let answer = tasks(&[(40503, "'keyword' field is required.", 0.0, Value::Null)]);
    let server = server_with(ok(answer));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "location_code=2840"]);

    assert_eq!(ran.code, 4, "{}", ran.stderr);
    let (_, _, _, body) = sent(&server);
    assert_eq!(body, Some(json!([{"location_code": 2840}])));
}

// ------------------------------------------------------------- the output

#[test]
fn stdout_is_the_result_payload_alone() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=rust cli"]);
    let result = ran.json();

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(result, serp_result());
    for envelope_field in ["status_code", "time", "data", "tasks", "cost"] {
        assert!(
            !ran.stdout.contains(&format!("\"{envelope_field}\"")),
            "{envelope_field}"
        );
    }
}

#[test]
fn stderr_has_one_summary_line_with_status_tasks_items_cost_and_time() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=rust cli"]);
    let summary = ran.stderr.trim_end();

    assert_eq!(ran.stderr.lines().count(), 1, "{:?}", ran.stderr);
    assert!(
        summary.starts_with("20000 Ok. · 1 task · 2 items · 0.002 USD · "),
        "{summary}"
    );
    assert!(summary.ends_with(" s"), "{summary}");
}

#[test]
fn raw_prints_the_whole_response_with_its_envelope() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=rust cli", "--raw"]);
    let response = ran.json();

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(response["status_code"], 20000);
    assert_eq!(response["tasks"][0]["result"], serp_result());
    assert_eq!(response["tasks"][0]["data"]["keyword"], "rust cli");
    assert_eq!(ran.stderr.lines().count(), 1);
}

#[test]
fn a_task_with_no_search_results_prints_an_empty_result_and_exits_0() {
    let answer = tasks(&[(40102, "No Search Results.", 0.002, Value::Null)]);
    let server = server_with(ok(answer));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=zzzqqq"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "[]\n");
    assert!(ran.stderr.contains("0 items"), "{}", ran.stderr);
}

#[test]
fn the_results_of_several_tasks_are_one_array() {
    let answer = tasks(&[
        (20000, "Ok.", 0.002, serp_result()),
        (20000, "Ok.", 0.002, serp_result()),
    ]);
    let server = server_with(ok(answer));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "--data", "[{},{}]"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json().as_array().unwrap().len(), 2);
    assert!(
        ran.stderr.contains("2 tasks · 4 items · 0.004 USD"),
        "{}",
        ran.stderr
    );
}

// --------------------------------------------------------------- failures

#[test]
fn an_api_rejection_exits_4_with_the_structured_error() {
    let answer = tasks(&[(40501, "Invalid Field: 'keyword'.", 0.0, Value::Null)]);
    let server = server_with(ok(answer));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE]);
    let mut lines = ran.stderr.lines();
    let summary = lines.next().unwrap();
    let error: Value = serde_json::from_str(lines.next().unwrap()).unwrap();

    assert_eq!(ran.code, 4);
    assert_eq!(ran.stdout, "");
    assert!(summary.contains("1 failed"), "{summary}");
    assert_eq!(error["kind"], "api_rejection");
    assert_eq!(error["api_code"], 40501);
    assert_eq!(error["message"], "Invalid Field: 'keyword'.");
}

#[test]
fn a_rejected_request_exits_4() {
    let server = server_with(not_found());

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x"]);

    assert_eq!(ran.code, 4);
    assert_eq!(ran.error()["api_code"], 40400);
    assert_eq!(ran.stdout, "");
}

/// A server that answers the first `times` requests with `failure`, and every later one
/// with one successful SERP task.
fn server_failing(times: u64, failure: ResponseTemplate) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(failure)
            .up_to_n_times(times)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(any())
            .respond_with(ok(tasks(&[(20000, "Ok.", 0.002, serp_result())])))
            .mount(&server)
            .await;
        server
    })
}

#[test]
fn a_failure_that_passes_is_retried_and_the_call_succeeds() {
    let internal =
        ResponseTemplate::new(500).set_body_json(status_envelope(50000, "Internal Error."));
    let limited = ok(status_envelope(40202, "Rate limit per minute reached."));
    for failure in [internal, limited] {
        let server = server_failing(2, failure);

        let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x"]);

        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert_eq!(ran.json(), serp_result());
        assert_eq!(requests(&server).len(), 3);
    }
}

#[test]
fn a_rate_limit_still_hit_after_three_retries_exits_8_saying_a_later_retry_may_help() {
    for code in [40202, 40209] {
        let server = server_with(ok(status_envelope(code, "Rate limit reached.")));

        let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x"]);
        let error = ran.error();

        assert_eq!(ran.code, 8, "{}", ran.stderr);
        assert_eq!(ran.stdout, "");
        assert_eq!(error["kind"], "network");
        assert_eq!(error["api_code"], code);
        assert_eq!(error["retryable"], true);
        let hint = error["hint"].as_str().unwrap();
        assert!(hint.contains("Retrying later may help"), "{hint}");
        assert_eq!(
            requests(&server).len(),
            4,
            "the first attempt and three retries"
        );
    }
}

#[test]
fn a_temporary_failure_still_there_after_three_retries_exits_8() {
    let internal =
        ResponseTemplate::new(500).set_body_json(status_envelope(50000, "Internal Error."));
    let server = server_with(internal);

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x"]);
    let error = ran.error();

    assert_eq!(ran.code, 8, "{}", ran.stderr);
    assert_eq!(
        (error["kind"].as_str(), error["api_code"].as_u64()),
        (Some("network"), Some(50000))
    );
    assert_eq!(error["retryable"], true);
    assert_eq!(requests(&server).len(), 4);
}

#[test]
fn an_invalid_field_is_sent_once() {
    let server = server_with(ok(status_envelope(40501, "Invalid Field: 'keyword'.")));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x"]);

    assert_eq!(ran.code, 4, "{}", ran.stderr);
    assert_eq!(ran.error()["retryable"], false);
    assert_eq!(requests(&server).len(), 1);
}

#[test]
fn some_tasks_failing_prints_the_others_and_exits_5() {
    let answer = tasks(&[
        (20000, "Ok.", 0.002, serp_result()),
        (40501, "Invalid Field: 'keyword'.", 0.0, Value::Null),
    ]);
    let server = server_with(ok(answer));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "--data", "[{},{}]"]);
    let error = ran.last_error();

    assert_eq!(ran.code, 5);
    assert_eq!(ran.json(), serp_result());
    assert_eq!(error["kind"], "partial_failure");
    assert_eq!(error["api_code"], 40501);
}

#[test]
fn a_filter_that_fails_on_the_answer_still_leaves_the_summary_and_the_task_failure() {
    let answer = tasks(&[
        (20000, "Ok.", 0.002, serp_result()),
        (40501, "Invalid Field: 'keyword'.", 0.0, Value::Null),
    ]);
    let server = server_with(ok(answer));

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        LIVE,
        "--data",
        "[{},{}]",
        "--jq",
        "error(\"boom\")",
    ]);
    let error = ran.last_error();

    assert_eq!(ran.code, 5, "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert!(ran.stderr.contains("2 tasks, 1 failed"), "{}", ran.stderr);
    assert!(ran.stderr.contains("boom"), "{}", ran.stderr);
    assert_eq!(error["kind"], "partial_failure");
}

#[test]
fn a_path_value_cannot_be_empty() {
    let ran = Dfs::new().run(&[
        "api",
        "serp/google/organic/task_get/advanced/{id}",
        "id=",
        "--dry-run",
    ]);

    assert_eq!(ran.code, 2);
    assert!(ran.error()["message"].as_str().unwrap().contains("{id}"));
}

#[test]
fn query_parameters_join_a_query_the_path_already_has() {
    let request = dry_run(&["api", "not/known?x=1", "y=2", "--method", "get"]);

    assert_eq!(request["path"], "/v3/not/known?x=1&y=2");
}

#[test]
fn without_credentials_the_call_exits_3_and_sends_nothing() {
    let server = serp_server();

    let ran = Dfs::new().server(&server).run(&["api", LIVE, "keyword=x"]);

    assert_eq!(ran.code, 3);
    assert_eq!(ran.error()["kind"], "credentials");
    assert!(requests(&server).is_empty());
}

// ---------------------------------------------------------------- sandbox

/// What `dfs` prints for these arguments with `--dry-run`: the request it would send.
fn dry_run(arguments: &[&str]) -> Value {
    let mut arguments = arguments.to_vec();
    arguments.push("--dry-run");
    Dfs::new().run_ok(&arguments).json()
}

#[test]
fn sandbox_sends_requests_to_the_sandbox_host() {
    assert_eq!(
        dry_run(&["--sandbox", "api", LIVE, "--full"])["url"],
        format!("https://sandbox.dataforseo.com{LIVE_PATH}")
    );
    assert_eq!(
        dry_run(&["api", LIVE, "--sandbox", "--full"])["url"],
        format!("https://sandbox.dataforseo.com{LIVE_PATH}")
    );
    assert_eq!(
        dry_run(&["api", LIVE, "--full"])["url"],
        format!("https://api.dataforseo.com{LIVE_PATH}")
    );
}

// ------------------------------------------------- paths outside the catalogue

const UNKNOWN: &str = "serp/not/a/real/path";
const UNKNOWN_PATH: &str = "/v3/serp/not/a/real/path";

#[test]
fn a_path_outside_the_catalogue_is_sent_as_given_with_a_warning() {
    let server = serp_server();

    let ran =
        Dfs::signed_in_at(&server).run(&["api", UNKNOWN, "keywrd=x", "depth=20", "flag=true"]);
    let warning = ran.stderr.lines().next().unwrap();

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        warning.starts_with(&format!("warning: {UNKNOWN} is not in the catalogue")),
        "{warning}"
    );
    let (method, path, query, body) = sent(&server);
    assert_eq!(
        (method.as_str(), path.as_str(), query),
        ("POST", UNKNOWN_PATH, None)
    );
    assert_eq!(
        body,
        Some(json!([{"keywrd": "x", "depth": 20, "flag": true}]))
    );
}

#[test]
fn a_path_outside_the_catalogue_without_parameters_is_a_get() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", UNKNOWN]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let (method, path, _, body) = sent(&server);
    assert_eq!(
        (method.as_str(), path.as_str(), body),
        ("GET", UNKNOWN_PATH, None)
    );
}

#[test]
fn a_path_outside_the_catalogue_reports_the_apis_rejection() {
    let server = server_with(not_found());

    let ran = Dfs::signed_in_at(&server).run(&["api", UNKNOWN]);

    assert_eq!(ran.code, 4);
    assert!(ran.stderr.starts_with("warning: "), "{}", ran.stderr);
    assert!(ran.stderr.contains("\"api_code\":40400"), "{}", ran.stderr);
}

#[test]
fn the_method_flag_overrides_the_method() {
    for (arguments, method, query, body) in [
        (
            &["api", UNKNOWN, "id=a b", "--method", "GET"][..],
            "GET",
            Some("id=a%20b"),
            None,
        ),
        (
            &["api", UNKNOWN, "--method", "post"],
            "POST",
            None,
            Some(json!([{}])),
        ),
        (
            &["api", "appendix/user_data", "--method", "post"],
            "POST",
            None,
            Some(json!([{}])),
        ),
    ] {
        let server = serp_server();
        let ran = Dfs::signed_in_at(&server).run(arguments);

        assert_eq!(ran.code, 0, "{arguments:?}: {}", ran.stderr);
        let (sent_method, _, sent_query, sent_body) = sent(&server);
        assert_eq!(sent_method, method, "{arguments:?}");
        assert_eq!(sent_query.as_deref(), query, "{arguments:?}");
        assert_eq!(sent_body, body, "{arguments:?}");
    }
}

#[test]
fn a_get_with_a_body_is_a_usage_error() {
    let server = serp_server();

    for arguments in [
        &["api", UNKNOWN, "--method", "get", "--data", "[{}]"][..],
        &["api", LIVE, "keyword=x", "--method", "get"],
        &["api", LIVE, "--method", "put"],
    ] {
        let ran = Dfs::signed_in_at(&server).run(arguments);
        assert_eq!(ran.code, 2, "{arguments:?}: {}", ran.stderr);
    }
    assert!(requests(&server).is_empty());
}

#[test]
fn a_mistyped_catalogue_path_is_warned_about_with_the_nearest_path() {
    let ran = Dfs::new().run(&["api", "serp/google/organik/live/advanced", "--dry-run"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stderr.contains(&format!("(did you mean {LIVE}?)")),
        "{}",
        ran.stderr
    );
}

// ---------------------------------------------------------------- dry run

#[test]
fn dry_run_prints_the_request_without_credentials_and_sends_nothing() {
    let server = serp_server();

    let ran = Dfs::new().server(&server).run(&[
        "api",
        LIVE,
        "keyword=test",
        "location_code=2840",
        "--dry-run",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.json(),
        json!({
            "method": "POST",
            "path": LIVE_AI,
            "url": format!("{}{LIVE_AI}", server.uri()),
            "body": [{"keyword": "test", "location_code": 2840}],
        })
    );
    assert_eq!(ran.stderr, "");
    assert!(requests(&server).is_empty());
}

#[test]
fn dry_run_shows_the_sandbox_host_and_a_get_without_a_body() {
    let ran = Dfs::new().run(&["--sandbox", "api", "appendix/user_data", "--dry-run"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.json(),
        json!({
            "method": "GET",
            "path": "/v3/appendix/user_data",
            "url": "https://sandbox.dataforseo.com/v3/appendix/user_data",
            "body": null,
        })
    );
}

#[test]
fn dry_run_still_checks_the_parameters() {
    let ran = Dfs::new().run(&["api", LIVE, "location_code=abc", "--dry-run"]);

    assert_eq!(ran.code, 2);
    assert_eq!(ran.stdout, "");
}

// -------------------------------------------------------- trimmed response

/// The path `dfs api <path>` would request, with these extra arguments.
fn requested_path(path: &str, extra: &[&str]) -> String {
    let arguments = [&["api", path][..], extra].concat();
    dry_run(&arguments)["path"].as_str().unwrap().to_owned()
}

#[test]
fn a_path_written_with_the_trimmed_suffix_is_checked_and_not_suffixed_twice() {
    let ran = Dfs::new().run_ok(&["api", &format!("{LIVE}.ai"), "keyword=x", "--dry-run"]);
    assert_eq!(ran.stderr, "", "the catalogue knows the path");
    assert_eq!(ran.json()["path"], LIVE_AI);

    let task = "serp/google/organic/task_get/advanced/0123-abcd.ai";
    assert_eq!(
        requested_path(task, &[]),
        "/v3/serp/google/organic/task_get/advanced/0123-abcd.ai"
    );
    assert_eq!(
        requested_path(&format!("{LIVE}.ai"), &["keyword=x", "--full"]),
        LIVE_AI,
        "the path asks for the trimmed response"
    );
}

#[test]
fn live_and_task_result_calls_request_the_trimmed_response() {
    assert_eq!(requested_path(LIVE, &[]), LIVE_AI);
    assert_eq!(
        requested_path(
            "dataforseo_labs/google/ranked_keywords/live",
            &["target=example.com"]
        ),
        "/v3/dataforseo_labs/google/ranked_keywords/live.ai"
    );
    assert_eq!(
        requested_path("serp/google/organic/task_get/advanced/0123-abcd", &[]),
        "/v3/serp/google/organic/task_get/advanced/0123-abcd.ai"
    );
}

#[test]
fn full_requests_the_plain_path() {
    assert_eq!(requested_path(LIVE, &["--full"]), LIVE_PATH);
    assert_eq!(
        requested_path(
            "serp/google/organic/task_get/advanced/0123-abcd",
            &["--full"]
        ),
        "/v3/serp/google/organic/task_get/advanced/0123-abcd"
    );
}

#[test]
fn other_kinds_and_the_appendix_never_get_the_suffix() {
    for path in [
        "serp/google/organic/task_post",
        "serp/google/organic/tasks_ready",
        "serp/google/locations",
        "appendix/user_data",
        UNKNOWN,
    ] {
        assert_eq!(requested_path(path, &[]), format!("/v3/{path}"), "{path}");
    }
}

#[test]
fn the_help_of_full_says_limit_and_depth_default_to_10() {
    let ran = Dfs::new().run(&["api", "--help"]);
    let help = ran.stdout.split_whitespace().collect::<Vec<_>>().join(" ");

    assert_eq!(ran.code, 0);
    assert!(
        help.contains("limit and depth default to 10"),
        "{}",
        ran.stdout
    );
}

/// A trimmed response: one task's status and items, without an envelope or a cost.
fn trimmed_answer() -> Value {
    json!({
        "id": "12191545-1535-0216-0000-46b7d9f7e8f4",
        "status_code": 20000,
        "status_message": "Ok.",
        "items": [
            {"type": "organic", "rank_absolute": 1, "url": "https://www.rust-lang.org/"},
            {"type": "organic", "rank_absolute": 2, "url": "https://rust-cli.github.io/book/"},
        ],
    })
}

#[test]
fn a_trimmed_response_prints_its_result_without_the_service_fields() {
    let server = server_with(ok(trimmed_answer()));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=rust cli"]);
    let summary = ran.stderr.trim_end();

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), json!([{"items": trimmed_answer()["items"]}]));
    assert!(
        summary.starts_with("20000 Ok. · 1 task · 2 items · no cost reported · "),
        "{summary}"
    );
}

#[test]
fn raw_prints_a_trimmed_response_as_it_was_sent() {
    let server = server_with(ok(trimmed_answer()));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=rust cli", "--raw"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), trimmed_answer());
}

#[test]
fn raw_with_full_prints_the_complete_envelope() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=rust cli", "--raw", "--full"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json()["tasks"][0]["result"], serp_result());
    let (_, path, _, _) = sent(&server);
    assert_eq!(path, LIVE_PATH);
}

#[test]
fn a_trimmed_response_with_no_search_results_prints_an_empty_result_and_exits_0() {
    let server = server_with(ok(no_results()));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=zzzqqq"]);
    let raw = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=zzzqqq", "--raw"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "[]\n");
    assert!(
        ran.stderr
            .starts_with("40102 No Search Results. · 1 task · 0 items"),
        "{}",
        ran.stderr
    );
    assert_eq!(raw.code, 0, "{}", raw.stderr);
    assert_eq!(raw.json(), no_results());
}

#[test]
fn a_trimmed_response_that_failed_exits_4() {
    let answer = json!({
        "id": "12191545-1535-0216-0000-46b7d9f7e8f4",
        "status_code": 40501,
        "status_message": "Invalid Field: 'keyword'.",
    });
    let server = server_with(ok(answer));

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x"]);

    assert_eq!(ran.code, 4);
    assert_eq!(ran.error()["api_code"], 40501);
    assert_eq!(ran.stdout, "");
}

// --------------------------------------------------------------- fields and jq

#[test]
fn fields_keep_the_named_keys_of_each_item() {
    let server = server_with(ok(trimmed_answer()));

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        LIVE,
        "keyword=rust cli",
        "--fields",
        "title,url,rank_absolute",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.json(),
        json!([
            {"title": null, "url": "https://www.rust-lang.org/", "rank_absolute": 1},
            {"title": null, "url": "https://rust-cli.github.io/book/", "rank_absolute": 2},
        ])
    );
}

#[test]
fn fields_reach_nested_values_by_dotted_path() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        LIVE,
        "keyword=rust cli",
        "--full",
        "--fields",
        "url,rank_changes.previous_rank_absolute",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.json(),
        json!([
            {"url": "https://www.rust-lang.org/", "rank_changes.previous_rank_absolute": null},
            {"url": "https://rust-cli.github.io/book/", "rank_changes.previous_rank_absolute": null},
        ])
    );
}

#[test]
fn jq_filters_the_result() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=rust cli", "--jq", "length"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "1\n");
}

#[test]
fn fields_are_applied_before_jq() {
    let server = server_with(ok(trimmed_answer()));

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        LIVE,
        "keyword=x",
        "--jq",
        "map(keys)",
        "--fields",
        "url",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), json!([["url"], ["url"]]));
}

#[test]
fn a_filter_with_several_outputs_prints_one_per_line() {
    let server = server_with(ok(trimmed_answer()));

    let ran =
        Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x", "--jq", ".[0].items[].url"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "\"https://www.rust-lang.org/\"\n\"https://rust-cli.github.io/book/\"\n"
    );
}

#[test]
fn an_invalid_jq_filter_exits_2_with_the_parsers_message_and_sends_nothing() {
    let server = serp_server();

    let ran = Dfs::signed_in_at(&server).run(&["api", LIVE, "keyword=x", "--jq", ".["]);
    let message = ran.error()["message"].as_str().unwrap().to_owned();

    assert_eq!(ran.code, 2);
    assert!(message.contains("expected closing bracket"), "{message}");
    assert!(requests(&server).is_empty());
}

#[test]
fn jq_runs_over_the_raw_response_and_the_dry_run() {
    let server = serp_server();
    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        LIVE,
        "keyword=x",
        "--full",
        "--raw",
        "--jq",
        ".tasks_count",
    ]);
    assert_eq!(ran.stdout, "1\n", "{}", ran.stderr);

    let ran = Dfs::new().run(&[
        "api",
        LIVE,
        "keyword=x",
        "--dry-run",
        "--jq",
        ".body[0].keyword",
    ]);
    assert_eq!(ran.stdout, "\"x\"\n", "{}", ran.stderr);
}

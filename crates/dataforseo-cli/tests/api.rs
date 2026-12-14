//! `dfs api`: the generic call, against a mock server.

mod support;

use clap::Parser;
use dataforseo_cli::cli::Cli;
use dataforseo_cli::env::Env;
use dataforseo_cli::shell::{Io, Shell};
use serde_json::{Value, json};
use support::{Dfs, envelope, ok, requests, server_with};
use wiremock::{MockServer, ResponseTemplate};

const LIVE: &str = "serp/google/organic/live/advanced";
const LIVE_PATH: &str = "/v3/serp/google/organic/live/advanced";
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

/// A response whose tasks are these `(status_code, status_message, cost, result)`.
fn tasks(tasks: &[(u32, &str, f64, Value)]) -> Value {
    let tasks: Vec<Value> = tasks
        .iter()
        .map(|(code, message, cost, result)| {
            json!({
                "id": "12191545-1535-0216-0000-46b7d9f7e8f4",
                "status_code": code,
                "status_message": message,
                "time": "0.5 sec.",
                "cost": cost,
                "result_count": 1,
                "path": ["v3", "serp", "google", "organic", "live", "advanced"],
                "data": {"api": "serp", "function": "live", "keyword": "rust cli"},
                "result": result,
            })
        })
        .collect();
    json!({
        "version": "0.1.20250101",
        "status_code": 20000,
        "status_message": "Ok.",
        "time": "0.6 sec.",
        "cost": 0.002,
        "tasks_count": tasks.len(),
        "tasks_error": 0,
        "tasks": tasks,
    })
}

/// A server answering every request with one successful SERP task.
fn serp_server() -> MockServer {
    server_with(ok(tasks(&[(20000, "Ok.", 0.002, serp_result())])))
}

/// Signed in by the environment and pointed at `server`.
fn dfs(server: &MockServer) -> Dfs {
    Dfs::new().signed_in_by_env().server(server)
}

/// The one request `server` received: method, path, query and JSON body.
fn sent(server: &MockServer) -> (String, String, Option<String>, Option<Value>) {
    let requests = requests(server);
    assert_eq!(requests.len(), 1, "one request is sent");
    let request = &requests[0];
    let body = (!request.body.is_empty())
        .then(|| serde_json::from_slice(&request.body).expect("the body is JSON"));
    (
        request.method.as_str().to_owned(),
        request.url.path().to_owned(),
        request.url.query().map(str::to_owned),
        body,
    )
}

// ------------------------------------------------------------ the request

#[test]
fn a_post_body_is_one_task_with_values_of_the_catalogues_types() {
    let server = serp_server();

    let ran = dfs(&server).run(&[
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

    let ran = dfs(&server).run(&["api", "appendix/user_data"]);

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

    let ran = dfs(&server).run(&["api", "serp/google/organic/task_get/advanced/0123-abcd"]);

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

    let ran = dfs(&server).run(&[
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

    let ran = dfs(&server).run(&["api", "serp/google/organic/task_get/advanced/{id}"]);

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
        let ran = dfs(&server)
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
        let ran = dfs(&server).run(arguments);
        assert_eq!(ran.code, 2, "{arguments:?}: {}", ran.stderr);
        assert_eq!(ran.error()["kind"], "usage", "{arguments:?}");
    }
    assert!(requests(&server).is_empty());
}

#[test]
fn a_value_of_the_wrong_type_names_the_parameter_and_its_type() {
    let server = serp_server();

    let ran = dfs(&server).run(&["api", LIVE, "keyword=x", "location_code=abc"]);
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

    let ran = dfs(&server).run(&["api", LIVE, "keywrd=x"]);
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

    let ran = dfs(&server).run(&["api", LIVE, "location_code=2840"]);

    assert_eq!(ran.code, 4, "{}", ran.stderr);
    let (_, _, _, body) = sent(&server);
    assert_eq!(body, Some(json!([{"location_code": 2840}])));
}

// ------------------------------------------------------------- the output

#[test]
fn stdout_is_the_result_payload_alone() {
    let server = serp_server();

    let ran = dfs(&server).run(&["api", LIVE, "keyword=rust cli"]);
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

    let ran = dfs(&server).run(&["api", LIVE, "keyword=rust cli"]);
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

    let ran = dfs(&server).run(&["api", LIVE, "keyword=rust cli", "--raw"]);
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

    let ran = dfs(&server).run(&["api", LIVE, "keyword=zzzqqq"]);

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

    let ran = dfs(&server).run(&["api", LIVE, "--data", "[{},{}]"]);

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

    let ran = dfs(&server).run(&["api", LIVE]);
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
    let answer = ResponseTemplate::new(404).set_body_json(json!({
        "version": "0.1.20250101",
        "status_code": 40400,
        "status_message": "Not Found.",
        "time": "0 sec.",
        "cost": 0,
        "tasks_count": 0,
        "tasks_error": 0,
        "tasks": null,
    }));
    let server = server_with(answer);

    let ran = dfs(&server).run(&["api", LIVE, "keyword=x"]);

    assert_eq!(ran.code, 4);
    assert_eq!(ran.error()["api_code"], 40400);
    assert_eq!(ran.stdout, "");
}

#[test]
fn some_tasks_failing_prints_the_others_and_exits_5() {
    let answer = tasks(&[
        (20000, "Ok.", 0.002, serp_result()),
        (40501, "Invalid Field: 'keyword'.", 0.0, Value::Null),
    ]);
    let server = server_with(ok(answer));

    let ran = dfs(&server).run(&["api", LIVE, "--data", "[{},{}]"]);
    let error: Value = serde_json::from_str(ran.stderr.lines().last().unwrap()).unwrap();

    assert_eq!(ran.code, 5);
    assert_eq!(ran.json(), serp_result());
    assert_eq!(error["kind"], "partial_failure");
    assert_eq!(error["api_code"], 40501);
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

/// The base URL of the client a command gets, with these global flags.
fn base_url_with(arguments: &[&str]) -> String {
    let io = Io {
        stdin: Box::new(std::io::empty()),
        stdout: Box::new(std::io::sink()),
        stderr: Box::new(std::io::sink()),
        stdin_is_terminal: false,
        stdout_is_terminal: false,
        stderr_is_terminal: false,
        no_color: false,
        env: Env::new(),
    };
    let mut shell = Shell::new(io);
    let cli = Cli::try_parse_from(std::iter::once("dfs").chain(arguments.iter().copied()))
        .expect("the arguments parse");
    shell.set_options(cli.global);
    let client = shell.client("login", "password").build().expect("a client");
    client.url(LIVE)
}

#[test]
fn sandbox_sends_requests_to_the_sandbox_host() {
    assert_eq!(
        base_url_with(&["--sandbox", "api", LIVE]),
        format!("https://sandbox.dataforseo.com{LIVE_PATH}")
    );
    assert_eq!(
        base_url_with(&["api", LIVE, "--sandbox"]),
        format!("https://sandbox.dataforseo.com{LIVE_PATH}")
    );
    assert_eq!(
        base_url_with(&["api", LIVE]),
        format!("https://api.dataforseo.com{LIVE_PATH}")
    );
}

// ------------------------------------------------- paths outside the catalogue

const UNKNOWN: &str = "serp/not/a/real/path";
const UNKNOWN_PATH: &str = "/v3/serp/not/a/real/path";

#[test]
fn a_path_outside_the_catalogue_is_sent_as_given_with_a_warning() {
    let server = serp_server();

    let ran = dfs(&server).run(&["api", UNKNOWN, "keywrd=x", "depth=20", "flag=true"]);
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

    let ran = dfs(&server).run(&["api", UNKNOWN]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let (method, path, _, body) = sent(&server);
    assert_eq!(
        (method.as_str(), path.as_str(), body),
        ("GET", UNKNOWN_PATH, None)
    );
}

#[test]
fn a_path_outside_the_catalogue_reports_the_apis_rejection() {
    let answer = ResponseTemplate::new(404).set_body_json(json!({
        "version": "0.1.20250101",
        "status_code": 40400,
        "status_message": "Not Found.",
        "time": "0 sec.",
        "cost": 0,
        "tasks_count": 0,
        "tasks_error": 0,
        "tasks": null,
    }));
    let server = server_with(answer);

    let ran = dfs(&server).run(&["api", UNKNOWN]);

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
        let ran = dfs(&server).run(arguments);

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
        let ran = dfs(&server).run(arguments);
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

/// The path `dfs api <path> --dry-run` would request, with these extra arguments.
fn requested_path(path: &str, extra: &[&str]) -> String {
    let mut arguments = vec!["api", path, "--dry-run"];
    arguments.extend_from_slice(extra);
    let ran = Dfs::new().run(&arguments);
    assert_eq!(ran.code, 0, "{arguments:?}: {}", ran.stderr);
    ran.json()["path"].as_str().unwrap().to_owned()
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

    let ran = dfs(&server).run(&["api", LIVE, "keyword=rust cli"]);
    let summary = ran.stderr.trim_end();

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), json!([{"items": trimmed_answer()["items"]}]));
    assert!(
        summary.starts_with("20000 Ok. · 1 task · 2 items · cost not in the trimmed response · "),
        "{summary}"
    );
}

#[test]
fn raw_prints_a_trimmed_response_as_it_was_sent() {
    let server = server_with(ok(trimmed_answer()));

    let ran = dfs(&server).run(&["api", LIVE, "keyword=rust cli", "--raw"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json(), trimmed_answer());
}

#[test]
fn raw_with_full_prints_the_complete_envelope() {
    let server = serp_server();

    let ran = dfs(&server).run(&["api", LIVE, "keyword=rust cli", "--raw", "--full"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.json()["tasks"][0]["result"], serp_result());
    let (_, path, _, _) = sent(&server);
    assert_eq!(path, LIVE_PATH);
}

#[test]
fn a_trimmed_response_with_no_search_results_prints_an_empty_result_and_exits_0() {
    let answer = json!({
        "id": "12191545-1535-0216-0000-46b7d9f7e8f4",
        "status_code": 40102,
        "status_message": "No Search Results.",
    });
    let server = server_with(ok(answer));

    let ran = dfs(&server).run(&["api", LIVE, "keyword=zzzqqq"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "[]\n");
    assert!(
        ran.stderr
            .starts_with("40102 No Search Results. · 1 task · 0 items"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_trimmed_response_that_failed_exits_4() {
    let answer = json!({
        "id": "12191545-1535-0216-0000-46b7d9f7e8f4",
        "status_code": 40501,
        "status_message": "Invalid Field: 'keyword'.",
    });
    let server = server_with(ok(answer));

    let ran = dfs(&server).run(&["api", LIVE, "keyword=x"]);

    assert_eq!(ran.code, 4);
    assert_eq!(ran.error()["api_code"], 40501);
    assert_eq!(ran.stdout, "");
}

// --------------------------------------------------------------- fields and jq

#[test]
fn fields_keep_the_named_keys_of_each_item() {
    let server = server_with(ok(trimmed_answer()));

    let ran = dfs(&server).run(&[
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

    let ran = dfs(&server).run(&[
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

    let ran = dfs(&server).run(&["api", LIVE, "keyword=rust cli", "--jq", "length"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "1\n");
}

#[test]
fn fields_are_applied_before_jq() {
    let server = server_with(ok(trimmed_answer()));

    let ran = dfs(&server).run(&[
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

    let ran = dfs(&server).run(&["api", LIVE, "keyword=x", "--jq", ".[0].items[].url"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "\"https://www.rust-lang.org/\"\n\"https://rust-cli.github.io/book/\"\n"
    );
}

#[test]
fn an_invalid_jq_filter_exits_2_with_the_parsers_message_and_sends_nothing() {
    let server = serp_server();

    let ran = dfs(&server).run(&["api", LIVE, "keyword=x", "--jq", ".["]);
    let message = ran.error()["message"].as_str().unwrap().to_owned();

    assert_eq!(ran.code, 2);
    assert!(message.contains("expected closing bracket"), "{message}");
    assert!(requests(&server).is_empty());
}

#[test]
fn jq_runs_over_the_raw_response_and_the_dry_run() {
    let server = serp_server();
    let ran = dfs(&server).run(&[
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

//! Mocked-HTTP tests for the client.
//!
//! Every request goes to a local wiremock server on 127.0.0.1 (or to a closed local port).
//! Nothing here contacts DataForSEO or spends money.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dataforseo_client::{
    Client, ClientBuilder, Error, ErrorKind, Event, Host, Method, RetryPolicy, USER_AGENT,
};
use serde_json::{Value, json};
use wiremock::matchers::{any, body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const LOGIN: &str = "test-login@example.com";
const PASSWORD: &str = "s3cret-T3st-Pa55";
/// `base64("test-login@example.com:s3cret-T3st-Pa55")`, computed outside Rust.
const AUTH_TOKEN: &str = "dGVzdC1sb2dpbkBleGFtcGxlLmNvbTpzM2NyZXQtVDNzdC1QYTU1";
const LIVE: &str = "serp/google/organic/live/advanced";
const LIVE_PATH: &str = "/v3/serp/google/organic/live/advanced";

/// The default number of retries, a millisecond apart, so that a test of a failure the
/// client retries takes no time.
const FAST_RETRIES: RetryPolicy = RetryPolicy::new(3, Duration::from_millis(1));

fn builder(base_url: &str) -> ClientBuilder {
    Client::builder(LOGIN, PASSWORD)
        .base_url(base_url)
        .retry_policy(FAST_RETRIES)
}

fn client_at(base_url: &str) -> Client {
    builder(base_url).build().expect("the client builds")
}

fn client(server: &MockServer) -> Client {
    client_at(&server.uri())
}

fn task(id: &str, code: u32, message: &str, cost: Value, result: Value) -> Value {
    json!({
        "id": id,
        "status_code": code,
        "status_message": message,
        "time": "0.1 sec.",
        "cost": cost,
        "result_count": result.as_array().map_or(0, Vec::len),
        "path": ["v3", "serp", "google", "organic", "live", "advanced"],
        "data": { "api": "serp", "function": "live", "keyword": id },
        "result": result,
    })
}

fn ok_task(id: &str, cost: f64) -> Value {
    task(
        id,
        20000,
        "Ok.",
        json!(cost),
        json!([{ "keyword": id, "items_count": 1, "items": [{ "type": "organic", "rank_absolute": 1 }] }]),
    )
}

fn failed_task(id: &str, code: u32, message: &str) -> Value {
    task(id, code, message, json!(0), Value::Null)
}

fn envelope(tasks: Vec<Value>) -> Value {
    let cost: f64 = tasks.iter().filter_map(|t| t["cost"].as_f64()).sum();
    let errors = tasks
        .iter()
        .filter(|t| t["status_code"].as_u64().is_some_and(|code| code >= 40000))
        .count();
    json!({
        "version": "0.1.20250101",
        "status_code": 20000,
        "status_message": "Ok.",
        "time": "0.2 sec.",
        "cost": cost,
        "tasks_count": tasks.len(),
        "tasks_error": errors,
        "tasks": tasks,
    })
}

fn status_envelope(code: u32, message: &str) -> Value {
    json!({
        "version": "0.1.20250101",
        "status_code": code,
        "status_message": message,
        "time": "0 sec.",
        "cost": 0,
        "tasks_count": 0,
        "tasks_error": 0,
        "tasks": null,
    })
}

/// A server that gives every request this answer.
async fn server_with(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any()).respond_with(answer).mount(&server).await;
    server
}

/// A server that answers every request with this status and JSON body.
async fn server_answering(status: u16, body: Value) -> MockServer {
    server_with(ResponseTemplate::new(status).set_body_json(body)).await
}

/// A server that answers every request with this status and a raw body.
async fn server_answering_raw(status: u16, body: &str, mime: &str) -> MockServer {
    server_with(ResponseTemplate::new(status).set_body_raw(body, mime)).await
}

/// The error a call to `base_url` fails with.
async fn error_at(base_url: &str) -> Error {
    client_at(base_url)
        .get("appendix/user_data")
        .await
        .expect_err("the call fails")
}

async fn error_of(server: &MockServer) -> Error {
    error_at(&server.uri()).await
}

/// A base URL with nothing listening on it.
fn closed_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    format!("http://{}", listener.local_addr().expect("local address"))
}

#[tokio::test]
async fn post_carries_basic_auth_user_agent_and_json_body() {
    let server = MockServer::start().await;
    let body = json!([{ "keyword": "rust cli", "location_code": 2840, "language_code": "en" }]);
    Mock::given(method("POST"))
        .and(path(LIVE_PATH))
        .and(header(
            "authorization",
            format!("Basic {AUTH_TOKEN}").as_str(),
        ))
        .and(header("user-agent", USER_AGENT))
        .and(header("content-type", "application/json"))
        .and(body_json(&body))
        .respond_with(ResponseTemplate::new(200).set_body_json(envelope(vec![ok_task("a", 0.002)])))
        .expect(1)
        .mount(&server)
        .await;

    let response = client(&server)
        .post(LIVE, &body)
        .await
        .expect("the call succeeds");

    assert_eq!(response.status_code(), 20000);
    assert_eq!(
        USER_AGENT,
        format!("dataforseo-cli/{}", env!("CARGO_PKG_VERSION"))
    );
}

#[tokio::test]
async fn get_is_sent_without_a_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v3/appendix/user_data"))
        .and(header(
            "authorization",
            format!("Basic {AUTH_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(envelope(vec![ok_task("a", 0.0)])))
        .expect(1)
        .mount(&server)
        .await;

    client(&server)
        .request(Method::Get, "appendix/user_data", None)
        .await
        .expect("the call succeeds");

    let requests = server
        .received_requests()
        .await
        .expect("requests are recorded");
    assert!(requests[0].body.is_empty());
    assert!(requests[0].headers.get("content-type").is_none());
}

#[tokio::test]
async fn every_path_form_reaches_the_same_endpoint() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(LIVE_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(envelope(vec![ok_task("a", 0.0)])))
        .expect(4)
        .mount(&server)
        .await;
    let client = client(&server);

    for form in [
        LIVE,
        "/serp/google/organic/live/advanced",
        "v3/serp/google/organic/live/advanced",
        LIVE_PATH,
    ] {
        client
            .post(form, &json!([{}]))
            .await
            .expect("the call succeeds");
    }
}

#[test]
fn host_setting_selects_the_production_or_sandbox_url() {
    let production = Client::new(LOGIN, PASSWORD, Host::Production).expect("the client builds");
    assert_eq!(production.host(), Host::Production);
    assert_eq!(production.base_url(), "https://api.dataforseo.com");
    assert_eq!(
        production.url(LIVE),
        "https://api.dataforseo.com/v3/serp/google/organic/live/advanced"
    );

    let sandbox = Client::new(LOGIN, PASSWORD, Host::Sandbox).expect("the client builds");
    assert_eq!(sandbox.host(), Host::Sandbox);
    assert_eq!(sandbox.base_url(), "https://sandbox.dataforseo.com");
    assert_eq!(
        sandbox.url(LIVE_PATH),
        "https://sandbox.dataforseo.com/v3/serp/google/organic/live/advanced"
    );

    let default = Client::builder(LOGIN, PASSWORD)
        .build()
        .expect("the client builds");
    assert_eq!(default.base_url(), "https://api.dataforseo.com");

    let overridden = Client::builder(LOGIN, PASSWORD)
        .host(Host::Sandbox)
        .base_url("http://127.0.0.1:9999/")
        .build()
        .expect("the client builds");
    assert_eq!(
        overridden.url("appendix/user_data"),
        "http://127.0.0.1:9999/v3/appendix/user_data"
    );
}

#[test]
fn client_results_and_request_futures_can_cross_threads() {
    fn send_sync<T: Send + Sync>() {}
    fn send<T: Send>(_: &T) {}
    send_sync::<Client>();
    send_sync::<dataforseo_client::Response>();
    send_sync::<dataforseo_client::Task>();
    send_sync::<Error>();
    let client = Client::new(LOGIN, PASSWORD, Host::Sandbox).expect("the client builds");
    let body = json!([{}]);
    // Built, never polled: nothing is sent.
    send(&client.request(Method::Post, LIVE, Some(&body)));
}

#[tokio::test]
async fn success_wrapping_a_failed_task_is_a_task_failure() {
    let server = server_answering(
        200,
        envelope(vec![failed_task("bad", 40501, "Invalid Field: 'keyword'.")]),
    )
    .await;

    let response = client(&server)
        .post(LIVE, &json!([{}]))
        .await
        .expect("the envelope is accepted");

    assert_eq!(response.status_code(), 20000);
    assert!(!response.all_succeeded());
    let task = &response.tasks()[0];
    assert!(!task.is_success());
    assert_eq!(task.status_code(), Some(40501));
    let error = task.error().expect("the failed task carries an error");
    assert_eq!(error.kind(), ErrorKind::ApiRejection);
    assert_eq!(error.api_code(), Some(40501));
    assert_eq!(error.message(), "Invalid Field: 'keyword'.");

    let checked = response.check().expect_err("a failed task fails the check");
    assert_eq!(checked.kind(), ErrorKind::ApiRejection);
    assert_eq!(checked.api_code(), Some(40501));
    assert!(response.into_checked().is_err());
}

#[tokio::test]
async fn mixed_batch_keeps_its_successful_tasks() {
    let server = server_answering(
        200,
        envelope(vec![
            ok_task("first", 0.002),
            failed_task("second", 40501, "Invalid Field: 'keyword'."),
            task("third", 20100, "Task Created.", json!(0.0006), Value::Null),
        ]),
    )
    .await;

    let response = client(&server)
        .post(LIVE, &json!([{}, {}, {}]))
        .await
        .expect("the envelope is accepted");

    let succeeded: Vec<_> = response.successful_tasks().filter_map(|t| t.id()).collect();
    let failed: Vec<_> = response.failed_tasks().filter_map(|t| t.id()).collect();
    assert_eq!(succeeded, ["first", "third"]);
    assert_eq!(failed, ["second"]);
    assert_eq!(
        response.tasks()[0].result()[0]["items"][0]["rank_absolute"],
        1
    );
    assert_eq!(
        response.check().expect_err("one task failed").api_code(),
        Some(40501)
    );

    let tasks = response.into_tasks();
    assert_eq!(tasks.len(), 3);
    assert!(tasks[2].is_success());
}

#[tokio::test]
async fn http_401_with_code_40100_is_credentials() {
    let server = server_answering(
        401,
        status_envelope(40100, "You are not authorized to access this resource."),
    )
    .await;

    let error = error_of(&server).await;

    assert_eq!(error.kind(), ErrorKind::Credentials);
    assert_eq!(error.api_code(), Some(40100));
    assert_eq!(error.http_status(), Some(401));
    assert_eq!(
        error.message(),
        "You are not authorized to access this resource."
    );
}

#[tokio::test]
async fn http_401_without_an_envelope_is_credentials() {
    let server = server_answering_raw(401, "Unauthorized", "text/plain").await;

    let error = error_of(&server).await;

    assert_eq!(error.kind(), ErrorKind::Credentials);
    assert_eq!(error.api_code(), None);
    assert_eq!(error.http_status(), Some(401));
}

#[tokio::test]
async fn code_40100_is_credentials_at_either_level() {
    let server = server_answering(200, status_envelope(40100, "Not authorized.")).await;
    let error = error_of(&server).await;
    assert_eq!(error.kind(), ErrorKind::Credentials);
    assert_eq!(error.api_code(), Some(40100));

    let server = server_answering(
        200,
        envelope(vec![failed_task("t", 40100, "Not authorized.")]),
    )
    .await;
    let response = client(&server)
        .get("appendix/user_data")
        .await
        .expect("the envelope is accepted");
    let error = response.tasks()[0].error().expect("the task failed");
    assert_eq!(error.kind(), ErrorKind::Credentials);
    assert_eq!(error.api_code(), Some(40100));
}

#[tokio::test]
async fn other_failure_codes_at_the_top_level_are_api_rejections() {
    for (status, code, message) in [
        (402, 40200, "Payment Required."),
        (404, 40400, "Not Found."),
        (500, 50000, "Internal Error."),
        (200, 40209, "Too many requests."),
        (200, 40501, "Invalid Field: 'keyword'."),
    ] {
        let server = server_answering(status, status_envelope(code, message)).await;

        let error = error_of(&server).await;

        assert_eq!(error.kind(), ErrorKind::ApiRejection, "{code}");
        assert_eq!(error.api_code(), Some(code));
        assert_eq!(error.http_status(), Some(status));
        assert_eq!(error.message(), message);
        assert!(error.to_string().contains(&code.to_string()));
    }
}

#[tokio::test]
async fn connection_failure_is_network() {
    let error = error_at(&closed_url()).await;

    assert_eq!(error.kind(), ErrorKind::Network);
    assert_eq!(error.api_code(), None);
    assert_eq!(error.http_status(), None);
    assert!(!error.message().is_empty());
}

#[tokio::test]
async fn timeout_is_network() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(envelope(vec![]))
                .set_delay(Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let client = builder(&server.uri())
        .timeout(Duration::from_millis(200))
        .build()
        .expect("the client builds");

    let error = client
        .get("appendix/user_data")
        .await
        .expect_err("the call times out");

    assert_eq!(error.kind(), ErrorKind::Network);
}

#[tokio::test]
async fn cost_is_per_task_and_summed() {
    let server = server_answering(
        200,
        envelope(vec![
            ok_task("a", 0.0025),
            ok_task("b", 0.0006),
            task("c", 20000, "Ok.", Value::Null, json!([])),
        ]),
    )
    .await;

    let response = client(&server)
        .post(LIVE, &json!([{}, {}, {}]))
        .await
        .expect("the call succeeds");

    let costs: Vec<Option<f64>> = response.tasks().iter().map(|t| t.cost()).collect();
    assert_eq!(costs, [Some(0.0025), Some(0.0006), None]);
    let total = response.total_cost().expect("the tasks report their cost");
    assert!((total - 0.0031).abs() < 1e-12);
}

#[tokio::test]
async fn a_trimmed_response_is_one_task_and_comes_back_as_it_was_sent() {
    let body = json!({
        "id": "t1",
        "status_code": 20000,
        "status_message": "Ok.",
        "keyword": "rust",
        "items": [{"rank": 1}],
    });
    let server = server_answering(200, body.clone()).await;

    let response = client(&server)
        .get(&format!("{LIVE}.ai"))
        .await
        .expect("the call succeeds");

    assert_eq!(response.tasks().len(), 1);
    let task = &response.tasks()[0];
    assert!(task.is_success());
    assert_eq!(task.id(), Some("t1"));
    assert_eq!(
        task.result().to_string(),
        json!([{"keyword": "rust", "items": [{"rank": 1}]}]).to_string()
    );
    assert_eq!(response.status_message(), "Ok.");
    assert_eq!(response.total_cost(), None);
    // As sent, in the order sent: `Value` equality alone would not see the order.
    assert_eq!(response.into_raw().to_string(), body.to_string());
}

#[tokio::test]
async fn a_trimmed_search_with_no_results_succeeds_with_no_result() {
    let body = json!({"id": "t1", "status_code": 40102, "status_message": "No Search Results."});
    let server = server_answering(200, body.clone()).await;

    let response = client(&server)
        .get(&format!("{LIVE}.ai?x=1"))
        .await
        .expect("no results is a success");

    assert!(response.all_succeeded());
    assert_eq!(response.tasks()[0].result(), &json!([]));
    assert_eq!(response.into_raw(), body);
}

#[tokio::test]
async fn a_body_without_tasks_is_one_task_only_when_the_trimmed_response_was_asked_for() {
    let body = json!({"status_code": 20000, "status_message": "Ok.", "items": []});
    let server = server_answering(200, body).await;

    let response = client(&server).get(LIVE).await.expect("the call succeeds");

    assert!(response.tasks().is_empty());
}

#[tokio::test]
async fn a_body_that_is_not_json_is_unexpected() {
    for (status, body, mime) in [
        (200, "<html><body>maintenance</body></html>", "text/html"),
        (502, "<html>Bad Gateway</html>", "text/html"),
        (500, "", "text/plain"),
    ] {
        let server = server_answering_raw(status, body, mime).await;

        let error = error_of(&server).await;

        assert_eq!(error.kind(), ErrorKind::Unexpected, "{status}");
        assert_eq!(error.http_status(), Some(status));
        assert_eq!(error.api_code(), None);
    }
}

#[tokio::test]
async fn a_response_that_is_not_an_envelope_is_unexpected() {
    for body in [
        json!({ "message": "hello" }),
        json!([1, 2, 3]),
        json!({ "status_code": 20000, "status_message": "Ok.", "tasks": "nope" }),
    ] {
        let server = server_answering(200, body).await;

        let error = error_of(&server).await;

        assert_eq!(error.kind(), ErrorKind::Unexpected);
    }
}

#[tokio::test]
async fn absent_or_null_tasks_give_an_empty_list() {
    let with_null = json!({ "status_code": 20000, "status_message": "Ok.", "tasks": null });
    let without = json!({ "status_code": 20000, "status_message": "Ok." });
    for body in [with_null, without] {
        let server = server_answering(200, body).await;

        let response = client(&server)
            .get("appendix/user_data")
            .await
            .expect("the call succeeds");

        assert!(response.tasks().is_empty());
        assert!(response.all_succeeded());
        assert_eq!(response.total_cost(), None);
    }
}

#[tokio::test]
async fn results_stay_dynamic_json_and_the_raw_response_is_kept() {
    let body = envelope(vec![
        ok_task("a", 0.002),
        failed_task("b", 40501, "Invalid Field: 'keyword'."),
    ]);
    let server = server_answering(200, body.clone()).await;

    let response = client(&server)
        .post(LIVE, &json!([{}, {}]))
        .await
        .expect("the call succeeds");

    assert_eq!(response.http_status(), 200);
    assert_eq!(response.status_message(), "Ok.");
    assert_eq!(response.version(), Some("0.1.20250101"));
    assert_eq!(response.time(), Some("0.2 sec."));
    let task = &response.tasks()[0];
    assert_eq!(task.id(), Some("a"));
    assert_eq!(task.status_code(), Some(20000));
    assert_eq!(task.status_message(), "Ok.");
    assert_eq!(task.data()["keyword"], "a");
    assert_eq!(task.path()[1], "serp");
    assert_eq!(task.result()[0]["items"][0]["type"], "organic");
    assert!(response.tasks()[1].result().is_null());
    // Same content and the same key order as the API sent.
    let sent = serde_json::to_string(&body).expect("serialise");
    assert_eq!(
        serde_json::to_string(&response.to_raw()).expect("serialise"),
        sent
    );
    assert_eq!(
        serde_json::to_string(&response.clone().into_raw()).expect("serialise"),
        sent
    );

    let result = response.into_tasks().remove(0).into_result();
    assert_eq!(result[0]["keyword"], "a");
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let elsewhere = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(envelope(vec![])))
        .expect(0)
        .mount(&elsewhere)
        .await;
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/v3/x", elsewhere.uri()).as_str()),
        )
        .mount(&server)
        .await;

    let error = error_of(&server).await;

    assert_eq!(error.kind(), ErrorKind::Unexpected);
    assert_eq!(error.http_status(), Some(302));
}

#[tokio::test]
async fn credentials_never_appear_in_debug_or_display_output() {
    let secret_free = |text: String| {
        assert!(!text.contains(PASSWORD), "password leaked: {text}");
        assert!(
            !text.contains(AUTH_TOKEN),
            "Authorization header leaked: {text}"
        );
        text
    };

    let builder = Client::builder(LOGIN, PASSWORD).host(Host::Sandbox);
    let builder_debug = secret_free(format!("{builder:?}"));
    assert!(!builder_debug.contains(LOGIN));
    let built = builder.build().expect("the client builds");
    let client_debug = secret_free(format!("{built:?}"));
    assert!(!client_debug.contains(LOGIN));

    // A server that echoes the credentials back in a body that is not JSON.
    let echo = format!("Authorization: Basic {AUTH_TOKEN}\npassword={PASSWORD}");
    let mut errors = vec![
        error_of(&server_answering_raw(401, &echo, "text/plain").await).await,
        error_of(&server_answering_raw(500, &echo, "text/plain").await).await,
        error_of(&server_answering(402, status_envelope(40200, "Payment Required.")).await).await,
    ];
    errors.push(error_at(&closed_url()).await);
    let server = server_answering(
        200,
        envelope(vec![failed_task("t", 40100, "Not authorized.")]),
    )
    .await;
    let response = client(&server)
        .get("appendix/user_data")
        .await
        .expect("the envelope is accepted");
    errors.push(response.check().expect_err("the task failed"));
    secret_free(format!("{response:?}"));

    for error in errors {
        secret_free(format!("{error:?}"));
        secret_free(format!("{error}"));
        let mut source = std::error::Error::source(&error);
        while let Some(inner) = source {
            secret_free(format!("{inner:?}"));
            secret_free(format!("{inner}"));
            source = inner.source();
        }
    }
}

/// One event a listener heard, with the URL kept as its own text.
#[derive(Debug, PartialEq)]
enum Heard {
    Started(Method, String),
    Finished(Method, String, Option<u16>, Duration),
}

fn listening_client(base_url: &str) -> (Client, Arc<Mutex<Vec<Heard>>>) {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    let client = builder(base_url)
        .on_event(move |event| {
            sink.lock().unwrap().push(match *event {
                Event::Started { method, url } => Heard::Started(method, url.to_owned()),
                Event::Finished {
                    method,
                    url,
                    http_status,
                    elapsed,
                } => Heard::Finished(method, url.to_owned(), http_status, elapsed),
            });
        })
        .build()
        .expect("the client builds");
    (client, heard)
}

/// The HTTP status of the one request a listener heard from start to finish.
fn finished_status(heard: &Mutex<Vec<Heard>>) -> Option<u16> {
    match heard.lock().unwrap().as_slice() {
        [Heard::Started(..), Heard::Finished(_, _, http_status, _)] => *http_status,
        other => panic!("expected one request from start to finish, heard {other:?}"),
    }
}

#[tokio::test]
async fn the_listener_hears_each_request_start_and_finish() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(LIVE_PATH))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(envelope(vec![ok_task("a", 0.002)]))
                .set_delay(Duration::from_millis(40)),
        )
        .mount(&server)
        .await;
    let (client, heard) = listening_client(&server.uri());
    let url = format!("{}{LIVE_PATH}", server.uri());

    client
        .post(LIVE, &json!([{ "keyword": "a" }]))
        .await
        .unwrap();

    let heard = heard.lock().unwrap();
    let [
        started,
        Heard::Finished(method, finished_url, http_status, elapsed),
    ] = heard.as_slice()
    else {
        panic!("expected one request from start to finish, heard {heard:?}");
    };
    assert_eq!(*started, Heard::Started(Method::Post, url.clone()));
    assert_eq!(
        (*method, finished_url, *http_status),
        (Method::Post, &url, Some(200))
    );
    assert!(*elapsed >= Duration::from_millis(40), "{elapsed:?}");
}

#[tokio::test]
async fn the_listener_hears_a_rejected_request_with_its_http_status() {
    let server = server_answering(401, status_envelope(40100, "You are not authorized.")).await;
    let (client, heard) = listening_client(&server.uri());

    client.get("appendix/user_data").await.unwrap_err();

    assert_eq!(finished_status(&heard), Some(401));
}

#[tokio::test]
async fn the_listener_hears_each_attempt_at_a_request_that_got_no_response() {
    let (client, heard) = listening_client(&closed_url());

    client.get("appendix/user_data").await.unwrap_err();

    let heard = heard.lock().unwrap();
    assert_eq!(
        heard.len(),
        8,
        "the first attempt and three retries: {heard:?}"
    );
    for attempt in heard.chunks(2) {
        assert!(
            matches!(
                attempt,
                [Heard::Started(..), Heard::Finished(_, _, None, _)]
            ),
            "{attempt:?}"
        );
    }
}

#[tokio::test]
async fn events_never_hold_the_credentials() {
    let server = server_answering(401, status_envelope(40100, "You are not authorized.")).await;
    let (client, heard) = listening_client(&server.uri());

    client
        .post(LIVE, &json!([{ "keyword": "a" }]))
        .await
        .unwrap_err();

    let debug = format!("{client:?} {:?}", heard.lock().unwrap());
    for secret in [LOGIN, PASSWORD, AUTH_TOKEN] {
        assert!(!debug.contains(secret), "{debug}");
    }
}

#[tokio::test]
async fn failures_say_whether_a_retry_may_help() {
    let invalid = server_answering(200, status_envelope(40501, "Invalid Field: 'keyword'.")).await;
    assert!(!error_of(&invalid).await.is_retryable());

    let credentials =
        server_answering(401, status_envelope(40100, "You are not authorized.")).await;
    assert!(!error_of(&credentials).await.is_retryable());

    let internal = server_answering(500, status_envelope(50000, "Internal Error.")).await;
    assert!(error_of(&internal).await.is_retryable());

    let rate_limit = server_answering(200, status_envelope(40202, "Rate limit per minute.")).await;
    assert!(error_of(&rate_limit).await.is_retryable());

    let gateway = server_answering_raw(502, "<html>Bad Gateway</html>", "text/html").await;
    assert!(error_of(&gateway).await.is_retryable());

    assert!(error_at(&closed_url()).await.is_retryable());
}

// ---------------------------------------------------------- retries and pacing

/// A server that gives the first `times` requests `failure`, and every later one a
/// successful response.
async fn server_failing(times: u64, failure: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(failure)
        .up_to_n_times(times)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(envelope(vec![ok_task("a", 0.0)])))
        .mount(&server)
        .await;
    server
}

/// How many requests `server` received.
async fn received(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("requests are recorded")
        .len()
}

/// The answers the API documentation says to retry, as DataForSEO sends them: HTTP 500 for
/// its `5xxxx` codes, and HTTP 500 on its own.
fn temporary_failures() -> Vec<(String, ResponseTemplate)> {
    let mut failures = vec![(
        "40103".to_owned(),
        ResponseTemplate::new(200).set_body_json(status_envelope(40103, "Try again later.")),
    )];
    for code in [50000, 50303, 50401, 50402] {
        let body = status_envelope(code, "Internal Error.");
        failures.push((
            code.to_string(),
            ResponseTemplate::new(500).set_body_json(body),
        ));
    }
    failures.push((
        "HTTP 500".to_owned(),
        ResponseTemplate::new(500).set_body_raw("Internal Server Error", "text/plain"),
    ));
    failures
}

#[tokio::test]
async fn a_temporary_failure_is_retried_until_an_attempt_succeeds() {
    for (name, failure) in temporary_failures() {
        let server = server_failing(3, failure).await;

        let response = client(&server)
            .post(LIVE, &json!([{}]))
            .await
            .unwrap_or_else(|error| panic!("{name}: the fourth attempt succeeds: {error}"));

        assert!(response.all_succeeded(), "{name}");
        assert_eq!(received(&server).await, 4, "{name}");
    }
}

#[tokio::test]
async fn each_retry_waits_longer_than_the_one_before() {
    let server = server_failing(
        3,
        ResponseTemplate::new(500).set_body_json(status_envelope(50000, "Internal Error.")),
    )
    .await;
    let started = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&started);
    let base = Duration::from_millis(20);
    let client = builder(&server.uri())
        .retry_policy(RetryPolicy::new(3, base))
        .on_event(move |event| {
            if matches!(event, Event::Started { .. }) {
                sink.lock().unwrap().push(Instant::now());
            }
        })
        .build()
        .expect("the client builds");

    client.get(LIVE).await.expect("the fourth attempt succeeds");

    let started = started.lock().unwrap();
    let gaps: Vec<Duration> = started.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert_eq!(gaps.len(), 3, "{gaps:?}");
    for (retry, gap) in (1..).zip(&gaps) {
        assert!(*gap >= base * (1 << (retry - 1)), "{gaps:?}");
    }
    assert!(gaps[0] < gaps[1] && gaps[1] < gaps[2], "{gaps:?}");
}

#[tokio::test]
async fn a_rate_limit_is_waited_out_and_retried() {
    for code in [40202, 40209] {
        let limited = ResponseTemplate::new(200).set_body_json(status_envelope(code, "Later."));
        let server = server_failing(2, limited).await;

        client(&server)
            .get("appendix/user_data")
            .await
            .unwrap_or_else(|error| panic!("{code}: the third attempt succeeds: {error}"));

        assert_eq!(received(&server).await, 3, "{code}");
    }
}

#[tokio::test]
async fn a_failure_is_given_back_once_three_retries_have_failed() {
    for (status, code) in [(500, 50000), (200, 40202), (200, 40209)] {
        let server = server_answering(status, status_envelope(code, "Later.")).await;

        let error = error_of(&server).await;

        assert_eq!(error.api_code(), Some(code));
        assert_eq!(
            (error.attempts(), error.retries_exhausted()),
            (4, true),
            "{code}"
        );
        assert!(error.is_retryable());
        assert_eq!(error.is_rate_limit(), code != 50000);
        assert_eq!(received(&server).await, 4, "{code}");
    }
}

#[tokio::test]
async fn a_validation_error_is_never_retried() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(status_envelope(40501, "Invalid Field: 'keyword'.")),
        )
        .expect(1)
        .mount(&server)
        .await;

    let error = client(&server)
        .post(LIVE, &json!([{ "keyword": 1 }]))
        .await
        .expect_err("the call is rejected");

    assert_eq!(error.api_code(), Some(40501));
    assert_eq!((error.attempts(), error.retries_exhausted()), (1, false));
    assert_eq!(received(&server).await, 1);
}

#[tokio::test]
async fn a_task_that_failed_for_a_moment_does_not_send_the_whole_request_again() {
    let server = server_answering(
        200,
        envelope(vec![
            ok_task("paid", 0.002),
            failed_task("later", 50000, "Internal Error."),
        ]),
    )
    .await;

    let response = client(&server)
        .post(LIVE, &json!([{}, {}]))
        .await
        .expect("the envelope is accepted");

    assert_eq!(response.failed_tasks().count(), 1);
    assert_eq!(received(&server).await, 1);
}

#[tokio::test]
async fn a_trimmed_response_is_retried_on_its_status_like_any_other() {
    let trimmed = |code: u32, message: &str| {
        ResponseTemplate::new(200)
            .set_body_json(json!({"id": "t1", "status_code": code, "status_message": message}))
    };
    let path = format!("{LIVE}.ai");

    let server = server_failing(1, trimmed(50303, "Update in progress.")).await;
    client(&server)
        .get(&path)
        .await
        .expect("the retry succeeds");
    assert_eq!(received(&server).await, 2);

    let server = server_answering(200, json!({"id": "t1", "status_code": 40501})).await;
    let error = client(&server)
        .get(&path)
        .await
        .expect_err("an invalid field");
    assert_eq!(error.api_code(), Some(40501));
    assert_eq!(received(&server).await, 1);
}

#[tokio::test]
async fn a_connection_that_cannot_be_made_is_retried_then_given_up() {
    let error = error_at(&closed_url()).await;

    assert_eq!(error.kind(), ErrorKind::Network);
    assert!(error.is_connect_failure());
    assert_eq!((error.attempts(), error.retries_exhausted()), (4, true));
}

#[tokio::test]
async fn a_timeout_after_the_request_was_sent_is_not_retried() {
    let server = server_with(
        ResponseTemplate::new(200)
            .set_body_json(envelope(vec![]))
            .set_delay(Duration::from_secs(5)),
    )
    .await;
    let client = builder(&server.uri())
        .timeout(Duration::from_millis(200))
        .build()
        .expect("the client builds");

    let error = client
        .post(LIVE, &json!([{}]))
        .await
        .expect_err("the call times out");

    assert_eq!(error.kind(), ErrorKind::Network);
    assert!(!error.is_connect_failure());
    assert_eq!((error.attempts(), error.retries_exhausted()), (1, false));
    assert_eq!(received(&server).await, 1);
}

#[tokio::test]
async fn without_retries_a_failure_is_given_back_at_once() {
    let server = server_answering(500, status_envelope(50000, "Internal Error.")).await;
    let client = builder(&server.uri())
        .retry_policy(RetryPolicy::none())
        .build()
        .expect("the client builds");

    let error = client.get(LIVE).await.expect_err("the call fails");

    assert_eq!((error.attempts(), error.retries_exhausted()), (1, true));
    assert_eq!(received(&server).await, 1);
}

/// Answers every request with `answer`, after `hold`, and keeps the time each request
/// arrived: a request is in flight at the server from then until `hold` later.
struct Holding {
    answer: ResponseTemplate,
    hold: Duration,
    arrived: Arc<Mutex<Vec<Instant>>>,
}

impl Respond for Holding {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        self.arrived.lock().unwrap().push(Instant::now());
        self.answer.clone().set_delay(self.hold)
    }
}

/// The most requests that were in flight at once, each from its arrival until `hold` later.
fn most_in_flight(arrived: &[Instant], hold: Duration) -> usize {
    arrived
        .iter()
        .map(|&start| {
            arrived
                .iter()
                .filter(|&&other| other <= start && start < other + hold)
                .count()
        })
        .max()
        .unwrap_or_default()
}

#[tokio::test]
async fn a_burst_to_a_labs_endpoint_never_has_more_than_30_requests_in_flight() {
    let labs = "dataforseo_labs/google/ranked_keywords/live";
    let hold = Duration::from_millis(100);
    let arrived = Arc::new(Mutex::new(Vec::new()));
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(Holding {
            answer: ResponseTemplate::new(200).set_body_json(envelope(vec![ok_task("a", 0.0)])),
            hold,
            arrived: Arc::clone(&arrived),
        })
        .mount(&server)
        .await;
    let client = client(&server);

    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..100 {
        let client = client.clone();
        calls.spawn(async move { client.post(labs, &json!([{}])).await.map(|_| ()) });
    }
    while let Some(call) = calls.join_next().await {
        call.expect("the call runs to its end")
            .expect("the call succeeds");
    }

    let arrived = arrived.lock().unwrap();
    assert_eq!(arrived.len(), 100);
    let most = most_in_flight(&arrived, hold);
    assert!(most <= 30, "{most} requests were in flight at once");
    assert!(most > 1, "the requests went out together");
}

#[tokio::test]
async fn a_used_up_endpoint_holds_its_next_request_until_its_window_resets() {
    let used_up = ResponseTemplate::new(200)
        .insert_header("X-RateLimit-Limit", "2000")
        .insert_header("X-RateLimit-Remaining", "0")
        .set_body_json(envelope(vec![ok_task("a", 0.0)]));
    let server = server_with(used_up).await;
    let client = client(&server);
    client
        .post(LIVE, &json!([{}]))
        .await
        .expect("the call succeeds");

    // The window lasts a minute: the next request to the endpoint, even from a clone of
    // the client, is still waiting.
    let clone = client.clone();
    let body = json!([{}]);
    let next = tokio::time::timeout(Duration::from_millis(300), clone.post(LIVE, &body));
    assert!(next.await.is_err(), "the request waits for the window");
    assert_eq!(received(&server).await, 1);

    // Another endpoint does not wait.
    client
        .post("serp/google/maps/live/advanced", &json!([{}]))
        .await
        .expect("another endpoint answers at once");
    assert_eq!(received(&server).await, 2);
}

#[tokio::test]
async fn an_endpoint_with_requests_left_does_not_wait() {
    let server = server_with(
        ResponseTemplate::new(200)
            .insert_header("X-RateLimit-Remaining", "1999")
            .set_body_json(envelope(vec![ok_task("a", 0.0)])),
    )
    .await;
    let client = client(&server);

    for _ in 0..3 {
        client
            .post(LIVE, &json!([{}]))
            .await
            .expect("the call succeeds");
    }

    assert_eq!(received(&server).await, 3);
}

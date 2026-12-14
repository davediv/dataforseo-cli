//! Mocked-HTTP tests for the client.
//!
//! Every request goes to a local wiremock server on 127.0.0.1 (or to a closed local port).
//! Nothing here contacts DataForSEO or spends money.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dataforseo_client::{Client, Error, ErrorKind, Event, Host, Method, USER_AGENT};
use serde_json::{Value, json};
use wiremock::matchers::{any, basic_auth, body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LOGIN: &str = "test-login@example.com";
const PASSWORD: &str = "s3cret-T3st-Pa55";
/// `base64("test-login@example.com:s3cret-T3st-Pa55")`, computed outside Rust.
const AUTH_TOKEN: &str = "dGVzdC1sb2dpbkBleGFtcGxlLmNvbTpzM2NyZXQtVDNzdC1QYTU1";
const LIVE: &str = "serp/google/organic/live/advanced";
const LIVE_PATH: &str = "/v3/serp/google/organic/live/advanced";

fn client(server: &MockServer) -> Client {
    Client::builder(LOGIN, PASSWORD)
        .base_url(server.uri())
        .build()
        .expect("the client builds")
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

fn error_envelope(code: u32, message: &str) -> Value {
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

/// A server that answers every request with this status and JSON body.
async fn server_answering(status: u16, body: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&server)
        .await;
    server
}

/// A server that answers every request with this status and a raw body.
async fn server_answering_raw(status: u16, body: &str, mime: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(status).set_body_raw(body, mime))
        .mount(&server)
        .await;
    server
}

async fn error_of(server: &MockServer) -> Error {
    client(server)
        .get("appendix/user_data")
        .await
        .expect_err("the call fails")
}

/// A local port with nothing listening on it.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    let port = listener.local_addr().expect("local address").port();
    drop(listener);
    port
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
        .and(basic_auth(LOGIN, PASSWORD))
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
        .and(basic_auth(LOGIN, PASSWORD))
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
        error_envelope(40100, "You are not authorized to access this resource."),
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
    let server = server_answering(200, error_envelope(40100, "Not authorized.")).await;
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
        let server = server_answering(status, error_envelope(code, message)).await;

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
    let client = Client::builder(LOGIN, PASSWORD)
        .base_url(format!("http://127.0.0.1:{}", closed_port()))
        .build()
        .expect("the client builds");

    let error = client
        .get("appendix/user_data")
        .await
        .expect_err("nothing is listening");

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
    let client = Client::builder(LOGIN, PASSWORD)
        .base_url(server.uri())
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

    let costs: Vec<f64> = response.tasks().iter().map(|t| t.cost()).collect();
    assert_eq!(costs, [0.0025, 0.0006, 0.0]);
    assert!((response.total_cost() - 0.0031).abs() < 1e-12);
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
        assert_eq!(response.total_cost(), 0.0);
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
        error_of(&server_answering(402, error_envelope(40200, "Payment Required.")).await).await,
    ];
    let unreachable = Client::builder(LOGIN, PASSWORD)
        .base_url(format!("http://127.0.0.1:{}", closed_port()))
        .build()
        .expect("the client builds");
    errors.push(
        unreachable
            .get("appendix/user_data")
            .await
            .expect_err("nothing is listening"),
    );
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

/// What a listener heard: each event as its `Debug` text, and the status and time of each
/// finished request.
#[derive(Default)]
struct Heard {
    events: Vec<String>,
    finished: Vec<(Option<u16>, Duration)>,
}

fn listening_client(base_url: &str) -> (Client, Arc<Mutex<Heard>>) {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let sink = Arc::clone(&heard);
    let client = Client::builder(LOGIN, PASSWORD)
        .base_url(base_url)
        .on_event(move |event| {
            let mut heard = sink.lock().unwrap();
            heard.events.push(format!("{event:?}"));
            if let Event::Finished {
                http_status,
                elapsed,
                ..
            } = event
            {
                heard.finished.push((*http_status, *elapsed));
            }
        })
        .build()
        .expect("the client builds");
    (client, heard)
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
    assert_eq!(heard.events.len(), 2);
    assert_eq!(
        heard.events[0],
        format!("Started {{ method: Post, url: {url:?} }}")
    );
    assert!(
        heard.events[1].starts_with(&format!("Finished {{ method: Post, url: {url:?}, ")),
        "{}",
        heard.events[1]
    );
    let (http_status, elapsed) = heard.finished[0];
    assert_eq!(http_status, Some(200));
    assert!(elapsed >= Duration::from_millis(40), "{elapsed:?}");
}

#[tokio::test]
async fn the_listener_hears_a_rejected_request_with_its_http_status() {
    let server = server_answering(401, error_envelope(40100, "You are not authorized.")).await;
    let (client, heard) = listening_client(&server.uri());

    client.get("appendix/user_data").await.unwrap_err();

    let heard = heard.lock().unwrap();
    assert_eq!(heard.events.len(), 2);
    assert_eq!(heard.finished[0].0, Some(401));
}

#[tokio::test]
async fn the_listener_hears_a_request_that_got_no_response() {
    let (client, heard) = listening_client(&format!("http://127.0.0.1:{}", closed_port()));

    client.get("appendix/user_data").await.unwrap_err();

    let heard = heard.lock().unwrap();
    assert_eq!(heard.events.len(), 2);
    assert_eq!(heard.finished[0].0, None);
}

#[tokio::test]
async fn events_never_hold_the_credentials() {
    let server = server_answering(401, error_envelope(40100, "You are not authorized.")).await;
    let (client, heard) = listening_client(&server.uri());

    client
        .post(LIVE, &json!([{ "keyword": "a" }]))
        .await
        .unwrap_err();

    let debug = format!("{client:?} {:?}", heard.lock().unwrap().events);
    for secret in [LOGIN, PASSWORD, AUTH_TOKEN] {
        assert!(!debug.contains(secret), "{debug}");
    }
}

#[tokio::test]
async fn failures_say_whether_a_retry_may_help() {
    let invalid = server_answering(200, error_envelope(40501, "Invalid Field: 'keyword'.")).await;
    assert!(!error_of(&invalid).await.is_retryable());

    let credentials = server_answering(401, error_envelope(40100, "You are not authorized.")).await;
    assert!(!error_of(&credentials).await.is_retryable());

    let internal = server_answering(500, error_envelope(50000, "Internal Error.")).await;
    assert!(error_of(&internal).await.is_retryable());

    let rate_limit = server_answering(200, error_envelope(40202, "Rate limit per minute.")).await;
    assert!(error_of(&rate_limit).await.is_retryable());

    let gateway = server_answering_raw(502, "<html>Bad Gateway</html>", "text/html").await;
    assert!(error_of(&gateway).await.is_retryable());

    let unreachable = Client::builder(LOGIN, PASSWORD)
        .base_url(format!("http://127.0.0.1:{}", closed_port()))
        .build()
        .unwrap();
    assert!(
        unreachable
            .get("appendix/user_data")
            .await
            .unwrap_err()
            .is_retryable()
    );
}

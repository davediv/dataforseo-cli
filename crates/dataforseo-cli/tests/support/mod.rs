//! What the command tests share: `dfs` run in-process with a throwaway config directory,
//! its captured output, and a mock DataForSEO server on 127.0.0.1.
//!
//! Nothing here reads the environment or the config file of whoever runs the tests, and
//! nothing contacts DataForSEO or spends money.

// Each test file uses its own part of this module.
#![allow(dead_code)]

use std::future::Future;
use std::io::{self, Cursor, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dataforseo_cli::env::Env;
use dataforseo_cli::ledger::{Ledger, Run};
use dataforseo_cli::run;
use dataforseo_cli::shell::Io;
use dataforseo_client::RetryPolicy;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The Live SERP endpoint most tests call, and the path it is requested at.
pub const LIVE: &str = "serp/google/organic/live/advanced";
pub const LIVE_PATH: &str = "/v3/serp/google/organic/live/advanced";
/// The path of the free account endpoint.
pub const ACCOUNT_PATH: &str = "/v3/appendix/user_data";

/// A config file with a default profile and a `work` profile.
pub const TWO_PROFILES: &str = r#"
[profiles.default]
login = "default@example.com"
password = "default-pw"

[profiles.work]
login = "work@example.com"
password = "work-pw"
"#;

/// How every test retries a failed request: as often as `dfs` does, 1 ms apart in place
/// of the client's second, so that a failure the client retries takes no time.
pub fn fast_retries() -> RetryPolicy {
    RetryPolicy::new(
        RetryPolicy::default().max_retries(),
        Duration::from_millis(1),
    )
}

/// How often a test's `dfs` asks for the results of queued tasks.
pub const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// The credentials tests sign in with.
pub const LOGIN: &str = "test-login@example.com";
pub const PASSWORD: &str = "s3cret-T3st-Pa55";
/// `base64("test-login@example.com:s3cret-T3st-Pa55")`, computed outside Rust.
pub const AUTH_TOKEN: &str = "dGVzdC1sb2dpbkBleGFtcGxlLmNvbTpzM2NyZXQtVDNzdC1QYTU1";

/// A stream that keeps what is written to it.
#[derive(Clone, Default)]
pub struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).expect("the output is UTF-8")
    }
}

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A stdout that panics when it is written to, as a bug in a command would.
pub struct Panicking;

impl Write for Panicking {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("the writer gave up");
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// How to run `dfs`: its environment, stdin and terminals. Every run of one `Dfs` shares
/// its config directory, which is removed when the `Dfs` is dropped.
pub struct Dfs {
    config: TempDir,
    vars: Vec<(String, String)>,
    base_url: Option<String>,
    timeout: Option<Duration>,
    stdin: Vec<u8>,
    terminal: bool,
    coloured: bool,
}

impl Dfs {
    /// A script's run: no terminal, no variables, an empty config directory.
    pub fn new() -> Self {
        Self {
            config: TempDir::new().expect("a temporary directory"),
            vars: Vec::new(),
            base_url: None,
            timeout: None,
            stdin: Vec::new(),
            terminal: false,
            coloured: false,
        }
    }

    /// A person's run: stdin, stdout and stderr are terminals, with colour off.
    pub fn on_terminal(mut self) -> Self {
        self.terminal = true;
        self
    }

    /// A person's run on terminals that show colour: `NO_COLOR` is not set.
    pub fn on_colour_terminal(mut self) -> Self {
        self.terminal = true;
        self.coloured = true;
        self
    }

    /// Sets an environment variable.
    pub fn var(mut self, name: &str, value: &str) -> Self {
        self.vars.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Sets both credential variables.
    pub fn signed_in_by_env(self) -> Self {
        self.var("DATAFORSEO_LOGIN", LOGIN)
            .var("DATAFORSEO_PASSWORD", PASSWORD)
    }

    /// A `dfs` signed in by the environment that sends every request to this server.
    pub fn signed_in_at(server: &MockServer) -> Self {
        Self::new().signed_in_by_env().server(server)
    }

    /// Sends every request to this server.
    pub fn server(mut self, server: &MockServer) -> Self {
        self.base_url = Some(server.uri());
        self
    }

    /// Sends every request to a local port nothing listens on, as if the network were
    /// down: each request fails to connect.
    pub fn offline(mut self) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("its address").port();
        drop(listener);
        self.base_url = Some(format!("http://127.0.0.1:{port}"));
        self
    }

    /// Gives up on a request that has no answer after this long.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// What stdin holds.
    pub fn stdin(mut self, text: &str) -> Self {
        self.stdin = text.as_bytes().to_vec();
        self
    }

    pub fn config_path(&self) -> PathBuf {
        self.config.path().join("config.toml")
    }

    /// Writes the config file as it is given, readable by its owner only, as `dfs` writes it.
    pub fn write_config(&self, text: &str) {
        std::fs::write(self.config_path(), text).expect("the config file is written");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let private = std::fs::Permissions::from_mode(0o600);
            std::fs::set_permissions(self.config_path(), private).expect("the mode is set");
        }
    }

    /// The directory of the run ledger, inside the config directory.
    pub fn ledger_dir(&self) -> PathBuf {
        self.config.path().join("runs")
    }

    /// Where the cache of reference lists is kept.
    pub fn cache_dir(&self) -> PathBuf {
        self.config.path().join("cache")
    }

    /// Every run the ledger holds, newest first.
    pub fn runs(&self) -> Vec<Run> {
        Ledger::open(self.ledger_dir())
            .and_then(|ledger| ledger.list())
            .expect("the ledger is read")
    }

    /// The config file as TOML.
    pub fn config(&self) -> toml::Table {
        let text = std::fs::read_to_string(self.config_path()).expect("the config file exists");
        toml::from_str(&text).expect("the config file is TOML")
    }

    /// Runs `dfs` with these arguments, and checks that it succeeded.
    pub fn run_ok(&self, arguments: &[&str]) -> Ran {
        let ran = self.run(arguments);
        assert_eq!(ran.code, 0, "dfs {arguments:?}: {}", ran.stderr);
        ran
    }

    /// Runs `dfs` with these arguments. A failed request is retried as [`fast_retries`]
    /// says, and queued tasks are asked for every [`POLL_INTERVAL`]. Runs go to
    /// [`Dfs::ledger_dir`].
    pub fn run(&self, arguments: &[&str]) -> Ran {
        let stdout = Capture::default();
        let stderr = Capture::default();
        let mut env = Env::default()
            .with_config_dir(self.config.path())
            .with_ledger_dir(self.ledger_dir())
            .with_cache_dir(self.cache_dir())
            .with_retry_policy(fast_retries())
            .with_poll_interval(POLL_INTERVAL);
        for (name, value) in &self.vars {
            env = env.with_var(name, value.as_str());
        }
        if let Some(url) = &self.base_url {
            env = env.with_base_url(url.as_str());
        }
        if let Some(timeout) = self.timeout {
            env = env.with_request_timeout(timeout);
        }
        let io = Io {
            stdin: Box::new(Cursor::new(self.stdin.clone())),
            stdin_is_terminal: self.terminal,
            stdout_is_terminal: self.terminal,
            stderr_is_terminal: self.terminal,
            no_color: !self.coloured,
            env,
            ..Io::new(stdout.clone(), stderr.clone())
        };
        let code = run(std::iter::once("dfs").chain(arguments.iter().copied()), io);
        Ran {
            code,
            stdout: stdout.text(),
            stderr: stderr.text(),
        }
    }
}

/// What a run of `dfs` did.
#[derive(Debug)]
pub struct Ran {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    /// stdout as one JSON document.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {:?}", self.stdout))
    }

    /// The structured error on stderr. See [`json_error`].
    pub fn error(&self) -> Value {
        json_error(&self.stderr)
    }

    /// The structured error on the last line of stderr, below the lines a run notes.
    pub fn last_error(&self) -> Value {
        json_error(self.stderr.lines().last().unwrap_or_default())
    }
}

/// The structured error in `stderr`: exactly one line, holding one JSON object.
pub fn json_error(stderr: &str) -> Value {
    assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
    let error: Value = serde_json::from_str(stderr).expect("stderr is JSON");
    assert!(error.is_object(), "{stderr}");
    error
}

/// Runs a future to its end, outside any other runtime.
pub fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

/// A mock server that gives every request this answer. It serves from a thread of its own,
/// so `dfs` can be run beside it without a runtime.
pub fn server_with(answer: ResponseTemplate) -> MockServer {
    block_on(serving(answer))
}

/// [`server_with`], for a test that has a runtime of its own.
pub async fn serving(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any()).respond_with(answer).mount(&server).await;
    server
}

/// Every request the server received.
pub fn requests(server: &MockServer) -> Vec<Request> {
    block_on(server.received_requests()).expect("the server records requests")
}

/// The one request `server` received: method, path, query and JSON body.
pub fn sent(server: &MockServer) -> (String, String, Option<String>, Option<Value>) {
    let requests = requests(server);
    assert_eq!(requests.len(), 1, "one request is sent");
    let request = &requests[0];
    let body = (!request.body.is_empty()).then(|| body_of(request));
    (
        request.method.as_str().to_owned(),
        request.url.path().to_owned(),
        request.url.query().map(str::to_owned),
        body,
    )
}

/// Checks that `server` received one request, the account endpoint's, signed with the
/// test credentials.
pub fn assert_asked_for_the_account(server: &MockServer) {
    let requests = requests(server);
    assert_eq!(requests.len(), 1, "one request is sent");
    let request = &requests[0];
    assert_eq!(request.method.as_str(), "GET");
    assert_eq!(request.url.path(), ACCOUNT_PATH);
    assert_eq!(request.url.query(), None);
    assert!(request.body.is_empty());
    assert_eq!(
        request.headers["authorization"],
        format!("Basic {AUTH_TOKEN}").as_str()
    );
}

/// A response whose tasks are these `(status_code, status_message, cost, result)`.
pub fn tasks(tasks: &[(u32, &str, f64, Value)]) -> Value {
    let tasks: Vec<Value> = tasks
        .iter()
        .map(|(code, message, cost, result)| {
            json!({
                "id": TASK_ID,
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

/// A successful response with one successful task holding `result`.
pub fn envelope(result: Value) -> Value {
    tasks(&[(20000, "Ok.", 0.0, result)])
}

/// A response with this top-level status and no tasks.
pub fn status_envelope(code: u32, message: &str) -> Value {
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

/// An answer with HTTP 200 and this JSON body.
pub fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

/// What the account endpoint answers to credentials it rejects.
pub fn unauthorized() -> ResponseTemplate {
    ResponseTemplate::new(401).set_body_json(status_envelope(
        40100,
        "You are not authorized to access this resource.",
    ))
}

/// What the API answers for a path it does not have.
pub fn not_found() -> ResponseTemplate {
    ResponseTemplate::new(404).set_body_json(status_envelope(40400, "Not Found."))
}

/// The trimmed response to a search that found nothing.
pub fn no_results() -> Value {
    json!({
        "id": TASK_ID,
        "status_code": 40102,
        "status_message": "No Search Results.",
    })
}

/// The result of `appendix/user_data` for the test account.
pub fn user_data() -> Value {
    json!([{
        "login": LOGIN,
        "timezone": "UTC",
        "rates": {
            "limits": {"day": {"total": 0}, "minute": {"total": 2000}},
            "statistics": {"day": {"total": 12}, "minute": {"total": 1}},
        },
        "money": {
            "total": 50.0,
            "balance": 12.3456,
            "limits": {"day": {"total": 0}, "minute": {"total": 0}},
            "statistics": {"day": {"total": 0.42}, "minute": {"total": 0}},
        },
        "price": {},
    }])
}

/// The requests `server` received at this path, such as `/v3/serp/id_list`.
pub fn requests_at(server: &MockServer, at: &str) -> Vec<Request> {
    requests(server)
        .into_iter()
        .filter(|request| request.url.path() == at)
        .collect()
}

/// The JSON body of a request.
pub fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("the body is JSON")
}

/// stdout as NDJSON: one JSON object per line.
pub fn ndjson(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("not JSON: {line}")))
        .collect()
}

/// The lines of an input of `count` keyword tasks, `{"keyword":"kw0"}` on.
pub fn keywords(count: usize) -> String {
    (0..count)
        .map(|n| format!("{{\"keyword\":\"kw{n}\"}}\n"))
        .collect()
}

/// A response with one successful task, costing `cost`, whose one result holds `items`.
pub fn with_items(cost: f64, items: Value) -> Value {
    tasks(&[(
        20000,
        "Ok.",
        cost,
        json!([{"keyword": "x", "items": items}]),
    )])
}

/// The flags that search the United States in English.
pub const IN_US_ENGLISH: [&str; 4] = ["--location", "2840", "--language", "en"];

/// `dfs serp` with `words`, [`IN_US_ENGLISH`] and `extra`.
pub fn serp(dfs: &Dfs, words: &[&str], extra: &[&str]) -> Ran {
    let arguments: Vec<&str> = ["serp"]
        .into_iter()
        .chain(words.iter().copied())
        .chain(IN_US_ENGLISH)
        .chain(extra.iter().copied())
        .collect();
    dfs.run(&arguments)
}

/// The requests `server` received with this method, such as `GET`.
pub fn requests_by(server: &MockServer, verb: &str) -> Vec<Request> {
    requests(server)
        .into_iter()
        .filter(|request| request.method.as_str() == verb)
        .collect()
}

// ------------------------------------------------------------ queued tasks

/// The task-post endpoint most queued tests post to, the path it is requested at, and the id
/// of the first task it creates.
pub const TASK_POST: &str = "serp/google/organic/task_post";
pub const TASK_POST_PATH: &str = "/v3/serp/google/organic/task_post";
pub const TASK_ID: &str = "12191545-1535-0216-0000-46b7d9f7e8f4";
/// Where the trimmed advanced result of the task is requested.
pub const RESULT_AI: &str =
    "/v3/serp/google/organic/task_get/advanced/12191545-1535-0216-0000-46b7d9f7e8f4.ai";
/// Where its complete advanced result is requested.
pub const RESULT_FULL: &str =
    "/v3/serp/google/organic/task_get/advanced/12191545-1535-0216-0000-46b7d9f7e8f4";

/// The arguments of a call that posts one task and waits for it.
pub const WAIT: [&str; 6] = [
    "api",
    TASK_POST,
    "keyword=rust cli",
    "location_code=2840",
    "language_code=en",
    "--wait",
];

/// Answers each task post as the API does: one task per task posted, each with a new id,
/// `task-{n}-{keyword}` counting from 0, and each echoing what was posted in its `data`. A
/// task whose keyword starts with `bad` is rejected with 40501 at no cost; any other is
/// created at the cost `Posts::costing` gives, or 0.0006 USD.
pub struct Posts {
    made: AtomicUsize,
    cost: f64,
}

impl Posts {
    /// Tasks created at `cost` USD each.
    pub fn costing(cost: f64) -> Self {
        Self {
            made: AtomicUsize::new(0),
            cost,
        }
    }
}

impl Default for Posts {
    fn default() -> Self {
        Self::costing(0.0006)
    }
}

impl Respond for Posts {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let tasks: Vec<Value> = body_of(request)
            .as_array()
            .expect("the body is a list")
            .iter()
            .map(|task| {
                let n = self.made.fetch_add(1, Ordering::SeqCst);
                let keyword = task["keyword"].as_str().unwrap_or_default();
                let (code, message, cost) = if keyword.starts_with("bad") {
                    (40501, "Invalid Field: 'keyword'.", 0.0)
                } else {
                    (20100, "Task Created.", self.cost)
                };
                json!({
                    "id": format!("task-{n}-{keyword}"),
                    "status_code": code,
                    "status_message": message,
                    "cost": cost,
                    "data": task,
                    "result": null,
                })
            })
            .collect();
        ok(json!({"status_code": 20000, "status_message": "Ok.", "tasks": tasks}))
    }
}

/// Answers a task post as the API does: one created task per task of the body, the first
/// with [`TASK_ID`], each echoing what was posted in its `data`.
pub struct Posted;

impl Respond for Posted {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let tasks: Vec<Value> = body_of(request)
            .as_array()
            .expect("the body is a list")
            .iter()
            .enumerate()
            .map(|(n, task)| {
                let id = if n == 0 {
                    TASK_ID.to_owned()
                } else {
                    format!("12191545-1535-0216-0000-46b7d9f7e8f{n}")
                };
                json!({
                    "id": id,
                    "status_code": 20100,
                    "status_message": "Task Created.",
                    "time": "0.01 sec.",
                    "cost": 0.0006,
                    "result_count": 0,
                    "path": ["v3", "serp", "google", "organic", "task_post"],
                    "data": task,
                    "result": null,
                })
            })
            .collect();
        ok(json!({
            "version": "0.1.20250101",
            "status_code": 20000,
            "status_message": "Ok.",
            "time": "0.02 sec.",
            "cost": 0.0006 * tasks.len() as f64,
            "tasks_count": tasks.len(),
            "tasks_error": 0,
            "tasks": tasks,
        }))
    }
}

/// The trimmed answer for a task that is not ready yet.
pub fn queued(code: u32) -> ResponseTemplate {
    ok(json!({"id": TASK_ID, "status_code": code, "status_message": "Task In Queue."}))
}

/// The result of the task: two organic items for `rust cli`.
fn result() -> Value {
    json!({
        "keyword": "rust cli",
        "items_count": 2,
        "items": [
            {"type": "organic", "rank_absolute": 1, "url": "https://www.rust-lang.org/"},
            {"type": "organic", "rank_absolute": 2, "url": "https://rust-cli.github.io/book/"},
        ],
    })
}

/// The trimmed result of the task: its service fields beside the fields of its [`result`].
pub fn ready() -> ResponseTemplate {
    let mut answer = json!({"id": TASK_ID, "status_code": 20000, "status_message": "Ok."});
    let fields = answer.as_object_mut().expect("an object");
    fields.extend(result().as_object().expect("an object").clone());
    ok(answer)
}

/// What `dfs` prints for [`ready`].
pub fn printed_result() -> Value {
    json!([result()])
}

/// A server that takes task posts, answers `pending` for the first `polls` requests to
/// `result`, and `answer` after them.
pub fn task_server(
    result: &str,
    polls: u64,
    pending: impl Respond + 'static,
    answer: impl Respond + 'static,
) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TASK_POST_PATH))
            .respond_with(Posted)
            .mount(&server)
            .await;
        if polls > 0 {
            Mock::given(method("GET"))
                .and(path(result))
                .respond_with(pending)
                .up_to_n_times(polls)
                .with_priority(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path(result))
            .respond_with(answer)
            .with_priority(2)
            .mount(&server)
            .await;
        server
    })
}

/// A server whose task is ready after two polls that find it queued.
pub fn ready_after_two_polls() -> MockServer {
    task_server(RESULT_AI, 2, queued(40602), ready())
}

/// Answers each `task_get` with a ready result, of one organic item, for the task id it
/// asks for.
pub struct ReadyResult;

impl Respond for ReadyResult {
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

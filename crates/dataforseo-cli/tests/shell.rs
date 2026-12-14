//! Runs the command shell in-process, with captured output and a pretend terminal.
//!
//! Requests go to a local wiremock server on 127.0.0.1 (or to a closed local port).
//! Nothing here contacts DataForSEO or spends money.

use std::io::{self, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use clap::Parser;
use dataforseo_cli::cli::{Cli, Format, GlobalOptions};
use dataforseo_cli::env::Env;
use dataforseo_cli::exit::{self, FailureKind};
use dataforseo_cli::failure::Failure;
use dataforseo_cli::run;
use dataforseo_cli::shell::{Io, Shell};
use dataforseo_client::{Client, ErrorKind};
use serde_json::{Value, json};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LOGIN: &str = "test-login@example.com";
const PASSWORD: &str = "s3cret-T3st-Pa55";
/// `base64("test-login@example.com:s3cret-T3st-Pa55")`, computed outside Rust.
const AUTH_TOKEN: &str = "dGVzdC1sb2dpbkBleGFtcGxlLmNvbTpzM2NyZXQtVDNzdC1QYTU1";
const LIVE: &str = "serp/google/organic/live/advanced";
const LIVE_PATH: &str = "/v3/serp/google/organic/live/advanced";
const ACCOUNT_PATH: &str = "/v3/appendix/user_data";

/// The start of every ANSI escape sequence.
const ESCAPE: char = '\u{1b}';

/// A stream that keeps what is written to it.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn text(&self) -> String {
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

/// Which of the three streams are terminals.
#[derive(Clone, Copy)]
struct Terminals {
    stdin: bool,
    stdout: bool,
    stderr: bool,
}

/// A person at a terminal.
const TERMINAL: Terminals = Terminals {
    stdin: true,
    stdout: true,
    stderr: true,
};

/// A script or an agent: nothing is a terminal.
const PIPED: Terminals = Terminals {
    stdin: false,
    stdout: false,
    stderr: false,
};

/// A person at a terminal who feeds `dfs` from a file or a pipe.
const STDIN_PIPED: Terminals = Terminals {
    stdin: false,
    ..TERMINAL
};

/// A person at a terminal who sends the data elsewhere.
const STDOUT_PIPED: Terminals = Terminals {
    stdout: false,
    ..TERMINAL
};

/// A person at a terminal who sends the errors and the log elsewhere.
const STDERR_PIPED: Terminals = Terminals {
    stderr: false,
    ..TERMINAL
};

/// What a run wrote.
#[derive(Clone, Default)]
struct Output {
    stdout: Capture,
    stderr: Capture,
}

impl Output {
    fn io(&self, terminals: Terminals, no_color: bool) -> Io {
        Io {
            stdin: Box::new(io::empty()),
            stdout: Box::new(self.stdout.clone()),
            stderr: Box::new(self.stderr.clone()),
            stdin_is_terminal: terminals.stdin,
            stdout_is_terminal: terminals.stdout,
            stderr_is_terminal: terminals.stderr,
            no_color,
            env: Env::new(),
        }
    }

    /// The structured error on stderr: exactly one line, holding one JSON object.
    fn error(&self) -> Value {
        let stderr = self.stderr.text();
        assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
        let error: Value = serde_json::from_str(&stderr).expect("stderr is JSON");
        assert!(error.is_object(), "{stderr}");
        error
    }
}

/// Runs `dfs` with these arguments and returns its exit code and what it wrote.
fn dfs(arguments: &[&str], terminals: Terminals, no_color: bool) -> (u8, Output) {
    let output = Output::default();
    let code = run(
        std::iter::once("dfs").chain(arguments.iter().copied()),
        output.io(terminals, no_color),
    );
    (code, output)
}

/// A shell with these arguments parsed into its global flags, and what it writes.
fn shell(arguments: &[&str], terminals: Terminals) -> (Shell, Output) {
    let output = Output::default();
    let mut shell = Shell::new(output.io(terminals, false));
    shell.set_options(options(arguments));
    (shell, output)
}

fn options(arguments: &[&str]) -> GlobalOptions {
    Cli::try_parse_from(std::iter::once("dfs").chain(arguments.iter().copied()))
        .expect("the arguments parse")
        .global
}

/// An API response with this top-level status and no tasks.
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

/// A base URL with nothing listening on it.
fn closed_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    format!("http://{}", listener.local_addr().expect("local address"))
}

/// The client the shell gives a command, pointed at `base_url`.
fn client_of(shell: &Shell, base_url: &str) -> Client {
    shell
        .client(LOGIN, PASSWORD)
        .base_url(base_url)
        .build()
        .expect("the client builds")
}

/// The failure a call to `base_url` ends in, as the shell reports it.
async fn failure_at(base_url: &str) -> Failure {
    let (shell, _) = shell(&[], PIPED);
    let error = client_of(&shell, base_url)
        .get("appendix/user_data")
        .await
        .expect_err("the call fails");
    Failure::from(error)
}

async fn failure_of(status: u16, code: u32, message: &str) -> Failure {
    let answer = ResponseTemplate::new(status).set_body_json(status_envelope(code, message));
    failure_at(&server_with(answer).await.uri()).await
}

// ---------------------------------------------------------------- exit codes

#[test]
fn the_exit_codes_are_those_of_the_exit_code_table() {
    let table = [
        (FailureKind::Unexpected, 1, "unexpected"),
        (FailureKind::Usage, 2, "usage"),
        (FailureKind::Credentials, 3, "credentials"),
        (FailureKind::ApiRejection, 4, "api_rejection"),
        (FailureKind::PartialFailure, 5, "partial_failure"),
        (FailureKind::WaitLimit, 6, "wait_limit"),
        (FailureKind::CostCap, 7, "cost_cap"),
        (FailureKind::Network, 8, "network"),
    ];

    assert_eq!(exit::SUCCESS, 0);
    for (kind, code, name) in table {
        assert_eq!((kind.exit_code(), kind.name()), (code, name));
    }
}

#[test]
fn each_class_of_client_error_has_its_exit_code() {
    let code = |kind: ErrorKind| FailureKind::from(kind).exit_code();

    assert_eq!(code(ErrorKind::Credentials), 3);
    assert_eq!(code(ErrorKind::ApiRejection), 4);
    assert_eq!(code(ErrorKind::Network), 8);
    assert_eq!(code(ErrorKind::Unexpected), 1);
}

#[tokio::test]
async fn a_failed_call_exits_with_the_code_of_its_class() {
    let credentials = failure_of(401, 40100, "You are not authorized.").await;
    assert_eq!(credentials.exit_code(), 3);
    assert_eq!(credentials.api_code(), Some(40100));
    assert!(!credentials.is_retryable());

    let rejected = failure_of(200, 40501, "Invalid Field: 'keyword'.").await;
    assert_eq!(rejected.exit_code(), 4);
    assert_eq!(rejected.message(), "Invalid Field: 'keyword'.");
    assert!(!rejected.is_retryable());

    let internal = failure_of(500, 50000, "Internal Error.").await;
    assert_eq!(internal.exit_code(), 4);
    assert!(internal.is_retryable());

    let network = failure_at(&closed_url()).await;
    assert_eq!(network.exit_code(), 8);
    assert_eq!(network.api_code(), None);
    assert!(network.is_retryable());

    // A rate limit is no fault of the request: it exits like a network failure.
    for code in [40202, 40209] {
        let limited = failure_of(200, code, "Rate limit reached.").await;
        assert_eq!((limited.exit_code(), limited.api_code()), (8, Some(code)));
        assert_eq!(limited.kind(), FailureKind::Network);
        assert!(limited.is_retryable());
    }

    let page = ResponseTemplate::new(200).set_body_raw("<html>Hello</html>", "text/html");
    let unexpected = failure_at(&server_with(page).await.uri()).await;
    assert_eq!(unexpected.exit_code(), 1);
    assert!(!unexpected.is_retryable());
}

// ---------------------------------------------------------- the failure text

#[test]
fn the_structured_error_is_one_json_object_on_one_line() {
    let rejected =
        Failure::new(FailureKind::ApiRejection, "Invalid Field: 'keyword'.").with_api_code(40501);
    let network = Failure::new(FailureKind::Network, "connection refused").with_retryable(true);
    let usage =
        Failure::usage("unexpected argument '--x' found").with_hint("Usage: dfs\nTry '--help'.");

    assert_eq!(
        rejected.to_json(),
        r#"{"kind":"api_rejection","api_code":40501,"message":"Invalid Field: 'keyword'.","retryable":false}"#
    );
    assert_eq!(
        network.to_json(),
        r#"{"kind":"network","message":"connection refused","retryable":true}"#
    );
    assert_eq!(
        usage.to_json(),
        r#"{"kind":"usage","message":"unexpected argument '--x' found","hint":"Usage: dfs\nTry '--help'.","retryable":false}"#
    );
    assert!(!usage.to_json().contains('\n'));
}

#[test]
fn the_readable_error_is_the_message_its_api_code_and_the_hint() {
    let rejected =
        Failure::new(FailureKind::ApiRejection, "Invalid Field: 'keyword'.").with_api_code(40501);
    let usage = Failure::usage("no such thing").with_hint("Try '--help'.");

    assert_eq!(
        rejected.to_string(),
        "Invalid Field: 'keyword'. (API code 40501)"
    );
    assert_eq!(usage.to_string(), "no such thing\nTry '--help'.");
    assert_eq!(Failure::usage("no such thing").with_hint("  ").hint(), None);
}

#[tokio::test]
async fn a_reported_client_failure_carries_its_kind_api_code_message_and_retry_hint() {
    let (shell, output) = shell(&[], PIPED);

    shell.report(&failure_of(500, 50000, "Internal Error.").await);

    assert_eq!(
        output.error(),
        json!({
            "kind": "api_rejection",
            "api_code": 50000,
            "message": "Internal Error.",
            "retryable": true,
        })
    );
    assert_eq!(output.stdout.text(), "");
}

// ------------------------------------------------------------- usage errors

#[test]
fn an_unknown_flag_exits_2_and_writes_nothing_to_stdout() {
    let (code, output) = dfs(&["--no-such-flag"], PIPED, false);
    let error = output.error();
    let message = error["message"].as_str().unwrap();

    assert_eq!(code, 2);
    assert_eq!(output.stdout.text(), "");
    assert_eq!(error["kind"], "usage");
    assert!(message.contains("--no-such-flag"), "{message}");
    assert!(error["hint"].as_str().unwrap().contains("--help"));
    assert_eq!(error["retryable"], false);
    assert!(error.get("api_code").is_none());
}

#[test]
fn on_a_terminal_an_error_is_a_readable_line() {
    let (code, output) = dfs(&["--no-such-flag"], TERMINAL, true);
    let stderr = output.stderr.text();
    let mut lines = stderr.lines();
    let first = lines.next().expect("stderr has a line");

    assert_eq!(code, 2);
    assert_eq!(output.stdout.text(), "");
    assert!(
        first.starts_with("error: ") && first.contains("--no-such-flag"),
        "{first}"
    );
    assert!(lines.any(|line| line.contains("--help")), "{stderr}");
    assert!(serde_json::from_str::<Value>(&stderr).is_err());
}

#[test]
fn a_script_gets_json_errors_when_either_output_is_not_a_terminal() {
    for terminals in [PIPED, STDERR_PIPED, STDOUT_PIPED] {
        let (code, output) = dfs(&["--no-such-flag"], terminals, false);
        assert_eq!((code, &output.error()["kind"]), (2, &json!("usage")));
        assert!(!output.stderr.text().contains(ESCAPE));
    }
    // Piping something in does not make the reader of the output a script.
    let (_, output) = dfs(&["--no-such-flag"], STDIN_PIPED, true);
    assert!(output.stderr.text().starts_with("error: "));
}

#[test]
fn a_value_that_is_not_allowed_is_a_usage_error_naming_the_allowed_ones() {
    let (code, output) = dfs(&["--format", "xml"], PIPED, false);
    let error = output.error();
    let message = error["message"].as_str().unwrap();

    assert_eq!(code, 2);
    assert_eq!(error["kind"], "usage");
    assert!(message.contains("'xml'"), "{message}");
    assert!(message.contains("json, ndjson, csv, table"), "{message}");
    assert_eq!(output.stdout.text(), "");
}

/// clap lists what is missing on the lines after its first: the message keeps them.
#[test]
fn a_usage_error_keeps_the_whole_problem_in_one_line() {
    let refused = clap::Command::new("dfs")
        .arg(clap::Arg::new("path").required(true))
        .arg(clap::Arg::new("output").long("output").required(true))
        .try_get_matches_from(["dfs"])
        .expect_err("two arguments are missing");

    let failure = Failure::from(&refused);

    assert_eq!(failure.exit_code(), 2);
    assert!(failure.message().contains("<path>"), "{failure}");
    assert!(failure.message().contains("--output"), "{failure}");
    assert!(!failure.message().contains('\n') && !failure.message().starts_with("error"));
    assert!(failure.hint().is_some_and(|hint| hint.contains("Usage:")));
}

#[test]
fn a_flag_without_its_value_and_a_stray_word_are_usage_errors() {
    for arguments in [&["--profile"][..], &["stray"], &["--verbose=maybe"]] {
        let (code, output) = dfs(arguments, PIPED, false);
        assert_eq!(
            (code, &output.error()["kind"]),
            (2, &json!("usage")),
            "{arguments:?}"
        );
        assert_eq!(output.stdout.text(), "", "{arguments:?}");
    }
}

// -------------------------------------------------------------------- colour

#[test]
fn colour_appears_only_on_a_terminal_without_no_color() {
    let help = dfs(&["--help"], TERMINAL, false).1.stdout.text();
    let error = dfs(&["--no-such-flag"], TERMINAL, false).1.stderr.text();
    assert!(help.contains("\u{1b}["), "{help:?}");
    assert!(error.starts_with("\u{1b}["), "{error:?}");
    assert!(error.contains("error:"), "{error:?}");

    for arguments in [
        &[][..],
        &["--help"],
        &["-h"],
        &["--version"],
        &["--no-such-flag"],
    ] {
        for (terminals, no_color) in [(TERMINAL, true), (PIPED, false), (PIPED, true)] {
            let (_, output) = dfs(arguments, terminals, no_color);
            for written in [output.stdout.text(), output.stderr.text()] {
                assert!(!written.contains(ESCAPE), "{arguments:?} {written:?}");
            }
        }
    }
}

#[test]
fn each_channel_decides_its_own_colour() {
    let piped_help = dfs(&["--help"], STDOUT_PIPED, false).1.stdout.text();
    let terminal_help = dfs(&["--help"], STDERR_PIPED, false).1.stdout.text();

    assert!(!piped_help.contains(ESCAPE));
    assert!(terminal_help.contains(ESCAPE));
}

#[test]
fn colour_changes_no_word_of_the_output() {
    let coloured = dfs(&["--help"], TERMINAL, false).1.stdout.text();
    let plain = dfs(&["--help"], TERMINAL, true).1.stdout.text();

    assert_ne!(coloured, plain);
    assert_eq!(anstream::adapter::strip_str(&coloured).to_string(), plain);
}

// ------------------------------------------------------- help, version, flags

#[test]
fn help_and_version_go_to_stdout_and_succeed() {
    let (code, output) = dfs(&["--help"], PIPED, false);
    let help = output.stdout.text();
    assert_eq!((code, output.stderr.text().as_str()), (0, ""));
    assert!(help.contains("Usage: dfs [OPTIONS]"));
    for flag in [
        "--profile <NAME>",
        "--format <FORMAT>",
        "-v, --verbose",
        "-h, --help",
    ] {
        assert!(help.contains(flag), "{flag} should be in the help");
    }

    let (code, output) = dfs(&["--version"], PIPED, false);
    assert_eq!((code, output.stderr.text().as_str()), (0, ""));
    assert_eq!(
        output.stdout.text(),
        concat!("dfs ", env!("CARGO_PKG_VERSION"), "\n")
    );
}

#[test]
fn without_a_command_dfs_shows_its_help() {
    let (code, output) = dfs(&[], PIPED, false);
    let (_, with_flags) = dfs(&["--verbose", "--format", "csv"], PIPED, false);
    let help = output.stdout.text();

    assert_eq!((code, output.stderr.text().as_str()), (0, ""));
    assert!(help.contains("Usage: dfs [OPTIONS]"));
    assert_eq!(with_flags.stdout.text(), help);
}

#[test]
fn the_global_flags_are_parsed() {
    assert_eq!(options(&[]), GlobalOptions::default());
    assert_eq!(
        options(&["--profile", "work", "--format", "csv", "--verbose"]),
        GlobalOptions {
            profile: Some("work".to_owned()),
            format: Some(Format::Csv),
            verbose: true,
            ..GlobalOptions::default()
        }
    );
    assert!(options(&["-v"]).verbose);
    for (name, format) in [
        ("json", Format::Json),
        ("ndjson", Format::Ndjson),
        ("csv", Format::Csv),
        ("table", Format::Table),
    ] {
        assert_eq!(options(&["--format", name]).format, Some(format));
    }
}

#[test]
fn the_shell_keeps_the_global_flags_for_its_commands() {
    let (shell, _) = shell(&["--profile", "work", "--format", "ndjson"], PIPED);

    assert_eq!(shell.options().profile.as_deref(), Some("work"));
    assert_eq!(shell.options().format, Some(Format::Ndjson));
    assert!(!shell.options().verbose);
}

// ------------------------------------------------------------------ terminals

#[test]
fn a_prompt_is_allowed_only_with_a_person_at_stdin_and_stdout() {
    let can_prompt = |terminals| shell(&[], terminals).0.can_prompt();

    assert!(can_prompt(TERMINAL));
    assert!(can_prompt(STDERR_PIPED));
    assert!(!can_prompt(STDIN_PIPED));
    assert!(!can_prompt(STDOUT_PIPED));
    assert!(!can_prompt(PIPED));
}

#[test]
fn the_shell_knows_what_stdout_is() {
    let output = Output::default();
    let on_terminal = Shell::new(output.io(TERMINAL, false));
    let without_colour = Shell::new(output.io(TERMINAL, true));
    let piped = Shell::new(output.io(PIPED, false));

    assert!(on_terminal.stdout_is_terminal() && on_terminal.stdout_is_coloured());
    assert!(without_colour.stdout_is_terminal() && !without_colour.stdout_is_coloured());
    assert!(!piped.stdout_is_terminal() && !piped.stdout_is_coloured());
    assert!(!on_terminal.reporter().is_structured());
    assert!(piped.reporter().is_structured());
}

#[test]
fn data_goes_to_stdout_and_nothing_else_does() {
    let (mut shell, output) = shell(&[], PIPED);

    writeln!(shell.stdout(), r#"{{"rows":[]}}"#).unwrap();
    shell.report(&Failure::usage("no such thing"));

    assert_eq!(output.stdout.text(), "{\"rows\":[]}\n");
    assert_eq!(output.error()["message"], "no such thing");
}

// -------------------------------------------------------------- verbose logs

#[tokio::test]
async fn verbose_logs_each_request_with_its_timing_and_never_the_credentials() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(LIVE_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(status_envelope(20000, "Ok.")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ACCOUNT_PATH))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(status_envelope(40100, "You are not authorized.")),
        )
        .mount(&server)
        .await;
    let (shell, output) = shell(&["--verbose"], PIPED);
    let client = client_of(&shell, &server.uri());

    client
        .post(LIVE, &json!([{ "keyword": "rust cli" }]))
        .await
        .unwrap();
    let rejected = client.get("appendix/user_data").await.unwrap_err();
    shell.report(&Failure::from(rejected));

    let stderr = output.stderr.text();
    let lines: Vec<&str> = stderr.lines().collect();
    let live = format!("POST {}{LIVE_PATH}", server.uri());
    let account = format!("GET {}{ACCOUNT_PATH}", server.uri());
    assert_eq!(lines.len(), 5, "{stderr}");
    assert_eq!(lines[0], format!("request: {live}"));
    let time = lines[1]
        .strip_prefix(&format!("response: {live} HTTP 200 in "))
        .and_then(|rest| rest.strip_suffix(" ms"))
        .unwrap_or_else(|| panic!("no timing in {:?}", lines[1]));
    assert!(time.parse::<u64>().is_ok(), "{time:?}");
    assert_eq!(lines[2], format!("request: {account}"));
    assert!(lines[3].starts_with(&format!("response: {account} HTTP 401 in ")));
    assert_eq!(
        serde_json::from_str::<Value>(lines[4]).unwrap()["kind"],
        "credentials"
    );

    // The credentials did go out, and they are nowhere in what was printed.
    let sent = server.received_requests().await.unwrap();
    assert_eq!(
        sent[0].headers["authorization"],
        format!("Basic {AUTH_TOKEN}")
    );
    let printed = format!("{}{stderr}", output.stdout.text()).to_lowercase();
    for secret in [PASSWORD, AUTH_TOKEN, LOGIN, "authorization", "basic "] {
        assert!(
            !printed.contains(&secret.to_lowercase()),
            "{secret} is in {printed}"
        );
    }
    assert_eq!(output.stdout.text(), "");
}

#[tokio::test]
async fn verbose_says_when_a_request_got_no_response() {
    let base_url = closed_url();
    let (shell, output) = shell(&["-v"], PIPED);

    client_of(&shell, &base_url)
        .get("appendix/user_data")
        .await
        .unwrap_err();

    let stderr = output.stderr.text();
    let lines: Vec<&str> = stderr.lines().collect();
    let request = format!("GET {base_url}{ACCOUNT_PATH}");
    assert_eq!(lines[0], format!("request: {request}"));
    assert!(
        lines[1].starts_with(&format!("response: {request} no response after ")),
        "{stderr}"
    );
    assert!(!stderr.contains(PASSWORD) && !stderr.contains(AUTH_TOKEN));
}

#[tokio::test]
async fn without_verbose_no_request_is_logged() {
    let answer = ResponseTemplate::new(200).set_body_json(status_envelope(20000, "Ok."));
    let server = server_with(answer).await;
    let (shell, output) = shell(&[], PIPED);

    client_of(&shell, &server.uri())
        .get("appendix/user_data")
        .await
        .unwrap();

    assert_eq!(output.stderr.text(), "");
    assert_eq!(output.stdout.text(), "");
}

#[tokio::test]
async fn the_request_log_is_dimmed_on_a_colour_terminal_and_plain_elsewhere() {
    let answer = ResponseTemplate::new(200).set_body_json(status_envelope(20000, "Ok."));
    let server = server_with(answer).await;
    let (on_terminal, coloured) = shell(&["--verbose"], TERMINAL);
    let (in_a_pipe, plain) = shell(&["--verbose"], STDERR_PIPED);

    for shell in [&on_terminal, &in_a_pipe] {
        client_of(shell, &server.uri())
            .get("appendix/user_data")
            .await
            .unwrap();
    }

    assert!(coloured.stderr.text().starts_with("\u{1b}[2mrequest: GET "));
    assert!(plain.stderr.text().starts_with("request: GET "));
    assert!(!plain.stderr.text().contains(ESCAPE));
}

// --------------------------------------------------------- unexpected failures

/// A stdout that fails every write with this kind of error.
struct Failing(io::ErrorKind);

impl Write for Failing {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(self.0, "the reader is gone"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A stdout whose first write panics.
struct Panicking;

impl Write for Panicking {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("the writer gave up");
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A stdout that hands its data over only when it is flushed, as a pipe's buffer does.
#[derive(Default)]
struct Buffered {
    pending: Vec<u8>,
    delivered: Capture,
}

impl Write for Buffered {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let pending = std::mem::take(&mut self.pending);
        self.delivered.write_all(&pending)
    }
}

fn run_with_stdout(stdout: impl Write + Send + 'static) -> (u8, Output) {
    let output = Output::default();
    let io = Io {
        stdout: Box::new(stdout),
        ..output.io(PIPED, false)
    };
    (run(["dfs", "--help"], io), output)
}

#[test]
fn buffered_data_reaches_stdout_when_the_command_is_over() {
    let stdout = Buffered::default();
    let delivered = stdout.delivered.clone();

    let (code, _) = run_with_stdout(stdout);

    assert_eq!(code, 0);
    assert!(delivered.text().contains("Usage: dfs"));
}

#[test]
fn a_reader_that_stopped_listening_is_not_a_failure() {
    let (code, output) = run_with_stdout(Failing(io::ErrorKind::BrokenPipe));

    assert_eq!(code, 0);
    assert_eq!(output.stderr.text(), "");
}

#[test]
fn output_that_cannot_be_written_is_an_unexpected_failure() {
    let (code, output) = run_with_stdout(Failing(io::ErrorKind::StorageFull));
    let error = output.error();

    assert_eq!(code, 1);
    assert_eq!(error["kind"], "unexpected");
    assert_eq!(
        error["message"],
        "cannot write to stdout: the reader is gone"
    );
    assert_eq!(error["retryable"], false);
}

#[test]
fn a_panic_is_an_unexpected_failure_that_asks_for_a_bug_report() {
    let (code, output) = run_with_stdout(Panicking);
    let error = output.error();

    assert_eq!(code, 1);
    assert_eq!(error["kind"], "unexpected");
    assert_eq!(
        error["message"],
        "dfs stopped on an internal error: the writer gave up"
    );
    assert!(error["hint"].as_str().unwrap().ends_with("/issues"));
}

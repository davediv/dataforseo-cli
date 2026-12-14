//! Runs the command shell in-process, with captured output and a pretend terminal.
//!
//! Requests go to a local wiremock server on 127.0.0.1 (or to a closed local port).
//! Nothing here contacts DataForSEO or spends money.

use std::io::{self, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use clap::Parser;
use dataforseo_cli::cli::{Cli, Format, GlobalOptions};
use dataforseo_cli::exit::{self, FailureKind};
use dataforseo_cli::failure::Failure;
use dataforseo_cli::run;
use dataforseo_cli::shell::{Io, Shell};
use dataforseo_client::ErrorKind;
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

/// What a run wrote.
#[derive(Clone, Default)]
struct Output {
    stdout: Capture,
    stderr: Capture,
}

impl Output {
    fn io(&self, terminals: Terminals, no_color: bool) -> Io {
        Io {
            stdout: Box::new(self.stdout.clone()),
            stderr: Box::new(self.stderr.clone()),
            stdin_is_terminal: terminals.stdin,
            stdout_is_terminal: terminals.stdout,
            stderr_is_terminal: terminals.stderr,
            no_color,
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

/// Runs `dfs` with these arguments and returns its exit code, stdout and stderr.
fn dfs(arguments: &[&str], terminals: Terminals, no_color: bool) -> (u8, String, String) {
    let output = Output::default();
    let code = run(
        std::iter::once("dfs").chain(arguments.iter().copied()),
        output.io(terminals, no_color),
    );
    (code, output.stdout.text(), output.stderr.text())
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

/// A server that gives every request this answer.
async fn server_answering(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any()).respond_with(answer).mount(&server).await;
    server
}

/// The failure a call to `base_url` ends in, as the shell reports it.
async fn failure_at(base_url: &str) -> Failure {
    let (shell, _) = shell(&[], PIPED);
    let client = shell
        .client(LOGIN, PASSWORD)
        .base_url(base_url)
        .build()
        .expect("the client builds");
    let error = client
        .get("appendix/user_data")
        .await
        .expect_err("the call fails");
    Failure::from(error)
}

async fn failure_of(status: u16, code: u32, message: &str) -> Failure {
    let answer = ResponseTemplate::new(status).set_body_json(error_envelope(code, message));
    failure_at(&server_answering(answer).await.uri()).await
}

// ---------------------------------------------------------------- exit codes

#[test]
fn the_exit_codes_are_those_of_the_exit_code_table() {
    let failures: Vec<(u8, &str)> = FailureKind::ALL
        .iter()
        .map(|kind| (kind.exit_code(), kind.name()))
        .collect();

    assert_eq!(exit::SUCCESS, 0);
    assert_eq!(
        failures,
        [
            (1, "unexpected"),
            (2, "usage"),
            (3, "credentials"),
            (4, "api_rejection"),
            (5, "partial_failure"),
            (6, "wait_limit"),
            (7, "cost_cap"),
            (8, "network"),
        ]
    );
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

    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let network = failure_at(&format!("http://127.0.0.1:{port}")).await;
    assert_eq!(network.exit_code(), 8);
    assert_eq!(network.api_code(), None);
    assert!(network.is_retryable());

    let page = ResponseTemplate::new(200).set_body_raw("<html>Hello</html>", "text/html");
    let unexpected = failure_at(&server_answering(page).await.uri()).await;
    assert_eq!(unexpected.exit_code(), 1);
    assert!(!unexpected.is_retryable());
}

// ---------------------------------------------------------- the failure text

#[test]
fn the_structured_error_is_one_json_object_on_one_line() {
    let rejected =
        Failure::new(FailureKind::ApiRejection, "Invalid Field: 'keyword'.").with_api_code(40501);
    let network = Failure::new(FailureKind::Network, "connection refused").retryable(true);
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
    let (code, stdout, stderr) = dfs(&["--no-such-flag"], PIPED, false);

    assert_eq!(code, 2);
    assert_eq!(stdout, "");
    assert_eq!(
        serde_json::from_str::<Value>(&stderr).unwrap(),
        json!({
            "kind": "usage",
            "message": "unexpected argument '--no-such-flag' found",
            "hint": "Usage: dfs [OPTIONS]\nFor more information, try '--help'.",
            "retryable": false,
        })
    );
    assert_eq!(stderr.lines().count(), 1);
}

#[test]
fn on_a_terminal_an_error_is_a_readable_line() {
    let (code, stdout, stderr) = dfs(&["--no-such-flag"], TERMINAL, true);

    assert_eq!(code, 2);
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "error: unexpected argument '--no-such-flag' found\n\
         Usage: dfs [OPTIONS]\n\
         For more information, try '--help'.\n"
    );
}

#[test]
fn a_script_gets_json_errors_when_either_output_is_not_a_terminal() {
    let only_stderr_piped = Terminals {
        stderr: false,
        ..TERMINAL
    };
    let only_stdout_piped = Terminals {
        stdout: false,
        ..TERMINAL
    };
    let only_stdin_piped = Terminals {
        stdin: false,
        ..TERMINAL
    };

    for terminals in [PIPED, only_stderr_piped, only_stdout_piped] {
        let (code, _, stderr) = dfs(&["--no-such-flag"], terminals, false);
        let error: Value = serde_json::from_str(&stderr).expect("stderr is JSON");
        assert_eq!((code, &error["kind"]), (2, &json!("usage")));
        assert!(!stderr.contains(ESCAPE));
    }
    // Piping something in does not make the reader of the output a script.
    let (_, _, stderr) = dfs(&["--no-such-flag"], only_stdin_piped, true);
    assert!(stderr.starts_with("error: unexpected argument"));
}

#[test]
fn a_value_that_is_not_allowed_is_a_usage_error_naming_the_allowed_ones() {
    let output = Output::default();
    let code = run(["dfs", "--format", "xml"], output.io(PIPED, false));
    let error = output.error();

    assert_eq!(code, 2);
    assert_eq!(error["kind"], "usage");
    assert_eq!(
        error["message"],
        "invalid value 'xml' for '--format <FORMAT>'"
    );
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .starts_with("[possible values: json, ndjson, csv, table]")
    );
    assert_eq!(output.stdout.text(), "");
}

#[test]
fn a_flag_without_its_value_and_a_stray_word_are_usage_errors() {
    for arguments in [&["--profile"][..], &["stray"], &["--verbose=maybe"]] {
        let (code, stdout, stderr) = dfs(arguments, PIPED, false);
        let error: Value = serde_json::from_str(&stderr).expect("stderr is JSON");
        assert_eq!(
            (code, &error["kind"]),
            (2, &json!("usage")),
            "{arguments:?}"
        );
        assert_eq!(stdout, "", "{arguments:?}");
    }
}

// -------------------------------------------------------------------- colour

#[test]
fn colour_appears_only_on_a_terminal_without_no_color() {
    let (_, help, _) = dfs(&["--help"], TERMINAL, false);
    let (_, _, error) = dfs(&["--no-such-flag"], TERMINAL, false);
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
            let (_, stdout, stderr) = dfs(arguments, terminals, no_color);
            assert!(!stdout.contains(ESCAPE), "{arguments:?} {stdout:?}");
            assert!(!stderr.contains(ESCAPE), "{arguments:?} {stderr:?}");
        }
    }
}

#[test]
fn each_channel_decides_its_own_colour() {
    let stdout_piped = Terminals {
        stdout: false,
        ..TERMINAL
    };
    let stderr_piped = Terminals {
        stderr: false,
        ..TERMINAL
    };

    let (_, piped_help, _) = dfs(&["--help"], stdout_piped, false);
    let (_, terminal_help, _) = dfs(&["--help"], stderr_piped, false);

    assert!(!piped_help.contains(ESCAPE));
    assert!(terminal_help.contains(ESCAPE));
}

#[test]
fn colour_changes_no_word_of_the_output() {
    let (_, coloured, _) = dfs(&["--help"], TERMINAL, false);
    let (_, plain, _) = dfs(&["--help"], TERMINAL, true);
    let mut stripped = String::new();
    let mut in_sequence = false;
    for character in coloured.chars() {
        match (in_sequence, character) {
            (false, ESCAPE) => in_sequence = true,
            (false, _) => stripped.push(character),
            (true, 'm') => in_sequence = false,
            (true, _) => {}
        }
    }

    assert_eq!(stripped, plain);
}

// ------------------------------------------------------- help, version, flags

#[test]
fn help_and_version_go_to_stdout_and_succeed() {
    let (code, help, stderr) = dfs(&["--help"], PIPED, false);
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert!(help.contains("Usage: dfs [OPTIONS]"));
    for flag in [
        "--profile <NAME>",
        "--format <FORMAT>",
        "-v, --verbose",
        "-h, --help",
    ] {
        assert!(help.contains(flag), "{flag} should be in the help");
    }

    let (code, version, stderr) = dfs(&["--version"], PIPED, false);
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert_eq!(version, concat!("dfs ", env!("CARGO_PKG_VERSION"), "\n"));
}

#[test]
fn without_a_command_dfs_shows_its_help() {
    let (code, stdout, stderr) = dfs(&[], PIPED, false);
    let (_, with_flags, _) = dfs(&["--verbose", "--format", "csv"], PIPED, false);

    assert_eq!((code, stderr.as_str()), (0, ""));
    assert!(stdout.contains("Usage: dfs [OPTIONS]"));
    assert_eq!(with_flags, stdout);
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
    assert!(can_prompt(Terminals {
        stderr: false,
        ..TERMINAL
    }));
    assert!(!can_prompt(Terminals {
        stdin: false,
        ..TERMINAL
    }));
    assert!(!can_prompt(Terminals {
        stdout: false,
        ..TERMINAL
    }));
    assert!(!can_prompt(PIPED));
}

#[test]
fn the_shell_knows_what_stdout_is() {
    let output = Output::default();
    let on_terminal = Shell::new(output.io(TERMINAL, false));
    let without_colour = Shell::new(output.io(TERMINAL, true));
    let piped = Shell::new(output.io(PIPED, false));

    assert!(on_terminal.stdout_is_terminal() && on_terminal.stdout_is_colored());
    assert!(without_colour.stdout_is_terminal() && !without_colour.stdout_is_colored());
    assert!(!piped.stdout_is_terminal() && !piped.stdout_is_colored());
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
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "0.1.20250101",
            "status_code": 20000,
            "status_message": "Ok.",
            "time": "0.1 sec.",
            "cost": 0.002,
            "tasks_count": 0,
            "tasks_error": 0,
            "tasks": [],
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ACCOUNT_PATH))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(error_envelope(40100, "You are not authorized.")),
        )
        .mount(&server)
        .await;
    let (shell, output) = shell(&["--verbose"], PIPED);
    let client = shell
        .client(LOGIN, PASSWORD)
        .base_url(server.uri())
        .build()
        .unwrap();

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
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let (shell, output) = shell(&["-v"], PIPED);
    let client = shell
        .client(LOGIN, PASSWORD)
        .base_url(&base_url)
        .build()
        .unwrap();

    client.get("appendix/user_data").await.unwrap_err();

    let stderr = output.stderr.text();
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines[0], format!("request: GET {base_url}{ACCOUNT_PATH}"));
    assert!(
        lines[1].starts_with(&format!(
            "response: GET {base_url}{ACCOUNT_PATH} no response after "
        )),
        "{stderr}"
    );
    assert!(!stderr.contains(PASSWORD) && !stderr.contains(AUTH_TOKEN));
}

#[tokio::test]
async fn without_verbose_no_request_is_logged() {
    let answer = ResponseTemplate::new(200).set_body_json(error_envelope(20000, "Ok."));
    let server = server_answering(answer).await;
    let (shell, output) = shell(&[], PIPED);
    let client = shell
        .client(LOGIN, PASSWORD)
        .base_url(server.uri())
        .build()
        .unwrap();

    client.get("appendix/user_data").await.unwrap();

    assert_eq!(output.stderr.text(), "");
    assert_eq!(output.stdout.text(), "");
}

#[tokio::test]
async fn the_request_log_is_dimmed_on_a_colour_terminal_and_plain_elsewhere() {
    let answer = ResponseTemplate::new(200).set_body_json(error_envelope(20000, "Ok."));
    let server = server_answering(answer).await;
    let (on_terminal, coloured) = shell(&["--verbose"], TERMINAL);
    let (in_a_pipe, plain) = shell(
        &["--verbose"],
        Terminals {
            stderr: false,
            ..TERMINAL
        },
    );

    for shell in [&on_terminal, &in_a_pipe] {
        let client = shell
            .client(LOGIN, PASSWORD)
            .base_url(server.uri())
            .build()
            .unwrap();
        client.get("appendix/user_data").await.unwrap();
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

fn run_with_stdout(stdout: impl Write + Send + 'static) -> (u8, Output) {
    let output = Output::default();
    let io = Io {
        stdout: Box::new(stdout),
        ..output.io(PIPED, false)
    };
    (run(["dfs", "--help"], io), output)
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

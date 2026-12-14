//! Runs the built `dfs` binary and checks what it prints and how it exits.

use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

/// Every way to invoke the commands that exist so far, with the exit code of each.
const INVOCATIONS: &[(&[&str], i32)] = &[
    (&[], 0),
    (&["--help"], 0),
    (&["-h"], 0),
    (&["--version"], 0),
    (&["-V"], 0),
    (&["--verbose"], 0),
    (&["-v"], 0),
    (&["--profile", "work"], 0),
    (&["--format", "csv"], 0),
    (&["--profile", "work", "--format", "table", "--verbose"], 0),
    (&["--format", "xml"], 2),
    (&["--profile"], 2),
    (&["--no-such-flag"], 2),
    (&["stray"], 2),
];

/// The longest any of these invocations may run before it counts as waiting for input.
const PATIENCE: Duration = Duration::from_secs(20);

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dfs"));
    // Colour settings of whoever runs the tests must not reach the binary.
    command
        .args(args)
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("FORCE_COLOR");
    command
}

/// Runs `dfs` with stdin closed, and stdout and stderr captured.
fn dfs(args: &[&str]) -> Output {
    command(args).output().expect("the dfs binary should run")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("the output is UTF-8")
}

#[test]
fn version_prints_the_binary_name_and_the_package_version() {
    let output = dfs(&["--version"]);

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        concat!("dfs ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn help_exits_successfully_and_prints_usage() {
    let output = dfs(&["--help"]);

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
}

#[test]
fn help_lists_the_global_flags() {
    let help = text(&dfs(&["--help"]).stdout);

    for flag in ["--profile <NAME>", "--format <FORMAT>", "-v, --verbose"] {
        assert!(help.contains(flag), "{flag} should be in the help");
    }
}

#[test]
fn an_unknown_flag_exits_2_with_one_json_error_and_nothing_on_stdout() {
    let output = dfs(&["--no-such-flag"]);
    let stderr = text(&output.stderr);
    let error: Value = serde_json::from_str(&stderr).expect("stderr is one JSON document");

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(stderr.lines().count(), 1);
    assert_eq!(error["kind"], "usage");
    assert_eq!(
        error["message"],
        "unexpected argument '--no-such-flag' found"
    );
    assert_eq!(error["retryable"], false);
    assert!(error.get("api_code").is_none());
}

#[test]
fn a_format_that_does_not_exist_exits_2_and_names_the_formats() {
    let output = dfs(&["--format", "xml"]);
    let error: Value = serde_json::from_slice(&output.stderr).expect("stderr is JSON");

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(error["kind"], "usage");
    assert!(
        error["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("json, ndjson, csv, table"))
    );
}

#[test]
fn every_invocation_exits_with_its_code() {
    for (args, code) in INVOCATIONS {
        let output = dfs(args);

        assert_eq!(output.status.code(), Some(*code), "dfs {args:?}");
        if *code != 0 {
            assert!(output.stdout.is_empty(), "dfs {args:?} wrote to stdout");
        }
    }
}

#[test]
fn piped_output_has_no_escape_sequences_whatever_the_environment_asks_for() {
    let environments: [&[(&str, &str)]; 4] = [
        &[],
        &[("NO_COLOR", "1")],
        &[("CLICOLOR_FORCE", "1")],
        &[("FORCE_COLOR", "1"), ("TERM", "xterm-256color")],
    ];

    for (args, _) in INVOCATIONS {
        for environment in environments {
            let output = command(args)
                .envs(environment.iter().copied())
                .output()
                .expect("the dfs binary should run");

            for stream in [&output.stdout, &output.stderr] {
                assert!(
                    !stream.contains(&0x1b),
                    "dfs {args:?} with {environment:?} printed an escape sequence"
                );
            }
        }
    }
}

/// With stdin left open and never written to, a command that read from it would never end.
#[test]
fn no_invocation_waits_for_input() {
    for (args, code) in INVOCATIONS {
        let mut child = command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the dfs binary should start");
        let started = Instant::now();

        let status = loop {
            if let Some(status) = child.try_wait().expect("the child can be waited for") {
                break status;
            }
            if started.elapsed() > PATIENCE {
                child.kill().expect("the child can be stopped");
                panic!("dfs {args:?} was still running after {PATIENCE:?}: it waits for input");
            }
            thread::sleep(Duration::from_millis(5));
        };

        assert_eq!(status.code(), Some(*code), "dfs {args:?}");
    }
}

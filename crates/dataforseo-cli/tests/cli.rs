//! Runs the built `dfs` binary and checks what a real process prints and how it exits.
//!
//! What the shell writes for each case is checked in-process, in `shell.rs`. Here are the
//! things only a process shows: its environment, its real streams and its exit status.

use std::io::{self, Write};
use std::process::{self, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use dataforseo_cli::env::Env;
use dataforseo_cli::shell::Io;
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
    (&["--sandbox"], 0),
    (&["account"], 3),
    (&["api"], 2),
    (
        &["api", "serp/google/organic/live/advanced", "keyword=x"],
        3,
    ),
    (&["--sandbox", "api", "appendix/user_data"], 3),
    (
        &[
            "api",
            "serp/google/organic/live/advanced",
            "location_code=abc",
        ],
        2,
    ),
    (&["api", "serp/google/organic/live/advanced", "keywrd=x"], 2),
    (
        &[
            "api",
            "serp/google/organic/live/advanced",
            "keyword=x",
            "--dry-run",
        ],
        0,
    ),
    (&["api", "serp/not/a/real/path", "--dry-run"], 0),
    (
        &[
            "api",
            "serp/google/organic/live/advanced",
            "--full",
            "--dry-run",
        ],
        0,
    ),
    (
        &["api", "serp/google/organic/live/advanced", "--jq", ".["],
        2,
    ),
    (
        &[
            "api",
            "serp/google/organic/live/advanced",
            "--format",
            "xml",
        ],
        2,
    ),
    (&["--format", "csv", "search", "serp"], 0),
    (
        &[
            "api",
            "serp/google/organic/live/advanced",
            "--dry-run",
            "--fields",
            "method",
        ],
        0,
    ),
    (&["api", "appendix/user_data", "--method", "put"], 2),
    (&["auth"], 2),
    (&["auth", "--help"], 0),
    (&["auth", "status"], 3),
    (&["auth", "--profile", "work", "status"], 3),
    (&["auth", "logout"], 0),
    (&["auth", "login", "--password", "x"], 2),
    (&["auth", "login", "--login", "me@example.com"], 2),
    (&["config", "list"], 0),
    (&["describe", "serp/google/organic/live/advanced"], 0),
    (&["describe", "serp/google/organik/live"], 2),
    (&["describe"], 2),
    (&["search", "keyword", "difficulty"], 0),
    (&["search", "zzzqqq"], 0),
    (&["search"], 2),
    (&["search", "serp", "--limit", "0"], 2),
    (&["config", "get", "cost-cap"], 0),
    (&["config", "set", "cost-cap", "-1"], 2),
    (&["config", "set", "colour", "blue"], 2),
];

/// The longest any of these invocations may run before it counts as waiting for input.
const PATIENCE: Duration = Duration::from_secs(20);

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dfs"));
    // Colour settings and credentials of whoever runs the tests must not reach the binary,
    // and neither must their config file: this directory is never created.
    let config_dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-config");
    command
        .args(args)
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("FORCE_COLOR")
        .env_remove("DATAFORSEO_LOGIN")
        .env_remove("DATAFORSEO_PASSWORD")
        .env_remove("DATAFORSEO_PROFILE")
        .env("DATAFORSEO_CONFIG_DIR", config_dir);
    command
}

/// Runs `dfs` with stdin closed, and stdout and stderr captured.
fn dfs(args: &[&str]) -> Output {
    command(args).output().expect("the dfs binary should run")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("the output is UTF-8")
}

/// What every invocation must do, however it was started: exit with its code, and keep
/// stdout for data, so a failure writes nothing there.
fn check(args: &[&str], code: i32, output: &Output) {
    assert_eq!(output.status.code(), Some(code), "dfs {args:?}");
    if code != 0 {
        assert!(output.stdout.is_empty(), "dfs {args:?} wrote to stdout");
    }
}

#[test]
fn an_unknown_flag_exits_2_with_one_json_error_and_nothing_on_stdout() {
    let output = dfs(&["--no-such-flag"]);
    let stderr = text(&output.stderr);
    let error: Value = serde_json::from_str(&stderr).expect("stderr is one JSON document");

    check(&["--no-such-flag"], 2, &output);
    assert_eq!(stderr.lines().count(), 1);
    assert_eq!(error["kind"], "usage");
    assert!(error["message"].is_string());
    assert_eq!(error["retryable"], false);
}

#[test]
fn piped_output_has_no_escape_sequences_whatever_the_environment_asks_for() {
    let environments: [&[(&str, &str)]; 4] = [
        &[],
        &[("NO_COLOR", "1")],
        &[("CLICOLOR_FORCE", "1")],
        &[("FORCE_COLOR", "1"), ("TERM", "xterm-256color")],
    ];

    for (args, code) in INVOCATIONS {
        for environment in environments {
            let output = command(args)
                .envs(environment.iter().copied())
                .output()
                .expect("the dfs binary should run");

            check(args, *code, &output);
            for stream in [&output.stdout, &output.stderr] {
                assert!(
                    !stream.contains(&0x1b),
                    "dfs {args:?} with {environment:?} printed an escape sequence"
                );
            }
        }
    }
}

/// Set in the copy of this test binary that plays `dfs` in
/// [`a_panic_reaches_a_script_as_one_json_error`].
const PANICKING_CHILD: &str = "DFS_TEST_PANICKING_CHILD";

/// A stdout that panics when it is written to, as a bug in a command would.
struct Panicking;

impl Write for Panicking {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("the writer gave up");
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Rust prints its own report when something panics, and the test harness hides it from
/// a test that runs in-process. So this test starts itself again as a child, and the
/// child is `dfs` with a stdout that panics: its stderr is a real one.
#[test]
fn a_panic_reaches_a_script_as_one_json_error() {
    if std::env::var_os(PANICKING_CHILD).is_some() {
        let io = Io {
            stdin: Box::new(io::empty()),
            stdout: Box::new(Panicking),
            stderr: Box::new(io::stderr()),
            stdin_is_terminal: false,
            stdout_is_terminal: false,
            stderr_is_terminal: false,
            no_color: false,
            env: Env::new(),
        };
        process::exit(dataforseo_cli::run_process(["dfs", "--help"], io).into());
    }

    let child = Command::new(std::env::current_exe().expect("this test binary has a path"))
        .args(["a_panic_reaches_a_script_as_one_json_error", "--exact"])
        .arg("--nocapture")
        .env(PANICKING_CHILD, "1")
        .env("RUST_BACKTRACE", "1")
        .output()
        .expect("the test binary should run again");
    let stderr = text(&child.stderr);
    let error: Value = serde_json::from_str(&stderr).expect("stderr is one JSON document");
    let message = error["message"].as_str().expect("the error has a message");

    assert_eq!(child.status.code(), Some(1));
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert_eq!(error["kind"], "unexpected");
    assert!(message.contains("the writer gave up"), "{message}");
    assert!(message.contains("cli.rs:"), "{message}");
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

        while child
            .try_wait()
            .expect("the child can be waited for")
            .is_none()
        {
            if started.elapsed() > PATIENCE {
                child.kill().expect("the child can be stopped");
                panic!("dfs {args:?} was still running after {PATIENCE:?}: it waits for input");
            }
            thread::sleep(Duration::from_millis(5));
        }

        let output = child.wait_with_output().expect("the output can be read");
        check(args, *code, &output);
    }
}

#[test]
fn the_jq_filter_needs_no_jq_on_the_path() {
    let args = [
        "api",
        "serp/google/organic/live/advanced",
        "keyword=x",
        "--dry-run",
        "--jq",
        "[.method, (.body | length)]",
    ];
    let output = command(&args).env("PATH", "").output().expect("dfs runs");

    check(&args, 0, &output);
    assert_eq!(text(&output.stdout), "[\"POST\",1]\n");
}

/// Runs `dfs` with its stdout on a pseudo-terminal, as a person runs it, and returns what
/// it wrote there, with the terminal's `\r\n` line ends turned back into `\n`.
#[cfg(unix)]
fn on_a_terminal(args: &[&str], no_color: bool) -> String {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use std::io::{ErrorKind, Read};
    use std::sync::mpsc;

    let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a pseudo-terminal");
    grantpt(&controller).expect("access to the terminal");
    unlockpt(&controller).expect("the terminal unlocked");
    let name = ptsname(&controller, Vec::new()).expect("the terminal's name");
    let terminal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(name.to_str().expect("a UTF-8 name"))
        .expect("the terminal opens");

    let mut command = command(args);
    if no_color {
        command.env("NO_COLOR", "1");
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(terminal)
        .stderr(Stdio::null())
        .spawn()
        .expect("dfs runs");
    // The command holds the terminal open: without it, reading ends once dfs has exited.
    drop(command);

    let (sender, receiver) = mpsc::channel();
    let mut controller = std::fs::File::from(controller);
    std::thread::spawn(move || {
        let mut shown = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            match controller.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => shown.extend_from_slice(&buffer[..read]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                // Linux answers EIO once the other end is closed.
                Err(_) => break,
            }
        }
        let _ = sender.send(shown);
    });
    assert!(child.wait().expect("dfs exits").success(), "dfs {args:?}");
    let shown = receiver
        .recv_timeout(PATIENCE)
        .expect("the terminal closes");
    text(&shown).replace("\r\n", "\n")
}

#[cfg(unix)]
#[test]
fn json_is_indented_on_a_terminal_and_compact_when_piped() {
    let args = [
        "api",
        "serp/google/organic/live/advanced",
        "keyword=x",
        "--dry-run",
    ];

    let shown = on_a_terminal(&args, false);
    let piped = text(&dfs(&args).stdout);

    assert!(
        shown.starts_with("{\n  \"method\": \"POST\",\n"),
        "{shown:?}"
    );
    assert!(piped.starts_with("{\"method\":\"POST\","), "{piped:?}");
    assert_eq!(piped.lines().count(), 1);
}

#[cfg(unix)]
#[test]
fn a_table_header_is_bold_on_a_terminal_unless_no_color_is_set() {
    let args = [
        "api",
        "serp/google/organic/live/advanced",
        "keyword=x",
        "--dry-run",
        "--format",
        "table",
    ];

    let coloured = on_a_terminal(&args, false);
    let plain = on_a_terminal(&args, true);

    assert!(coloured.starts_with("\u{1b}[1mmethod  "), "{coloured:?}");
    assert!(plain.starts_with("method  "), "{plain:?}");
    assert!(!plain.contains('\u{1b}'), "{plain:?}");
}

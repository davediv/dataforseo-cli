//! The `dfs` command line, as a library so that tests can run it in-process.
//!
//! This library is internal to the `dfs` binary. It is unsupported and
//! carries no stability promise: any release may change or remove anything in
//! it. The stable surface is the command line itself.
//!
//! [`run`] is the whole program. It runs every command inside one frame, the
//! [`shell::Shell`]: data goes to stdout and everything else to stderr, a
//! failure is reported once as a [`failure::Failure`], and the process exits
//! with the code of the failure's class ([`exit`]). The binary calls
//! [`run_process`], which is `run` for a process of its own.

mod bulk;
pub mod cli;
mod clock;
pub mod commands;
mod config;
mod credentials;
pub mod env;
pub mod exit;
pub mod failure;
mod files;
pub mod ledger;
mod locale;
mod lost;
mod output;
mod pages;
mod polished;
mod reference;
mod request;
pub mod shape;
pub mod shell;
mod suggest;
mod workflow;

use std::cell::Cell;
use std::ffi::OsString;
use std::panic::{self, AssertUnwindSafe};

use clap::{CommandFactory, Parser};

use crate::cli::Cli;
use crate::failure::Failure;
use crate::shell::{Io, Shell};

thread_local! {
    /// Where the last panic on this thread started, when [`run_process`] is in charge.
    static PANICKED_AT: Cell<Option<String>> = const { Cell::new(None) };
}

/// Runs `dfs` as a process of its own: [`run`], with panics kept off stderr.
///
/// When something panics, Rust prints its own report on the process's stderr, beside
/// the one failure `run` reports. A script that reads stderr as one JSON object could
/// not parse that. So the report is dropped here, and the place it named goes into the
/// failure. This changes the whole process, which is why `run` leaves it alone: tests
/// call `run` side by side, and need Rust's report when one of them fails.
pub fn run_process<I, T>(arguments: I, io: Io) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    panic::set_hook(Box::new(|panic| {
        let location = panic.location().map(ToString::to_string);
        // A thread that is ending has no storage left: its panic goes unnamed.
        let _ = PANICKED_AT.try_with(|at| at.set(location));
    }));
    run(arguments, io)
}

/// Runs `dfs` with these arguments, the program name first, and returns its exit code.
///
/// Nothing is read from or written to the process's own streams: `io` says where output
/// goes and which streams are terminals.
pub fn run<I, T>(arguments: I, io: Io) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let mut shell = Shell::new(io);
    // A panic unwinds through the shell, so the reporter is taken out first.
    let reporter = shell.reporter();
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        let outcome = execute(arguments, &mut shell);
        // Data written before a failure still reaches its reader.
        let flushed = shell.flush();
        outcome.and(flushed)
    }))
    .unwrap_or_else(|panic| {
        let location = PANICKED_AT.take();
        Err(Failure::from_panic(panic.as_ref(), location.as_deref()))
    });
    match outcome {
        Ok(()) => exit::SUCCESS,
        Err(failure) => {
            reporter.report(&failure);
            failure.exit_code()
        }
    }
}

/// Parses `arguments` and runs the command they name. `--help` and `--version` print their
/// answer.
fn execute<I, T>(arguments: I, shell: &mut Shell) -> Result<(), Failure>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(arguments) {
        Ok(cli) => cli,
        Err(error) if error.use_stderr() => return Err(Failure::from(&error)),
        // `--help` and `--version` are answers, not failures.
        Err(answer) => return shell.print(&answer.render()),
    };
    shell.set_options(cli.global);

    match cli.command {
        Some(command) => commands::execute(command, shell),
        // No command was given: show what there is.
        None => shell.print(&Cli::command().render_help()),
    }
}

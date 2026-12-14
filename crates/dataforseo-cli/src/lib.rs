//! The `dfs` command line, as a library so that tests can run it in-process.
//!
//! This library is internal to the `dfs` binary. It is unsupported and
//! carries no stability promise: any release may change or remove anything in
//! it. The stable surface is the command line itself.
//!
//! [`run`] is the whole program. It runs every command inside one frame, the
//! [`shell::Shell`]: data goes to stdout and everything else to stderr, a
//! failure is reported once as a [`failure::Failure`], and the process exits
//! with the code of the failure's class ([`exit`]).

pub mod cli;
pub mod exit;
pub mod failure;
pub mod shell;

use std::ffi::OsString;
use std::panic::{self, AssertUnwindSafe};

use clap::{CommandFactory, FromArgMatches};

use crate::cli::Cli;
use crate::failure::Failure;
use crate::shell::{Io, Shell};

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
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| execute(arguments, &mut shell)))
        .unwrap_or_else(|panic| Err(Failure::from_panic(panic.as_ref())));
    match outcome {
        Ok(()) => exit::SUCCESS,
        Err(failure) => {
            reporter.report(&failure);
            failure.exit_code()
        }
    }
}

fn execute<I, T>(arguments: I, shell: &mut Shell) -> Result<(), Failure>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let mut command = Cli::command();
    let matches = match command.try_get_matches_from_mut(arguments) {
        Ok(matches) => matches,
        Err(error) if error.use_stderr() => return Err(Failure::from(&error)),
        // `--help` and `--version` are answers, not failures.
        Err(answer) => return shell.print(&answer.render()),
    };
    let cli = Cli::from_arg_matches(&matches).map_err(|error| Failure::from(&error))?;
    shell.set_options(cli.global);

    // No command was given: show what there is.
    shell.print(&command.render_help())
}

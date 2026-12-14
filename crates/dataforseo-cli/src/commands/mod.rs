//! The commands of `dfs`, one module each. Each module holds its command's flags and what
//! the command does.

pub mod auth;

use crate::cli::Command;
use crate::failure::Failure;
use crate::shell::Shell;

/// Runs a command.
pub fn execute(command: Command, shell: &mut Shell) -> Result<(), Failure> {
    match command {
        Command::Auth(command) => auth::execute(command, shell),
    }
}

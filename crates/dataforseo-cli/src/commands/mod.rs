//! The commands of `dfs`, one module each. Each module holds its command's flags and what
//! the command does.

pub mod account;
pub mod api;
pub mod auth;
pub mod config;
pub mod describe;
pub mod geo;
pub mod runs;
pub mod search;
pub mod serp;

use crate::cli::Command;
use crate::failure::Failure;
use crate::reference::List;
use crate::shell::Shell;

/// Runs a command.
pub fn execute(command: Command, shell: &mut Shell) -> Result<(), Failure> {
    match command {
        Command::Account => account::execute(shell),
        Command::Api(args) => api::execute(args, shell),
        Command::Auth(command) => auth::execute(command, shell),
        Command::Config(command) => config::execute(command, shell),
        Command::Describe(args) => describe::execute(args, shell),
        Command::Languages(args) => geo::execute(List::Languages, args, shell),
        Command::Locations(args) => geo::execute(List::Locations, args, shell),
        Command::Runs(command) => runs::execute(command, shell),
        Command::Search(args) => search::execute(args, shell),
        Command::Serp(command) => serp::execute(command, shell),
    }
}

use std::process::ExitCode;

use dataforseo_cli::shell::Io;

fn main() -> ExitCode {
    ExitCode::from(dataforseo_cli::run(std::env::args_os(), Io::from_process()))
}

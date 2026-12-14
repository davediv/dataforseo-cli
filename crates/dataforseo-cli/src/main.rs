use std::process::ExitCode;

use dataforseo_cli::shell::Io;

fn main() -> ExitCode {
    let code = dataforseo_cli::run_process(std::env::args_os(), Io::from_process());
    ExitCode::from(code)
}

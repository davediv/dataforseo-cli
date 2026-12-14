//! The frame every command runs in.
//!
//! - stdout carries data only. The summary, progress, warnings and errors go to stderr.
//! - Colour appears only on a terminal, and never when `NO_COLOR` is set.
//! - A script gets each failure as one JSON object; a person gets a readable line.
//! - Nothing prompts unless both stdin and stdout are terminals.

use std::env;
use std::io::{self, BufWriter, ErrorKind, IsTerminal, Write};
use std::sync::{Arc, Mutex, PoisonError};

use anstream::AutoStream;
use anstream::stream::{AsLockedWrite, RawStream};
use anstyle::{AnsiColor, Style};
use clap::builder::StyledStr;
use dataforseo_client::{Client, ClientBuilder, Event};

use crate::cli::GlobalOptions;
use crate::failure::Failure;

/// The label of a failure on a colour terminal.
const ERROR_STYLE: Style = Style::new()
    .bold()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red)));

/// The request log on a colour terminal: there, but out of the way.
const LOG_STYLE: Style = Style::new().dimmed();

/// How much data is gathered before it is handed to a stdout that is not a terminal.
const STDOUT_BUFFER: usize = 64 * 1024;

/// Where a run writes, and what it knows about the process it runs in.
///
/// [`Io::from_process`] describes the real process. A test builds its own to capture the
/// output and to stand in for a terminal.
pub struct Io {
    /// Where data goes.
    pub stdout: Box<dyn Write + Send>,
    /// Where everything else goes.
    pub stderr: Box<dyn Write + Send>,
    /// Whether stdin is a terminal, so a person could answer a prompt.
    pub stdin_is_terminal: bool,
    /// Whether stdout is a terminal.
    pub stdout_is_terminal: bool,
    /// Whether stderr is a terminal.
    pub stderr_is_terminal: bool,
    /// Whether `NO_COLOR` asks for no colour: it is set, and not to the empty string.
    pub no_color: bool,
}

impl Io {
    /// The process's own streams and environment.
    pub fn from_process() -> Self {
        let no_color = env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        let stdout_is_terminal = io::stdout().is_terminal();
        let stderr_is_terminal = io::stderr().is_terminal();
        Self {
            stdout: if stdout_is_terminal {
                stream(io::stdout(), coloured(stdout_is_terminal, no_color))
            } else {
                // Rust's own stdout hands over every line by itself, which is one system
                // call per row of data.
                Box::new(BufWriter::with_capacity(STDOUT_BUFFER, io::stdout()))
            },
            stderr: stream(io::stderr(), coloured(stderr_is_terminal, no_color)),
            stdin_is_terminal: io::stdin().is_terminal(),
            stdout_is_terminal,
            stderr_is_terminal,
            no_color,
        }
    }
}

/// Whether a stream shows colour: only a terminal does, and not when `NO_COLOR` is set.
const fn coloured(is_terminal: bool, no_color: bool) -> bool {
    is_terminal && !no_color
}

/// A process stream as a writer. One that shows colour goes through anstream, which makes
/// the escape sequences work on an old Windows console too.
fn stream<S>(raw: S, coloured: bool) -> Box<dyn Write + Send>
where
    S: RawStream + AsLockedWrite + Write + Send + 'static,
{
    if coloured {
        Box::new(AutoStream::always(raw))
    } else {
        Box::new(raw)
    }
}

/// What a command works with: the global flags, the two channels and what they are.
pub struct Shell {
    options: GlobalOptions,
    stdout: Box<dyn Write + Send>,
    stdout_is_terminal: bool,
    stdout_coloured: bool,
    stdin_is_terminal: bool,
    reporter: Reporter,
}

impl Shell {
    /// A shell over these streams, with no global flag set yet.
    pub fn new(io: Io) -> Self {
        Self {
            options: GlobalOptions::default(),
            stdout: io.stdout,
            stdout_is_terminal: io.stdout_is_terminal,
            stdout_coloured: coloured(io.stdout_is_terminal, io.no_color),
            stdin_is_terminal: io.stdin_is_terminal,
            reporter: Reporter {
                stderr: Arc::new(Mutex::new(io.stderr)),
                coloured: coloured(io.stderr_is_terminal, io.no_color),
                // Machine first: JSON unless a person is reading both channels.
                structured: !(io.stdout_is_terminal && io.stderr_is_terminal),
            },
        }
    }

    /// Sets the global flags, once the command line is parsed.
    pub fn set_options(&mut self, options: GlobalOptions) {
        self.options = options;
    }

    /// The global flags.
    pub fn options(&self) -> &GlobalOptions {
        &self.options
    }

    /// Where a command writes its data, and nothing else.
    ///
    /// A stdout that is not a terminal is buffered: the data reaches its reader when the
    /// buffer fills and when the command is over.
    pub fn stdout(&mut self) -> &mut (dyn Write + Send) {
        &mut *self.stdout
    }

    /// Hands buffered data to stdout. [`crate::run`] does it when the command is over.
    pub fn flush(&mut self) -> Result<(), Failure> {
        delivered(self.stdout.flush())
    }

    /// Whether stdout is a terminal, read by a person and not by a program.
    pub fn stdout_is_terminal(&self) -> bool {
        self.stdout_is_terminal
    }

    /// Whether output on stdout may use colour.
    pub fn stdout_is_coloured(&self) -> bool {
        self.stdout_coloured
    }

    /// Whether a command may ask the user something: only when a person is at both ends.
    pub fn can_prompt(&self) -> bool {
        self.stdin_is_terminal && self.stdout_is_terminal
    }

    /// The handle to stderr, for reporting from where the shell cannot be borrowed.
    pub fn reporter(&self) -> Reporter {
        self.reporter.clone()
    }

    /// Prints a failure on stderr. See [`Reporter::report`].
    pub fn report(&self, failure: &Failure) {
        self.reporter.report(failure);
    }

    /// Writes help or version text to stdout, styled only where stdout shows colour.
    pub fn print(&mut self, text: &StyledStr) -> Result<(), Failure> {
        delivered(if self.stdout_coloured {
            write!(self.stdout, "{}", text.ansi())
        } else {
            write!(self.stdout, "{text}")
        })
    }

    /// Starts a client for these credentials. With `--verbose` it logs every request and
    /// its timing to stderr; the log never holds the credentials.
    pub fn client(&self, login: impl Into<String>, password: impl Into<String>) -> ClientBuilder {
        let builder = Client::builder(login, password);
        if !self.options.verbose {
            return builder;
        }
        let reporter = self.reporter();
        builder.on_event(move |event| reporter.log(event))
    }
}

/// What became of a write to stdout. A reader that stopped listening
/// (`dfs --help | head -1`) is not a failure.
fn delivered(written: io::Result<()>) -> Result<(), Failure> {
    match written {
        Err(error) if error.kind() != ErrorKind::BrokenPipe => Err(Failure::unexpected(format!(
            "cannot write to stdout: {error}"
        ))),
        _ => Ok(()),
    }
}

/// The stderr channel: failures and the request log. Clones write to the same stream.
#[derive(Clone)]
pub struct Reporter {
    stderr: Arc<Mutex<Box<dyn Write + Send>>>,
    coloured: bool,
    structured: bool,
}

impl Reporter {
    /// Whether a failure is printed as JSON: always, unless stdout and stderr are both
    /// terminals.
    pub fn is_structured(&self) -> bool {
        self.structured
    }

    /// Prints a failure: one JSON object for a script, `error: …` for a person.
    pub fn report(&self, failure: &Failure) {
        if self.structured {
            self.line(&failure.to_json());
        } else {
            let style = self.style(ERROR_STYLE);
            self.line(&format!("{style}error:{style:#} {failure}"));
        }
    }

    /// Logs one step of a request: what is sent, then how and how fast it ended.
    pub fn log(&self, event: &Event<'_>) {
        let text = match *event {
            Event::Started { method, url } => format!("request: {method} {url}"),
            Event::Finished {
                method,
                url,
                http_status,
                elapsed,
            } => {
                let time = elapsed.as_millis();
                match http_status {
                    Some(status) => format!("response: {method} {url} HTTP {status} in {time} ms"),
                    None => format!("response: {method} {url} no response after {time} ms"),
                }
            }
        };
        let style = self.style(LOG_STYLE);
        self.line(&format!("{style}{text}{style:#}"));
    }

    /// The style on a colour terminal, and no style anywhere else.
    fn style(&self, style: Style) -> Style {
        if self.coloured { style } else { Style::new() }
    }

    /// Writes one line. A stderr that cannot be written to has nowhere to say so.
    fn line(&self, text: &str) {
        let mut stderr = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(stderr, "{text}");
        let _ = stderr.flush();
    }
}

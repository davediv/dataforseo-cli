//! The frame every command runs in.
//!
//! - stdout carries data only. The summary, progress, warnings and errors go to stderr.
//! - Colour appears only on a terminal, and never when `NO_COLOR` is set.
//! - A script gets each failure as one JSON object; a person gets a readable line.
//! - Nothing prompts unless both stdin and stdout are terminals.

use std::collections::HashSet;
use std::env;
use std::future::Future;
use std::io::{self, BufWriter, ErrorKind, IsTerminal, Read, Write};
use std::sync::{Arc, Mutex, PoisonError};

use anstream::AutoStream;
use anstream::stream::{AsLockedWrite, RawStream};
use anstyle::{AnsiColor, Style};
use clap::builder::StyledStr;
use dataforseo_client::{Client, ClientBuilder, Event, Host};
use serde_json::Value;

use crate::cli::GlobalOptions;
use crate::env::Env;
use crate::failure::Failure;
use crate::ledger::Ledger;

/// The label of a failure on a colour terminal.
const ERROR_STYLE: Style = Style::new()
    .bold()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red)));

/// The label of a warning on a colour terminal.
const WARNING_STYLE: Style = Style::new()
    .bold()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Yellow)));

/// The request log on a colour terminal: there, but out of the way.
const LOG_STYLE: Style = Style::new().dimmed();

/// How much data is gathered before it is handed to a stdout that is not a terminal.
const STDOUT_BUFFER: usize = 64 * 1024;

/// Where a run writes, and what it knows about the process it runs in.
///
/// [`Io::from_process`] describes the real process. A test builds its own to capture the
/// output and to stand in for a terminal.
pub struct Io {
    /// Where a command reads input it is told to read, such as a password piped in.
    pub stdin: Box<dyn Read + Send>,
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
    /// The variables and directories of the environment.
    pub env: Env,
}

impl Io {
    /// A run with no input and no terminal, in an environment with nothing set, whose
    /// stdout and stderr go to these writers. Change the fields to describe another run.
    pub fn new(stdout: impl Write + Send + 'static, stderr: impl Write + Send + 'static) -> Self {
        Self {
            stdin: Box::new(io::empty()),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            stdin_is_terminal: false,
            stdout_is_terminal: false,
            stderr_is_terminal: false,
            no_color: false,
            env: Env::default(),
        }
    }

    /// The process's own streams and environment.
    pub fn from_process() -> Self {
        let no_color = env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        let stdout_is_terminal = io::stdout().is_terminal();
        let stderr_is_terminal = io::stderr().is_terminal();
        Self {
            stdin: Box::new(io::stdin()),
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
            env: Env::from_process(),
        }
    }
}

/// The failure to read stdin.
fn unreadable_stdin(error: io::Error) -> Failure {
    Failure::usage(format!("cannot read stdin: {error}"))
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

/// What a command works with: the global flags, the environment, stdin, the two output
/// channels and what each stream is.
pub struct Shell {
    options: GlobalOptions,
    env: Env,
    stdin: Box<dyn Read + Send>,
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
            env: io.env,
            stdin: io.stdin,
            stdout: io.stdout,
            stdout_is_terminal: io.stdout_is_terminal,
            stdout_coloured: coloured(io.stdout_is_terminal, io.no_color),
            stdin_is_terminal: io.stdin_is_terminal,
            reporter: Reporter {
                stderr: Arc::new(Mutex::new(io.stderr)),
                coloured: coloured(io.stderr_is_terminal, io.no_color),
                // Machine first: JSON unless a person is reading both channels.
                structured: !(io.stdout_is_terminal && io.stderr_is_terminal),
                warned: Arc::default(),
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

    /// The environment the run was started in.
    pub fn env(&self) -> &Env {
        &self.env
    }

    /// Reads the whole of stdin as text.
    pub fn read_stdin(&mut self) -> Result<String, Failure> {
        let mut text = String::new();
        self.stdin
            .read_to_string(&mut text)
            .map_err(unreadable_stdin)?;
        Ok(text)
    }

    /// Writes data to stdout, the channel for data and nothing else. A reader that stopped
    /// listening is not a failure.
    ///
    /// A stdout that is not a terminal is buffered: the data reaches its reader when the
    /// buffer fills and when the command is over.
    pub fn write_data(&mut self, text: &str) -> Result<(), Failure> {
        delivered(self.stdout.write_all(text.as_bytes()))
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

    /// Whether to print for a person rather than in a format: stdout is a terminal and
    /// no `--format` was given.
    pub fn readable(&self) -> bool {
        self.stdout_is_terminal && self.options.format.is_none()
    }

    /// Whether a command may ask the user something: only when a person is at both ends.
    pub fn can_prompt(&self) -> bool {
        self.stdin_is_terminal && self.stdout_is_terminal
    }

    /// Asks a question on stderr and reads the answer, one line, from stdin. Only for a
    /// command that [`Shell::can_prompt`].
    pub fn ask(&mut self, question: &str) -> Result<String, Failure> {
        self.reporter.write(question);
        let mut line = Vec::new();
        let mut byte = [0_u8];
        // Byte by byte, so nothing after the answer is taken from stdin.
        loop {
            match self.stdin.read(&mut byte) {
                Ok(0) => break,
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => line.push(byte[0]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(unreadable_stdin(error)),
            }
        }
        let answer =
            String::from_utf8(line).map_err(|_| Failure::usage("the answer is not valid UTF-8"))?;
        Ok(answer.trim_end_matches('\r').to_owned())
    }

    /// Asks for a secret on stderr and reads it from the terminal without showing it. Only
    /// for a command that [`Shell::can_prompt`].
    pub fn ask_secret(&mut self, question: &str) -> Result<String, Failure> {
        self.reporter.write(question);
        rpassword::read_password()
            .map_err(|error| Failure::usage(format!("cannot read the answer: {error}")))
    }

    /// The handle to stderr, for reporting from where the shell cannot be borrowed.
    pub fn reporter(&self) -> Reporter {
        self.reporter.clone()
    }

    /// Prints a failure on stderr. See [`Reporter::report`].
    pub fn report(&self, failure: &Failure) {
        self.reporter.report(failure);
    }

    /// Prints a warning on stderr. See [`Reporter::warn`].
    pub fn warn(&self, text: &str) {
        self.reporter.warn(text);
    }

    /// Prints a warning only the first time. See [`Reporter::warn_once`].
    pub fn warn_once(&self, text: &str) {
        self.reporter.warn_once(text);
    }

    /// Prints a line for the reader on stderr, such as what a command did.
    pub fn note(&self, text: &str) {
        self.reporter.line(text);
    }

    /// The run ledger, opened (which prunes runs too old to collect). Fails when the
    /// platform has no per-user state directory.
    pub fn ledger(&self) -> Result<Ledger, Failure> {
        let dir = self.env.ledger_dir().ok_or_else(|| {
            Failure::unexpected("cannot find a state directory for this user, to keep runs in")
        })?;
        Ledger::open(dir)
    }

    /// Writes help or version text to stdout, styled only where stdout shows colour.
    pub fn print(&mut self, text: &StyledStr) -> Result<(), Failure> {
        delivered(if self.stdout_coloured {
            write!(self.stdout, "{}", text.ansi())
        } else {
            write!(self.stdout, "{text}")
        })
    }

    /// Starts a client for these credentials, for the sandbox host with `--sandbox`. See
    /// [`Shell::client_for`].
    pub fn client(&self, login: impl Into<String>, password: impl Into<String>) -> ClientBuilder {
        self.client_for(self.options.sandbox, login, password)
    }

    /// Starts a client for these credentials, for the sandbox host when `sandbox` says so
    /// and the production host otherwise. With `--verbose` it logs every request and its
    /// timing to stderr, each retry included; the log never holds the credentials.
    ///
    /// The client paces itself under the API's rate limits and retries a failure a retry
    /// may fix, three times, as
    /// [`RetryPolicy::default`](dataforseo_client::RetryPolicy::default) says.
    pub fn client_for(
        &self,
        sandbox: bool,
        login: impl Into<String>,
        password: impl Into<String>,
    ) -> ClientBuilder {
        let host = if sandbox {
            Host::Sandbox
        } else {
            Host::Production
        };
        let mut builder = Client::builder(login, password).host(host);
        if let Some(url) = self.env.base_url() {
            builder = builder.base_url(url);
        }
        if let Some(policy) = self.env.retry_policy() {
            builder = builder.retry_policy(policy);
        }
        if let Some(timeout) = self.env.request_timeout() {
            builder = builder.timeout(timeout);
        }
        if !self.options.verbose {
            return builder;
        }
        let reporter = self.reporter();
        builder.on_event(move |event| reporter.log(event))
    }
}

/// Runs a future that waits on the network to its end, on a runtime of its own. A command
/// that writes to stdout while it waits, such as a bulk run that streams its rows, calls
/// this with the shell inside the future.
pub fn block_on<F: Future>(future: F) -> Result<F::Output, Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Failure::unexpected(format!("cannot start the runtime: {error}")))?;
    Ok(runtime.block_on(future))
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
    /// The warnings given once so far (see [`Reporter::warn_once`]).
    warned: Arc<Mutex<HashSet<String>>>,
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

    /// Prints a failure that does not stop the command, such as one task of a batch:
    /// `record`, one JSON object, for a script; `text` after a label for a person.
    pub fn report_part(&self, record: &Value, text: &str) {
        if self.structured {
            self.line(&record.to_string());
        } else {
            let style = self.style(ERROR_STYLE);
            self.line(&format!("{style}failed:{style:#} {text}"));
        }
    }

    /// Prints a warning: something the reader should know, that does not stop the command.
    pub fn warn(&self, text: &str) {
        let style = self.style(WARNING_STYLE);
        self.line(&format!("{style}warning:{style:#} {text}"));
    }

    /// Prints a warning about something a command may meet more than once, such as the
    /// config file that several of its steps read: only the first time.
    pub fn warn_once(&self, text: &str) {
        let first = self
            .warned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(text.to_owned());
        if first {
            self.warn(text);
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
        self.write(&format!("{text}\n"));
    }

    /// Writes text as it is, such as a question that waits on the same line for its answer.
    fn write(&self, text: &str) {
        let mut stderr = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = stderr.write_all(text.as_bytes());
        let _ = stderr.flush();
    }
}

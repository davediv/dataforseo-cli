//! The HTTP client: host selection, credentials, path normalisation and the request call.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, ErrorKind};
use crate::pacing::{Endpoint, Pacer, RetryPolicy};
use crate::response::{self, Response};

/// The `User-Agent` sent with every request.
pub const USER_AGENT: &str = concat!("dataforseo-cli/", env!("CARGO_PKG_VERSION"));

/// The total time a request may take, from connecting to the end of the body, unless
/// [`ClientBuilder::timeout`] sets another.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// The longest the client waits to establish a connection (capped by the total timeout).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The DataForSEO host a client talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Host {
    /// `https://api.dataforseo.com`, the paid API.
    #[default]
    Production,
    /// `https://sandbox.dataforseo.com`, which returns free dummy data in the same shape.
    Sandbox,
}

impl Host {
    /// The base URL of the host, without a trailing slash.
    pub const fn base_url(self) -> &'static str {
        match self {
            Self::Production => "https://api.dataforseo.com",
            Self::Sandbox => "https://sandbox.dataforseo.com",
        }
    }
}

/// The HTTP method of an endpoint. DataForSEO endpoints are GET or POST.
///
/// In the catalogue's files it is written `GET` or `POST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    /// `GET`, sent without a body.
    Get,
    /// `POST`, whose body is a JSON array of task objects.
    Post,
}

impl Method {
    /// The method's name, `GET` or `POST`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }

    fn to_reqwest(self) -> reqwest::Method {
        match self {
            Self::Get => reqwest::Method::GET,
            Self::Post => reqwest::Method::POST,
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Turns an API path into its `/v3/…` form.
///
/// Accepts the path with or without a leading `/` and with or without the `v3/` prefix:
/// `serp/google/organic/live/advanced`, `/serp/…`, `v3/serp/…` and `/v3/serp/…` all give
/// `/v3/serp/google/organic/live/advanced`.
pub fn normalise_path(path: &str) -> String {
    format!("/v3/{}", bare_path(path))
}

/// The path as the catalogue writes it: no `/` at either end and no `v3/` prefix.
pub fn bare_path(path: &str) -> &str {
    let path = path.trim_matches('/');
    match path.strip_prefix("v3") {
        Some("") => "",
        Some(rest) if rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => path,
    }
}

/// What a path ends with to request DataForSEO's trimmed response.
const TRIMMED_SUFFIX: &str = ".ai";

/// The path that requests DataForSEO's trimmed response: `.ai` at the end of the path,
/// before its query string if it has one, so after a task id that ends the path.
///
/// The trimmed response exists for Live and task-result endpoints (see
/// [`crate::catalogue::Endpoint::has_trimmed_response`]). It costs the same and is smaller:
/// empty fields removed, numbers rounded, no cost reported, and `limit` and `depth`
/// defaulting to 10 when the request does not set them.
///
/// A path that requests it already is returned as it is.
pub fn trimmed_path(path: &str) -> String {
    if is_trimmed_path(path) {
        return path.to_owned();
    }
    match path.split_once('?') {
        Some((path, query)) => format!("{path}{TRIMMED_SUFFIX}?{query}"),
        None => format!("{path}{TRIMMED_SUFFIX}"),
    }
}

/// Whether `path` requests the trimmed response.
fn is_trimmed_path(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or_default();
    path.trim_end_matches('/').ends_with(TRIMMED_SUFFIX)
}

/// `path` without the suffix that requests the trimmed response, and whether it had it.
pub fn untrimmed_path(path: &str) -> (&str, bool) {
    match path.trim_end_matches('/').strip_suffix(TRIMMED_SUFFIX) {
        Some(untrimmed) => (untrimmed, true),
        None => (path, false),
    }
}

/// A credential, kept out of every `Debug` output.
#[derive(Clone)]
struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// What a [`Client`] tells its listener about each request, so a caller can log requests
/// and their timings.
///
/// Each attempt is a request of its own: a call the client retries is heard once for each
/// time it was sent.
///
/// An event never holds the credentials or the `Authorization` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    /// The request is about to be sent.
    Started {
        /// The HTTP method.
        method: Method,
        /// The full URL the request goes to.
        url: &'a str,
    },
    /// The request ended, with a response or without one.
    Finished {
        /// The HTTP method.
        method: Method,
        /// The full URL the request went to.
        url: &'a str,
        /// The HTTP status of the response, or `None` when no whole response arrived.
        http_status: Option<u16>,
        /// The time from sending the request to reading the end of the response.
        elapsed: Duration,
    },
}

/// The function a [`Client`] calls with each [`Event`].
#[derive(Clone)]
struct Listener(Arc<dyn Fn(&Event<'_>) + Send + Sync>);

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<listener>")
    }
}

/// Configures a [`Client`]: host, base-URL override, timeout, retry policy and event
/// listener.
#[derive(Debug, Clone)]
pub struct ClientBuilder {
    login: Secret,
    password: Secret,
    host: Host,
    base_url: Option<String>,
    timeout: Duration,
    retry_policy: RetryPolicy,
    listener: Option<Listener>,
}

impl ClientBuilder {
    /// Selects the production or sandbox host. Production by default.
    pub fn host(mut self, host: Host) -> Self {
        self.host = host;
        self
    }

    /// Sends every request to this base URL instead of the host's, for a mock server in tests.
    ///
    /// The URL must be `http` or `https` and must not carry credentials.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// The full URL a request for `path` goes to, as [`Client::url`] gives it, without
    /// building the client.
    pub fn url(&self, path: &str) -> Result<String, Error> {
        Ok(format!(
            "{}{}",
            self.resolved_base_url()?,
            normalise_path(path)
        ))
    }

    /// The base URL: the override, checked, or else the host's.
    fn resolved_base_url(&self) -> Result<String, Error> {
        match &self.base_url {
            Some(url) => validated_base_url(url),
            None => Ok(self.host.base_url().to_owned()),
        }
    }

    /// Sets the total time a request may take. [`DEFAULT_TIMEOUT`] by default.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets how often, and after how long a wait, a failure a retry may fix is retried.
    /// [`RetryPolicy::default`] by default: three retries, after 1 s, 2 s and 4 s.
    pub fn retry_policy(mut self, retry_policy: RetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
    }

    /// Calls `listener` with an [`Event`] before each request is sent and after it ends.
    ///
    /// The listener runs on the task that sends the request, so it should return quickly.
    pub fn on_event(mut self, listener: impl Fn(&Event<'_>) + Send + Sync + 'static) -> Self {
        self.listener = Some(Listener(Arc::new(listener)));
        self
    }

    /// Builds the client. Fails, as [`ErrorKind::Unexpected`], on an invalid base URL or when
    /// the TLS stack cannot be set up.
    pub fn build(self) -> Result<Client, Error> {
        let base_url = self.resolved_base_url()?;
        Ok(Client {
            http: http_client(self.timeout)?,
            host: self.host,
            base_url,
            login: self.login,
            password: self.password,
            retry_policy: self.retry_policy,
            pacer: Arc::new(Pacer::new()),
            listener: self.listener,
        })
    }
}

/// The DataForSEO v3 client. Cheap to clone: clones share one connection pool, and keep
/// under the API's rate limits together (see [`Client::request`]).
///
/// `Debug` shows neither the login nor the password.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    host: Host,
    base_url: String,
    login: Secret,
    password: Secret,
    retry_policy: RetryPolicy,
    pacer: Arc<Pacer>,
    listener: Option<Listener>,
}

/// The header in which the API says how many requests the endpoint has left in the
/// current window, one minute.
const RATE_LIMIT_REMAINING: &str = "x-ratelimit-remaining";

/// A response as it came off the wire, before its envelope is read.
struct Reply {
    status: u16,
    content_type: Option<String>,
    /// The `X-RateLimit-Remaining` header, when the response carries a number in it.
    rate_limit_remaining: Option<u64>,
    body: Bytes,
}

impl Client {
    /// Starts configuring a client for the given API login and API password.
    pub fn builder(login: impl Into<String>, password: impl Into<String>) -> ClientBuilder {
        ClientBuilder {
            login: Secret(login.into()),
            password: Secret(password.into()),
            host: Host::default(),
            base_url: None,
            timeout: DEFAULT_TIMEOUT,
            retry_policy: RetryPolicy::default(),
            listener: None,
        }
    }

    /// Builds a client for a host with the default settings.
    pub fn new(
        login: impl Into<String>,
        password: impl Into<String>,
        host: Host,
    ) -> Result<Self, Error> {
        Self::builder(login, password).host(host).build()
    }

    /// The host the client was configured for.
    pub fn host(&self) -> Host {
        self.host
    }

    /// The base URL requests go to: the host's, or the override.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The full URL a request for `path` goes to. See [`normalise_path`].
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, normalise_path(path))
    }

    /// Sends a request and checks the response's top-level status.
    ///
    /// `path` is normalised with [`normalise_path`]. `body`, when given, is sent as JSON.
    /// On success every task is returned, failed ones included: check each with
    /// [`crate::Task::error`], or all at once with [`Response::check`].
    ///
    /// The request waits, when it must, to keep the client and its clones under the API's
    /// rate limits: the documented limits a minute, 30 requests at once to the APIs that
    /// read DataForSEO's databases, and an endpoint whose last response said its window was
    /// used up (`X-RateLimit-Remaining: 0`). A failure a retry may fix, such as `50000` or
    /// a rate limit, is retried as the [`RetryPolicy`] says; a validation error never is.
    /// When the retries run out, the last failure is returned, and
    /// [`Error::retries_exhausted`] says so.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response, Error> {
        let url = self.url(path);
        let endpoint = Endpoint::of(path);
        let trimmed = is_trimmed_path(path);
        let mut attempts = 0;
        loop {
            attempts += 1;
            let error = match self.attempt(method, &url, &endpoint, body, trimmed).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            if !error.is_retried_by_client(method) {
                return Err(error.after_attempts(attempts, false));
            }
            if attempts > self.retry_policy.max_retries() {
                return Err(error.after_attempts(attempts, true));
            }
            // When the failed response said the endpoint's window was used up, the pacer
            // also holds the retry until the window has reset.
            let delay = self.retry_policy.delay(attempts);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
    }

    /// Sends the request once, when the rate limits let it go, and reads its envelope.
    async fn attempt(
        &self,
        method: Method,
        url: &str,
        endpoint: &Endpoint,
        body: Option<&Value>,
        trimmed: bool,
    ) -> Result<Response, Error> {
        let permit = self.pacer.admit(endpoint).await;
        self.tell(Event::Started { method, url });
        let started = Instant::now();
        let reply = self.exchange(method, url, body).await;
        drop(permit);
        self.tell(Event::Finished {
            method,
            url,
            http_status: reply.as_ref().ok().map(|reply| reply.status),
            elapsed: started.elapsed(),
        });
        let reply = reply?;
        if let Some(remaining) = reply.rate_limit_remaining {
            self.pacer
                .observe(endpoint, remaining, tokio::time::Instant::now());
        }
        response::parse(
            reply.status,
            reply.content_type.as_deref(),
            &reply.body,
            trimmed,
        )
    }

    /// Sends the request and reads the whole response.
    async fn exchange(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Reply, Error> {
        let mut request = self
            .http
            .request(method.to_reqwest(), url)
            .basic_auth(&self.login.0, Some(&self.password.0));
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(Error::from_transport)?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let rate_limit_remaining = response
            .headers()
            .get(RATE_LIMIT_REMAINING)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok());
        let body = response.bytes().await.map_err(Error::from_transport)?;
        Ok(Reply {
            status,
            content_type,
            rate_limit_remaining,
            body,
        })
    }

    fn tell(&self, event: Event<'_>) {
        if let Some(Listener(listener)) = &self.listener {
            listener(&event);
        }
    }

    /// Sends a GET request. See [`Client::request`].
    pub async fn get(&self, path: &str) -> Result<Response, Error> {
        self.request(Method::Get, path, None).await
    }

    /// Sends a POST request with a JSON body. See [`Client::request`].
    pub async fn post(&self, path: &str, body: &Value) -> Result<Response, Error> {
        self.request(Method::Post, path, Some(body)).await
    }
}

/// The HTTP stack every request of the crate goes through: rustls with the ring provider,
/// the crate's `User-Agent`, a total and a connect timeout, and no redirects.
pub(crate) fn http_client(timeout: Duration) -> Result<reqwest::Client, Error> {
    install_crypto_provider();
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(timeout)
        .connect_timeout(CONNECT_TIMEOUT.min(timeout))
        // Neither the API nor GitHub's raw files redirect; following a redirect could send
        // the credentials and the body somewhere else.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| {
            let message = format!("could not set up the HTTP client: {err}");
            Error::new(ErrorKind::Unexpected, message).with_source(err)
        })
}

/// Checks a base-URL override and drops its trailing slash.
///
/// The error never repeats the URL, which could hold credentials.
fn validated_base_url(url: &str) -> Result<String, Error> {
    let invalid = |reason: String| Error::new(ErrorKind::Unexpected, reason);
    let parsed =
        reqwest::Url::parse(url).map_err(|err| invalid(format!("invalid base URL: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(invalid("the base URL must use http or https".to_owned()));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid(
            "the base URL must not carry credentials".to_owned(),
        ));
    }
    Ok(url.trim_end_matches('/').to_owned())
}

/// Makes ring the process's rustls crypto provider unless one is installed already.
///
/// reqwest is built without a provider of its own (`rustls-no-provider`), so it uses this one.
/// ring rather than aws-lc-rs: it builds for every release target with only a C compiler and
/// keeps the binary about 1.4 MB smaller. rustls 0.23.48 deprecated this constructor because
/// ring has no post-quantum key exchange; switching means enabling rustls's `aws_lc_rs`
/// feature in place of `ring` and calling `rustls::crypto::aws_lc_rs::default_provider`.
#[allow(deprecated)]
fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Losing a race with another installer is fine: any installed provider works.
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_host_has_its_base_url() {
        assert_eq!(Host::Production.base_url(), "https://api.dataforseo.com");
        assert_eq!(Host::Sandbox.base_url(), "https://sandbox.dataforseo.com");
        assert_eq!(Host::default(), Host::Production);
    }

    #[test]
    fn the_trimmed_suffix_ends_the_path_before_its_query() {
        assert_eq!(trimmed_path("a/live/b"), "a/live/b.ai");
        assert_eq!(trimmed_path("a/task_get/b/0123"), "a/task_get/b/0123.ai");
        assert_eq!(
            trimmed_path("a/task_get/b/0123?x=1"),
            "a/task_get/b/0123.ai?x=1"
        );
        assert_eq!(trimmed_path("a/task_get/b/0123.ai"), "a/task_get/b/0123.ai");
        assert_eq!(untrimmed_path("a/live/b.ai"), ("a/live/b", true));
        assert_eq!(untrimmed_path("a/live/b"), ("a/live/b", false));
        assert!(is_trimmed_path("a/live/b.ai"));
        assert!(is_trimmed_path("/v3/a/task_get/b/0123.ai?x=1.ai"));
        assert!(!is_trimmed_path("a/live/b?x=1.ai"));
        assert!(!is_trimmed_path("a/live/b"));
    }

    #[test]
    fn every_form_of_a_path_normalises_to_its_v3_path() {
        let expected = "/v3/serp/google/organic/live/advanced";
        for path in [
            "serp/google/organic/live/advanced",
            "/serp/google/organic/live/advanced",
            "v3/serp/google/organic/live/advanced",
            "/v3/serp/google/organic/live/advanced",
            "//v3//serp/google/organic/live/advanced",
        ] {
            assert_eq!(normalise_path(path), expected, "{path}");
        }
        assert_eq!(
            normalise_path("appendix/user_data"),
            "/v3/appendix/user_data"
        );
        assert_eq!(normalise_path("v30/x"), "/v3/v30/x");
        assert_eq!(normalise_path("/v3"), "/v3/");
        assert_eq!(
            normalise_path("serp/google/locations/"),
            "/v3/serp/google/locations"
        );
    }

    #[test]
    fn base_url_override_is_checked() {
        assert_eq!(
            validated_base_url("http://127.0.0.1:8080/").unwrap(),
            "http://127.0.0.1:8080"
        );
        let err = validated_base_url("not a url").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unexpected);
        let err = validated_base_url("ftp://example.com").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unexpected);
        let err = validated_base_url("https://user:hunter2@example.com").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unexpected);
        assert!(!err.to_string().contains("hunter2"));
    }
}

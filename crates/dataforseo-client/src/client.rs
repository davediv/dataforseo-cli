//! The HTTP client: host selection, credentials, path normalisation and the request call.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::{Error, ErrorKind};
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

    /// The method called `name`, which must be `GET` or `POST` in upper case.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "GET" => Some(Self::Get),
            "POST" => Some(Self::Post),
            _ => None,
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
pub fn normalize_path(path: &str) -> String {
    format!("/v3/{}", bare_path(path))
}

/// The path as the catalogue writes it: no `/` at either end and no `v3/` prefix.
pub(crate) fn bare_path(path: &str) -> &str {
    let path = path.trim_matches('/');
    match path.strip_prefix("v3") {
        Some("") => "",
        Some(rest) if rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => path,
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
/// An event never holds the credentials or the `Authorization` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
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

/// Configures a [`Client`]: host, base-URL override, timeout and event listener.
#[derive(Debug, Clone)]
pub struct ClientBuilder {
    login: Secret,
    password: Secret,
    host: Host,
    base_url: Option<String>,
    timeout: Duration,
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

    /// Sets the total time a request may take. [`DEFAULT_TIMEOUT`] by default.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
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
        let base_url = match &self.base_url {
            Some(url) => validated_base_url(url)?,
            None => self.host.base_url().to_owned(),
        };
        install_crypto_provider();
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(self.timeout)
            .connect_timeout(CONNECT_TIMEOUT.min(self.timeout))
            // The API never redirects; following one could send the body somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| {
                let message = format!("could not set up the HTTP client: {err}");
                Error::new(ErrorKind::Unexpected, message).with_source(err)
            })?;
        Ok(Client {
            http,
            host: self.host,
            base_url,
            login: self.login,
            password: self.password,
            listener: self.listener,
        })
    }
}

/// The DataForSEO v3 client. Cheap to clone: clones share one connection pool.
///
/// `Debug` shows neither the login nor the password.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    host: Host,
    base_url: String,
    login: Secret,
    password: Secret,
    listener: Option<Listener>,
}

/// A response as it came off the wire, before its envelope is read.
struct Reply {
    status: u16,
    content_type: Option<String>,
    body: Vec<u8>,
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

    /// The full URL a request for `path` goes to. See [`normalize_path`].
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, normalize_path(path))
    }

    /// Sends a request and checks the response's top-level status.
    ///
    /// `path` is normalised with [`normalize_path`]. `body`, when given, is sent as JSON.
    /// On success every task is returned, failed ones included: check each with
    /// [`crate::Task::error`], or all at once with [`Response::check`].
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response, Error> {
        let url = self.url(path);
        self.tell(Event::Started { method, url: &url });
        let started = Instant::now();
        let reply = self.exchange(method, &url, body).await;
        self.tell(Event::Finished {
            method,
            url: &url,
            http_status: reply.as_ref().ok().map(|reply| reply.status),
            elapsed: started.elapsed(),
        });
        let reply = reply?;
        response::parse(reply.status, reply.content_type.as_deref(), &reply.body)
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
        let body = response.bytes().await.map_err(Error::from_transport)?;
        Ok(Reply {
            status,
            content_type,
            body: body.into(),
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
pub(crate) fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Losing a race with another installer is fine: any installed provider works.
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_base_urls() {
        assert_eq!(Host::Production.base_url(), "https://api.dataforseo.com");
        assert_eq!(Host::Sandbox.base_url(), "https://sandbox.dataforseo.com");
        assert_eq!(Host::default(), Host::Production);
    }

    #[test]
    fn path_normalisation() {
        let expected = "/v3/serp/google/organic/live/advanced";
        for path in [
            "serp/google/organic/live/advanced",
            "/serp/google/organic/live/advanced",
            "v3/serp/google/organic/live/advanced",
            "/v3/serp/google/organic/live/advanced",
            "//v3//serp/google/organic/live/advanced",
        ] {
            assert_eq!(normalize_path(path), expected, "{path}");
        }
        assert_eq!(
            normalize_path("appendix/user_data"),
            "/v3/appendix/user_data"
        );
        assert_eq!(normalize_path("v30/x"), "/v3/v30/x");
        assert_eq!(normalize_path("/v3"), "/v3/");
        assert_eq!(
            normalize_path("serp/google/locations/"),
            "/v3/serp/google/locations"
        );
    }

    #[test]
    fn method_names() {
        assert_eq!(Method::from_name("GET"), Some(Method::Get));
        assert_eq!(Method::from_name("POST"), Some(Method::Post));
        assert_eq!(Method::from_name("post"), None);
        assert_eq!(Method::from_name("DELETE"), None);
        assert_eq!(Method::Post.to_string(), "POST");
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

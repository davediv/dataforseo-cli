//! Pacing under DataForSEO's rate limits, and retrying the failures a retry may fix.
//!
//! The API limits how fast an account may call it. A [`Client`](crate::Client) keeps under
//! those limits on its own, so that no caller has to:
//!
//! - At most 10,000 requests a minute in all, and fewer to the endpoints the documentation
//!   gives a smaller limit: 6 a minute to the account data (`appendix/user_data`), 10 to
//!   `appendix/status`, `appendix/errors` and each task id list (`…/id_list`), 20 to each
//!   readiness list (`…/tasks_ready`), and 12 to each Google Ads Live endpoint.
//! - At most 30 requests at once to each API that reads DataForSEO's databases: Labs,
//!   Backlinks, Content Analysis, AI Optimization, OnPage and DataForSEO Trends.
//! - When a response says the endpoint has no request left in its window
//!   (`X-RateLimit-Remaining: 0`), the next request to that endpoint waits for the window
//!   to reset. The API sends no header saying when that is, so the client waits a whole
//!   window, one minute: the longest it can take.
//!
//! A client and its clones share these counts. They cannot see the requests of another
//! client or another process on the same account, which is why a rate limit the API still
//! reports (`40202`, `40209`) is retried like a temporary failure: see [`RetryPolicy`].

use std::array;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::client::{bare_path, untrimmed_path};

/// How many times a request is sent again by default, after the first attempt.
const DEFAULT_MAX_RETRIES: u32 = 3;

/// The wait before the first retry by default. Each later retry waits twice as long.
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(1);

/// How often, and after how long a wait, a [`Client`](crate::Client) sends a request again
/// after a failure that a retry may fix.
///
/// The client retries a status code the API documentation calls temporary (`40103`,
/// `50000`, `50303`, `50401`, `50402`), HTTP 500, a rate limit (`40202` for too many
/// requests in a minute, `40209` for too many at once), and a connection that could not be
/// made. It never retries a validation error such as `40501`, rejected credentials, or a
/// request that went out and got no answer, which the API may have run and charged for.
///
/// Only the top-level status counts. A task that failed inside a successful response is
/// not retried: sending the request again would run, and charge for, its other tasks too.
///
/// The first retry waits the base delay and each later one twice as long as the one
/// before. The default is three retries, after 1 s, 2 s and 4 s. A retry also waits for
/// the endpoint's window when the response said the window was used up. When the retries
/// run out, the last failure is returned, and [`Error::retries_exhausted`] says so.
///
/// [`Error::retries_exhausted`]: crate::Error::retries_exhausted
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    max_retries: u32,
    base_delay: Duration,
}

impl RetryPolicy {
    /// Retries up to `max_retries` times, the first after `base_delay`.
    pub const fn new(max_retries: u32, base_delay: Duration) -> Self {
        Self {
            max_retries,
            base_delay,
        }
    }

    /// Never retries: every failure is returned as it comes.
    pub const fn none() -> Self {
        Self::new(0, Duration::ZERO)
    }

    /// How many times a request is sent again at most, after the first attempt.
    pub const fn max_retries(self) -> u32 {
        self.max_retries
    }

    /// The wait before the first retry.
    pub const fn base_delay(self) -> Duration {
        self.base_delay
    }

    /// The wait before retry number `retry`, counted from 1: the base delay, doubled for
    /// each retry before it.
    pub fn delay(self, retry: u32) -> Duration {
        let doublings = retry.saturating_sub(1).min(31);
        self.base_delay.saturating_mul(1 << doublings)
    }
}

/// Three retries, after 1 s, 2 s and 4 s.
impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RETRIES, DEFAULT_RETRY_DELAY)
    }
}

/// The window every per-minute limit is counted over.
const WINDOW: Duration = Duration::from_secs(60);

/// The requests a minute the API takes from an account in all.
const GENERAL_LIMIT: usize = 10_000;

/// The most requests an account may have open at once to each API that reads DataForSEO's
/// databases.
const SIMULTANEOUS_LIMIT: usize = 30;

/// The APIs whose simultaneous requests are capped, as the start of their paths.
/// DataForSEO Trends sits inside Keywords Data in the paths.
const CAPPED_APIS: [&str; 6] = [
    "dataforseo_labs",
    "backlinks",
    "content_analysis",
    "ai_optimization",
    "on_page",
    "keywords_data/dataforseo_trends",
];

/// The requests a minute the documentation allows to an endpoint, when it is fewer than
/// the general limit.
fn documented_limit(endpoint: &str) -> Option<usize> {
    match endpoint {
        "appendix/user_data" => Some(6),
        "appendix/status" | "appendix/errors" => Some(10),
        _ if endpoint.ends_with("/id_list") => Some(10),
        _ if endpoint.ends_with("/tasks_ready") => Some(20),
        _ if endpoint.starts_with("keywords_data/google_ads/") && endpoint.ends_with("/live") => {
            Some(12)
        }
        _ => None,
    }
}

/// Whether a path segment is a task id, such as `12191545-1535-0216-0000-46b7d9f7e8f4`:
/// it has the shape of a UUID.
fn is_task_id(segment: &str) -> bool {
    segment.len() == 36
        && segment.char_indices().all(|(index, c)| match index {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The endpoint a request goes to, as the rate limits see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    /// The bare path, without its query string or the trimmed response's suffix, and with
    /// a task id written `{id}`: every task's results come from one endpoint.
    key: String,
    /// Where the API whose simultaneous requests are capped is in [`CAPPED_APIS`].
    capped_api: Option<usize>,
    /// The documented requests a minute, when fewer than the general limit.
    limit: Option<usize>,
}

impl Endpoint {
    /// The endpoint of a path, written in any form [`crate::normalise_path`] takes.
    pub(crate) fn of(path: &str) -> Self {
        let path = path.split('?').next().unwrap_or_default();
        let (path, _) = untrimmed_path(bare_path(path));
        let key = path
            .split('/')
            .map(|segment| if is_task_id(segment) { "{id}" } else { segment })
            .collect::<Vec<_>>()
            .join("/");
        let capped_api = CAPPED_APIS.iter().position(|api| {
            key.strip_prefix(api)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        Self {
            limit: documented_limit(&key),
            capped_api,
            key,
        }
    }
}

/// The requests sent in the last minute under one limit, oldest first.
#[derive(Debug)]
struct Window {
    limit: usize,
    sent: VecDeque<Instant>,
}

impl Window {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            sent: VecDeque::new(),
        }
    }

    /// How long from `now` until one more request fits in the window. Zero when it fits now.
    fn wait(&mut self, now: Instant) -> Duration {
        while self
            .sent
            .front()
            .is_some_and(|&sent| now.saturating_duration_since(sent) >= WINDOW)
        {
            self.sent.pop_front();
        }
        match self.sent.front() {
            Some(&oldest) if self.sent.len() >= self.limit => {
                (oldest + WINDOW).saturating_duration_since(now)
            }
            _ => Duration::ZERO,
        }
    }

    fn record(&mut self, now: Instant) {
        self.sent.push_back(now);
    }
}

/// What the pacer counts.
#[derive(Debug)]
struct State {
    /// Every request, under the general limit.
    general: Window,
    /// The requests to each endpoint with a documented limit.
    limited: HashMap<String, Window>,
    /// The endpoints whose window the API said was used up, and when it has surely reset.
    used_up: HashMap<String, Instant>,
}

/// The rate limits of one client and its clones: what was sent when, which endpoints the
/// API said are used up, and how many requests are open to each capped API.
pub(crate) struct Pacer {
    state: Mutex<State>,
    /// One semaphore for each of [`CAPPED_APIS`]. It is never closed.
    capped: [Arc<Semaphore>; CAPPED_APIS.len()],
}

impl fmt::Debug for Pacer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<pacer>")
    }
}

impl Pacer {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(State {
                general: Window::new(GENERAL_LIMIT),
                limited: HashMap::new(),
                used_up: HashMap::new(),
            }),
            capped: array::from_fn(|_| Arc::new(Semaphore::new(SIMULTANEOUS_LIMIT))),
        }
    }

    /// Waits until a request to `endpoint` may go, and counts it as sent.
    ///
    /// For a capped API it returns the permit that holds one of the API's simultaneous
    /// requests: keep it until the response has been read. The permit is let go while the
    /// request waits for a window, so that it holds up no request to another endpoint.
    pub(crate) async fn admit(&self, endpoint: &Endpoint) -> Option<OwnedSemaphorePermit> {
        loop {
            let permit = match endpoint.capped_api {
                // The semaphore is never closed, so acquiring it cannot fail.
                Some(api) => Arc::clone(&self.capped[api]).acquire_owned().await.ok(),
                None => None,
            };
            let wait = self.reserve(endpoint, Instant::now());
            if wait.is_zero() {
                return permit;
            }
            drop(permit);
            tokio::time::sleep(wait).await;
        }
    }

    /// How long from `now` until a request to `endpoint` may go. When it may go now, it is
    /// counted as sent at `now`.
    fn reserve(&self, endpoint: &Endpoint, now: Instant) -> Duration {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *state;
        let mut wait = Duration::ZERO;
        if let Some(&reset) = state.used_up.get(&endpoint.key) {
            if reset > now {
                wait = reset - now;
            } else {
                state.used_up.remove(&endpoint.key);
            }
        }
        let mut limited = endpoint.limit.map(|limit| {
            state
                .limited
                .entry(endpoint.key.clone())
                .or_insert_with(|| Window::new(limit))
        });
        if let Some(window) = limited.as_deref_mut() {
            wait = wait.max(window.wait(now));
        }
        wait = wait.max(state.general.wait(now));
        if wait.is_zero() {
            if let Some(window) = limited {
                window.record(now);
            }
            state.general.record(now);
        }
        wait
    }

    /// Takes in the `X-RateLimit-Remaining` header of a response from `endpoint`, received
    /// at `now`. At zero, the endpoint takes no request until its window has reset.
    pub(crate) fn observe(&self, endpoint: &Endpoint, remaining: u64, now: Instant) {
        if remaining > 0 {
            return;
        }
        let reset = now + WINDOW;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let used_up = state.used_up.entry(endpoint.key.clone()).or_insert(reset);
        *used_up = (*used_up).max(reset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LABS: &str = "dataforseo_labs/google/ranked_keywords/live";

    #[test]
    fn retries_wait_twice_as_long_each_time() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.max_retries(), 3);
        let delays: Vec<u64> = (1..=3).map(|retry| policy.delay(retry).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4]);

        let fast = RetryPolicy::new(5, Duration::from_millis(10));
        assert_eq!(fast.delay(5), Duration::from_millis(160));
        assert_eq!(fast.delay(1_000), Duration::from_millis(10) * (1 << 31));
        assert_eq!(RetryPolicy::none().max_retries(), 0);
    }

    #[test]
    fn an_endpoint_is_its_bare_path_with_task_ids_folded_together() {
        let results = "serp/google/organic/task_get/advanced";
        let one = Endpoint::of(&format!(
            "/v3/{results}/12191545-1535-0216-0000-46b7d9f7e8f4.ai?x=1"
        ));
        assert_eq!(one.key, format!("{results}/{{id}}"));
        let another = Endpoint::of(&format!("{results}/02191545-1535-0216-0000-46b7d9f7e8ff"));
        assert_eq!(one, another);
        assert_eq!(Endpoint::of(&format!("{LABS}.ai")).key, LABS);
        assert!(!is_task_id("12191545-1535-0216-0000-46b7d9f7e8fz"));
        assert!(!is_task_id("advanced"));
    }

    #[test]
    fn the_database_apis_are_capped_and_the_others_are_not() {
        for path in [
            LABS,
            "backlinks/summary/live",
            "content_analysis/search/live",
            "ai_optimization/chat_gpt/llm_responses/live",
            "on_page/instant_pages",
            "keywords_data/dataforseo_trends/explore/live",
            "backlinks",
        ] {
            assert!(Endpoint::of(path).capped_api.is_some(), "{path}");
        }
        for path in [
            "serp/google/organic/live/advanced",
            "keywords_data/google_trends/explore/live",
            "backlinks_extra/x",
            "appendix/user_data",
        ] {
            assert_eq!(Endpoint::of(path).capped_api, None, "{path}");
        }
        assert_ne!(
            Endpoint::of(LABS).capped_api,
            Endpoint::of("backlinks/summary/live").capped_api
        );
    }

    #[test]
    fn the_documented_endpoint_limits_are_known() {
        for (path, limit) in [
            ("appendix/user_data", Some(6)),
            ("appendix/status", Some(10)),
            ("appendix/errors", Some(10)),
            ("serp/id_list", Some(10)),
            ("serp/google/organic/tasks_ready", Some(20)),
            ("keywords_data/google_ads/search_volume/live", Some(12)),
            ("keywords_data/google_ads/search_volume/task_post", None),
            ("serp/google/organic/live/advanced", None),
        ] {
            assert_eq!(Endpoint::of(path).limit, limit, "{path}");
        }
    }

    #[test]
    fn a_used_up_endpoint_waits_for_its_window_to_reset() {
        let pacer = Pacer::new();
        let labs = Endpoint::of(LABS);
        let other = Endpoint::of("serp/google/organic/live/advanced");
        let start = Instant::now();

        pacer.observe(&labs, 3, start);
        assert_eq!(pacer.reserve(&labs, start), Duration::ZERO);

        pacer.observe(&labs, 0, start);
        let later = start + Duration::from_secs(1);
        assert_eq!(pacer.reserve(&labs, later), Duration::from_secs(59));
        assert_eq!(pacer.reserve(&other, later), Duration::ZERO);
        assert_eq!(pacer.reserve(&labs, start + WINDOW), Duration::ZERO);
        assert_eq!(pacer.reserve(&labs, start + WINDOW), Duration::ZERO);
    }

    #[test]
    fn a_documented_limit_spreads_the_requests_over_the_minute() {
        let pacer = Pacer::new();
        let account = Endpoint::of("appendix/user_data");
        let start = Instant::now();

        for second in 0..6 {
            let now = start + Duration::from_secs(second);
            assert_eq!(pacer.reserve(&account, now), Duration::ZERO, "{second}");
        }
        let now = start + Duration::from_secs(10);
        assert_eq!(pacer.reserve(&account, now), Duration::from_secs(50));
        // A request that waits is not counted, and another endpoint does not wait.
        assert_eq!(pacer.reserve(&account, now), Duration::from_secs(50));
        assert_eq!(
            pacer.reserve(&Endpoint::of("serp/id_list"), now),
            Duration::ZERO
        );
        // The oldest request leaves the window after a minute, and one more fits.
        assert_eq!(pacer.reserve(&account, start + WINDOW), Duration::ZERO);
        assert_eq!(
            pacer.reserve(&account, start + WINDOW),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn every_request_counts_under_the_general_limit() {
        let pacer = Pacer::new();
        let start = Instant::now();
        let endpoints = [Endpoint::of(LABS), Endpoint::of("serp/live")];

        for sent in 0..GENERAL_LIMIT {
            let wait = pacer.reserve(&endpoints[sent % 2], start);
            assert_eq!(wait, Duration::ZERO, "{sent}");
        }
        assert_eq!(pacer.reserve(&endpoints[0], start), WINDOW);
        assert_eq!(pacer.reserve(&endpoints[1], start + WINDOW), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_request_waits_for_the_window_under_a_controlled_clock() {
        let pacer = Pacer::new();
        let labs = Endpoint::of(LABS);
        let start = Instant::now();

        let permit = pacer.admit(&labs).await;
        assert!(permit.is_some(), "Labs is capped");
        assert_eq!(Instant::now(), start);
        drop(permit);

        pacer.observe(&labs, 0, start);
        let _permit = pacer.admit(&labs).await;
        // The paused clock moves on only while the pacer sleeps; the timer may round the
        // sleep up to its next millisecond.
        let waited = Instant::now() - start;
        assert!(
            waited >= WINDOW && waited < WINDOW + Duration::from_millis(2),
            "{waited:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_request_lets_go_of_its_place_among_the_simultaneous_ones() {
        let pacer = Arc::new(Pacer::new());
        let labs = Endpoint::of(LABS);
        let other_labs = Endpoint::of("dataforseo_labs/google/keyword_ideas/live");
        let start = Instant::now();

        let mut held = Vec::new();
        for _ in 0..SIMULTANEOUS_LIMIT - 1 {
            held.push(pacer.admit(&other_labs).await);
        }
        pacer.observe(&labs, 0, start);
        let waiting = tokio::spawn({
            let pacer = Arc::clone(&pacer);
            async move { pacer.admit(&labs).await.is_some() }
        });
        tokio::task::yield_now().await;

        // The last place is free while the used-up endpoint waits for its window.
        assert_eq!(pacer.capped[0].available_permits(), 1);
        let last = pacer.admit(&other_labs).await;
        assert!(last.is_some());
        assert_eq!(Instant::now(), start);
        drop(last);
        assert!(waiting.await.expect("the task ends"));
        assert!(Instant::now() - start >= WINDOW);
    }
}

//! What every request has in common: timeouts, redirects, retries and errors.

use std::error::Error;
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{ClientBuilder, Response, header};

use crate::{Result, ServerError};

const RETRIES: u32 = 3;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Pace {
    pub connect: Duration,
    /// The longest wait for the next bytes of an answer. Whole answers have no
    /// deadline.
    pub stall: Duration,
    /// The first retry comes about this long after the failure.
    pub backoff: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            stall: Duration::from_secs(30),
            backoff: Duration::from_millis(300),
        }
    }
}

pub(crate) fn builder(pace: &Pace) -> ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(pace.connect)
        .redirect(same_origin())
        .referer(false)
        // Shorter than servers keep idle connections, so that a report isn't
        // sent into one that is just closing.
        .pool_idle_timeout(Duration::from_secs(20))
        // Finds out that a connection died with the network it was made on.
        .http2_keep_alive_interval(Duration::from_secs(10))
        .http2_keep_alive_timeout(Duration::from_secs(10))
}

/// Never takes a request, and with it the token, to another host, and never
/// from https to http.
pub(crate) fn same_origin() -> Policy {
    Policy::custom(|attempt| {
        let previous = attempt.previous();
        let same = previous
            .last()
            .is_some_and(|p| p.origin() == attempt.url().origin());
        if same && previous.len() <= 5 {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// For requests without a token: also follows a host's own move to https.
pub(crate) fn same_host() -> Policy {
    Policy::custom(|attempt| {
        let (previous, next) = (attempt.previous(), attempt.url());
        let same = previous.last().is_some_and(|p| {
            p.origin() == next.origin()
                || (p.host_str() == next.host_str()
                    && p.scheme() == "http"
                    && next.scheme() == "https")
        });
        if same && previous.len() <= 5 {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Only for requests that change nothing on the server.
pub(crate) async fn retrying<T, F>(backoff: Duration, mut attempt: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    for n in 0..RETRIES {
        match attempt().await {
            Err(error) if error.is_transient() => {
                tracing::debug!(%error, "trying again");
                tokio::time::sleep(delay(backoff, n, Duration::MAX)).await;
            }
            done => return done,
        }
    }
    attempt().await
}

/// Doubles with every failure. The random part keeps clients that failed
/// together from coming back together.
pub(crate) fn delay(first: Duration, failures: u32, longest: Duration) -> Duration {
    first
        .saturating_mul(1 << failures.min(16))
        .min(longest)
        .mul_f64(0.5 + fastrand::f64() / 2.0)
}

/// The innermost cause says the most, and never names the URL.
pub(crate) fn unreachable(error: reqwest::Error) -> ServerError {
    let error = error.without_url();
    let mut cause: &dyn Error = &error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    ServerError::Unreachable(cause.to_string())
}

/// Turns an answer without success into an error. `token` is cut from
/// whatever text the server sent.
pub(crate) async fn check(response: Response, token: &str) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    Err(match status.as_u16() {
        401 => ServerError::Unauthorized,
        403 => ServerError::Forbidden,
        404 => ServerError::NotFound,
        409 | 412 => ServerError::Conflict,
        code => {
            let message = if status.is_redirection() {
                "it sends the app to another address".into()
            } else {
                plain_text(response, token)
                    .await
                    .unwrap_or_else(|| status.canonical_reason().unwrap_or("no reason").into())
            };
            ServerError::Status {
                status: code,
                message,
            }
        }
    })
}

/// The first line of a plain-text answer. Web pages say nothing useful here.
async fn plain_text(mut response: Response, token: &str) -> Option<String> {
    if is_web_page(&response) {
        return None;
    }
    // More than the part that is shown, so that a token in it is whole.
    let mut bytes = Vec::new();
    while bytes.len() < 4096
        && let Some(chunk) = response.chunk().await.ok()?
    {
        bytes.extend_from_slice(&chunk);
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if !token.is_empty() {
        text = text.replace(token, "…");
    }
    let line: String = text.trim().lines().next()?.chars().take(200).collect();
    (!line.is_empty()).then_some(line)
}

/// Proxies and hotspot sign-in pages answer with these.
pub(crate) fn is_web_page(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/html"))
}

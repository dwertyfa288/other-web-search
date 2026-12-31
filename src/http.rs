//! One round trip to a search service, and what a refusal means to Astra.

use astra_plugin_sdk::prelude::*;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;

/// A real answer is some tens of kilobytes.
const LARGEST_ANSWER: usize = 2 * 1024 * 1024;

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("other-web-search/", env!("CARGO_PKG_VERSION")))
        // A redirect would carry the person's key to an address they never entered.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

/// Why a service did not search. The message is English: Astra's model reads it.
#[derive(Debug)]
pub struct Failure {
    pub code: WebSearchErrorCode,
    pub message: String,
    retry_after: u32,
}

impl Failure {
    pub fn new(code: WebSearchErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry_after: 0,
        }
    }

    pub fn and(mut self, next: &Self) -> Self {
        self.message = format!("{}; {}", self.message, next.message);
        self
    }
}

impl From<Failure> for WebSearchResponse {
    fn from(failure: Failure) -> Self {
        Self::refuse(failure.code, failure.message).with_retry_after(failure.retry_after)
    }
}

pub struct Answer {
    pub status: u16,
    pub body: Value,
    retry_after: u32,
}

/// The whole answer, whatever its status. A body that is not JSON reads as `null`.
pub async fn ask(name: &str, request: reqwest::RequestBuilder) -> Result<Answer, Failure> {
    let lost = |error: reqwest::Error| {
        if error.is_builder() {
            let why = "the saved key has characters that no key has";
            return Failure::new(WebSearchErrorCode::Auth, format!("{name}: {why}"));
        }
        let why = if error.is_timeout() {
            "no answer in time"
        } else if error.is_connect() {
            "could not connect"
        } else {
            "the connection was lost"
        };
        Failure::new(WebSearchErrorCode::Unavailable, format!("{name}: {why}"))
    };
    let mut response = request.send().await.map_err(lost)?;
    let status = response.status().as_u16();
    let retry_after = retry_after(response.headers());
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await.map_err(lost)? {
        bytes.extend_from_slice(&part);
        if bytes.len() > LARGEST_ANSWER {
            return Err(Failure::new(
                WebSearchErrorCode::Unavailable,
                format!("{name}: the answer is too large for a search result"),
            ));
        }
    }
    Ok(Answer {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or_default(),
        retry_after,
    })
}

/// Brave has no `Retry-After`: its `X-RateLimit-Reset` lists its limits, the shortest first.
fn retry_after(headers: &HeaderMap) -> u32 {
    let seconds = |value: &reqwest::header::HeaderValue| -> Option<u32> {
        value.to_str().ok()?.split(',').next()?.trim().parse().ok()
    };
    [headers.get(RETRY_AFTER), headers.get("x-ratelimit-reset")]
        .into_iter()
        .flatten()
        .find_map(seconds)
        .unwrap_or(0)
}

impl Answer {
    /// What a refusal means. `key` is cut out of the service's words: it may quote the request.
    pub fn refusal(&self, name: &str, key: &str) -> Failure {
        let word = |at: &str| self.body.pointer(at).and_then(Value::as_str);
        let kind = word("/error/code").unwrap_or_default();
        let has = |part: &str| kind.contains(part);
        // Brave answers a wrong key with 422 and a spent plan with 429; Tavily has its own
        // statuses for a spent plan.
        let (code, why) = if has("TOKEN") || has("SUBSCRIPTION") {
            (WebSearchErrorCode::Auth, "the key was not accepted")
        } else if has("QUOTA") || matches!(self.status, 402 | 432 | 433) {
            (
                WebSearchErrorCode::Quota,
                "the plan or the money is used up",
            )
        } else {
            match self.status {
                401 | 403 => (WebSearchErrorCode::Auth, "the key was not accepted"),
                429 => (WebSearchErrorCode::RateLimited, "too many requests"),
                500.. => (
                    WebSearchErrorCode::Unavailable,
                    "the service is not working",
                ),
                _ => (WebSearchErrorCode::Unavailable, "the request was refused"),
            }
        };
        let said = [
            "/error",
            "/error/detail",
            "/error/message",
            "/detail/error",
            "/detail",
            "/message",
        ]
        .into_iter()
        .find_map(word)
        .unwrap_or_default();
        let said = if key.len() >= 8 {
            said.replace(key, "•••")
        } else {
            said.to_string()
        };
        let said: String = said.chars().take(200).collect();
        let message = if said.is_empty() {
            format!("{name}: {why} (HTTP {})", self.status)
        } else {
            format!("{name}: {why} ({said})")
        };
        Failure {
            retry_after: self.retry_after,
            ..Failure::new(code, message)
        }
    }
}

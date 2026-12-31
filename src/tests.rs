//! The whole plugin against stand-in services: a local server that keeps what it was sent and
//! gives the answers a test wrote.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use astra_plugin_sdk::testing::{Harness, Running};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

struct Asked {
    head: String,
    body: Value,
}

struct Server {
    url: String,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl Server {
    /// Answers each request with the next of `answers`: a status and a body.
    async fn with(answers: Vec<(u16, String)>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
        let kept = asked.clone();
        let mut answers = VecDeque::from(answers);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let (head, start) = loop {
                    let mut part = [0; 4096];
                    let n = socket.read(&mut part).await.unwrap();
                    raw.extend_from_slice(&part[..n]);
                    if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&raw[..at]).to_lowercase(), at + 4);
                    }
                };
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |n| n.parse().unwrap());
                while raw.len() < start + length {
                    let mut part = [0; 4096];
                    let n = socket.read(&mut part).await.unwrap();
                    raw.extend_from_slice(&part[..n]);
                }
                let body = serde_json::from_slice(&raw[start..]).unwrap_or(Value::Null);
                kept.lock().unwrap().push(Asked { head, body });
                let (status, answer) = answers.pop_front().expect("one request too many");
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        Self { url, asked }
    }

    fn body(&self, at: usize) -> Value {
        self.asked.lock().unwrap()[at].body.clone()
    }

    fn head(&self, at: usize) -> String {
        self.asked.lock().unwrap()[at].head.clone()
    }

    fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

async fn plugin(server: &Server, config: Value) -> Running<OtherWebSearch> {
    let endpoints = Endpoints {
        brave: server.url.clone(),
        tavily: server.url.clone(),
        exa: server.url.clone(),
    };
    Harness::new(OtherWebSearch::at(endpoints))
        .with_config(config)
        .start()
        .await
        .unwrap()
}

fn request() -> WebSearchRequest {
    WebSearchRequest {
        query: "погода".into(),
        count: 2,
        freshness: WebSearchFreshness::Week,
        country: Some("DE".into()),
        language: Some("ja".into()),
    }
}

async fn search(h: &Running<OtherWebSearch>) -> WebSearchResponse {
    h.web_search(request()).await.unwrap()
}

fn found(response: WebSearchResponse) -> Vec<WebSearchHit> {
    match response {
        WebSearchResponse::Hits(hits) => hits,
        refused => panic!("{refused:?}"),
    }
}

fn refused(response: WebSearchResponse) -> (WebSearchErrorCode, String, u32) {
    match response {
        WebSearchResponse::Refused {
            code,
            message,
            retry_after_secs,
        } => (code, message, retry_after_secs),
        hits => panic!("{hits:?}"),
    }
}

fn hit(title: &str, snippet: &str) -> WebSearchHit {
    WebSearchHit::new(title, "https://a.example")
        .with_snippet(snippet)
        .with_published("2026-12-30")
}

#[tokio::test]
async fn every_service_is_asked_and_read_in_its_own_way() {
    let brave = json!({"web": {"results": [
        {"title": "A", "url": "https://a.example", "description": "text", "page_age": "2026-12-30T10:00:00"},
        {"title": "no address"},
    ]}});
    let tavily = json!({"results": [
        {"title": "A", "url": "https://a.example", "content": "text", "published_date": "2026-12-30"},
    ]});
    let exa = json!({"results": [
        {"title": null, "url": "https://a.example", "highlights": ["one", "two"], "publishedDate": "2026-12-30T00:00:00.000Z"},
    ]});
    let row = json!({"title": "A", "url": "https://a.example", "content": "text", "publishedDate": "2026-12-30T00:00:00"});
    let searxng = json!({"results": [row, row, row]});
    let answers = [brave, tavily, exa, searxng].map(|body| (200, body.to_string()));
    let server = Server::with(answers.to_vec()).await;

    let h = plugin(&server, json!({"brave_key": " k-1\n"})).await;
    assert_eq!(found(search(&h).await), [hit("A", "text")]);
    let head = server.head(0);
    for part in [
        "count=2",
        "freshness=pw",
        "country=de",
        "search_lang=jp",
        "x-subscription-token: k-1\r",
    ] {
        assert!(head.contains(part), "{part}: {head}");
    }

    let h = plugin(&server, json!({"tavily_key": "k-2"})).await;
    assert_eq!(found(search(&h).await), [hit("A", "text")]);
    assert!(server.head(1).contains("authorization: bearer k-2"));
    assert_eq!(
        server.body(1),
        json!({"query": "погода", "max_results": 2, "time_range": "week", "language": "ja"})
    );

    let h = plugin(&server, json!({"exa_key": "k-3"})).await;
    assert_eq!(
        found(search(&h).await),
        [hit("https://a.example", "one … two")]
    );
    assert!(server.head(2).contains("x-api-key: k-3"));
    let sent = server.body(2);
    assert_eq!(
        (&sent["numResults"], &sent["userLocation"]),
        (&json!(2), &json!("DE"))
    );
    assert!(sent["startPublishedDate"].as_str().unwrap().ends_with('Z'));

    let h = plugin(&server, json!({"searxng": server.url})).await;
    assert_eq!(found(search(&h).await).len(), 2);
    let head = server.head(3);
    assert!(head.starts_with("get /search?q="), "{head}");
    assert!(
        head.contains("format=json&time_range=week&language=ja"),
        "{head}"
    );
}

#[tokio::test]
async fn the_next_service_answers_when_the_first_cannot() {
    let spent = json!({"detail": {"error": "limit"}}).to_string();
    let empty = json!({"results": []}).to_string();
    let server = Server::with(vec![(432, spent), (200, empty)]).await;
    let config = json!({"brave_key": "", "tavily_key": "t", "exa_key": "e", "ask_first": "Tavily"});
    let h = plugin(&server, config).await;
    // Nothing found is an answer: nobody else is asked, and paid.
    assert_eq!(found(search(&h).await), []);
    assert!(server.head(0).contains("bearer t"));
    assert!(server.head(1).contains("x-api-key: e"));
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn a_refusal_says_what_it_means_and_never_shows_the_key() {
    let brave = |code: &str| json!({"error": {"code": code, "detail": "about secret-key-1"}});
    let text = |body: Value| body.to_string();
    let server = Server::with(vec![
        (422, text(brave("SUBSCRIPTION_TOKEN_INVALID"))),
        (429, text(brave("QUOTA_LIMITED"))),
        (429, text(brave("RATE_LIMITED"))),
        (502, "<html>".into()),
        (200, "<html>".into()),
    ])
    .await;
    let h = plugin(&server, json!({"brave_key": "secret-key-1"})).await;
    for expected in [
        WebSearchErrorCode::Auth,
        WebSearchErrorCode::Quota,
        WebSearchErrorCode::RateLimited,
        WebSearchErrorCode::Unavailable,
        WebSearchErrorCode::Unavailable,
    ] {
        let (code, message, _) = refused(search(&h).await);
        assert_eq!(code, expected, "{message}");
        assert!(message.starts_with("Brave Search: "), "{message}");
        assert!(!message.contains("secret-key-1"), "{message}");
    }

    let h = plugin(&server, json!({})).await;
    assert_eq!(
        refused(search(&h).await).0,
        WebSearchErrorCode::NotConfigured
    );
}

#[tokio::test]
async fn an_unknown_country_or_language_does_not_stop_the_search() {
    let refusal = json!({"error": {"code": "VALIDATION", "detail": "country"}}).to_string();
    let empty = json!({"web": {"results": []}}).to_string();
    let server = Server::with(vec![(422, refusal), (200, empty)]).await;
    let h = plugin(&server, json!({"brave_key": "k"})).await;
    assert_eq!(found(search(&h).await), []);
    let head = server.head(1);
    assert!(
        !head.contains("country=") && !head.contains("search_lang="),
        "{head}"
    );
    assert!(head.contains("freshness=pw"), "{head}");
}

#[test]
fn the_languages_have_the_same_texts() {
    let keys = |text: &str| -> Vec<String> {
        let texts: serde_json::Map<String, Value> = serde_json::from_str(text).unwrap();
        texts.keys().cloned().collect()
    };
    assert_eq!(
        keys(include_str!("../locales/en.json")),
        keys(include_str!("../locales/ru.json"))
    );
}

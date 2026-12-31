//! The four services: how each is asked for a search, and where its answer has what Astra wants.

use std::net::IpAddr;
use std::time::Duration;

use astra_plugin_sdk::prelude::*;
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use reqwest::{Client, RequestBuilder, Url};
use serde_json::{Value, json};

use crate::http::{Failure, ask};
use crate::settings::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Brave,
    Tavily,
    Exa,
    /// The person's own server: an address and no key.
    Searxng,
}

impl Service {
    pub const ALL: [Self; 4] = [Self::Brave, Self::Tavily, Self::Exa, Self::Searxng];

    pub fn name(self) -> &'static str {
        match self {
            Self::Brave => "Brave Search",
            Self::Tavily => "Tavily",
            Self::Exa => "Exa",
            Self::Searxng => "SearXNG",
        }
    }
}

/// Where the services are; a test puts its own server here.
pub struct Endpoints {
    pub brave: String,
    pub tavily: String,
    pub exa: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            brave: "https://api.search.brave.com/res/v1/web/search".into(),
            tavily: "https://api.tavily.com/search".into(),
            exa: "https://api.exa.ai/search".into(),
        }
    }
}

pub async fn search(
    client: &Client,
    endpoints: &Endpoints,
    service: Service,
    settings: &Settings,
    req: &WebSearchRequest,
    time: Duration,
) -> Result<Vec<WebSearchHit>, Failure> {
    let set_up = settings.of(service);
    let asked = |req: &WebSearchRequest| -> Result<RequestBuilder, Failure> {
        let request = match service {
            Service::Brave => brave(client.get(&endpoints.brave), set_up, req),
            Service::Tavily => tavily(client.post(&endpoints.tavily), set_up, req),
            Service::Exa => exa(client.post(&endpoints.exa), set_up, req),
            Service::Searxng => searxng(client.get(instance(set_up)?), req),
        };
        Ok(request.timeout(time))
    };
    let name = service.name();
    let mut answer = ask(name, asked(req)?).await?;
    // A country or a language the service does not have: its lists are shorter than ISO's.
    if matches!(answer.status, 400 | 422)
        && (req.country.is_some() || req.language.is_some())
        && answer.refusal(name, set_up).code == WebSearchErrorCode::Unavailable
    {
        let plain = WebSearchRequest {
            country: None,
            language: None,
            ..req.clone()
        };
        answer = ask(name, asked(&plain)?).await?;
    }
    if service == Service::Searxng && answer.status == 403 {
        return Err(Failure::new(
            WebSearchErrorCode::NotConfigured,
            "SearXNG: the server refused the request (403). Usually its JSON output is off: `json` \
             goes into `search.formats` in its settings.yml",
        ));
    }
    if !(200..300).contains(&answer.status) {
        return Err(answer.refusal(name, set_up));
    }
    if !answer.body.is_object() {
        return Err(Failure::new(
            WebSearchErrorCode::Unavailable,
            format!("{name}: the answer is not a search result"),
        ));
    }
    let results = match service {
        Service::Brave => &answer.body["web"]["results"],
        _ => &answer.body["results"],
    };
    let hits = results.as_array().into_iter().flatten();
    Ok(hits
        .filter_map(|result| hit(service, result))
        .take(req.count as usize)
        .collect())
}

fn brave(request: RequestBuilder, key: &str, req: &WebSearchRequest) -> RequestBuilder {
    let mut query = vec![("q", req.query.clone()), ("count", req.count.to_string())];
    let age = match req.freshness {
        WebSearchFreshness::Any => None,
        WebSearchFreshness::Day => Some("pd"),
        WebSearchFreshness::Week => Some("pw"),
        WebSearchFreshness::Month => Some("pm"),
        WebSearchFreshness::Year => Some("py"),
    };
    query.extend(age.map(|age| ("freshness", age.to_string())));
    query.extend(req.country.clone().map(|country| ("country", country)));
    // Three languages have codes of Brave's own.
    let language = req.language.as_deref().map(|language| match language {
        "ja" => "jp",
        "zh" => "zh-hans",
        "pt" => "pt-br",
        other => other,
    });
    query.extend(language.map(|language| ("search_lang", language.to_string())));
    request
        .query(&query)
        .header("accept", "application/json")
        .header("x-subscription-token", key)
}

/// Tavily takes a country by its English name only, so it is not asked for one.
fn tavily(request: RequestBuilder, key: &str, req: &WebSearchRequest) -> RequestBuilder {
    let mut body = json!({"query": req.query, "max_results": req.count});
    if req.freshness != WebSearchFreshness::Any {
        body["time_range"] = req.freshness.as_str().into();
    }
    if let Some(language) = &req.language {
        body["language"] = language.as_str().into();
    }
    request.bearer_auth(key).json(&body)
}

fn exa(request: RequestBuilder, key: &str, req: &WebSearchRequest) -> RequestBuilder {
    // Without `contents` there would be titles only.
    let mut body = json!({
        "query": req.query,
        "numResults": req.count,
        "contents": {"highlights": true},
    });
    let days = match req.freshness {
        WebSearchFreshness::Any => None,
        WebSearchFreshness::Day => Some(1),
        WebSearchFreshness::Week => Some(7),
        WebSearchFreshness::Month => Some(31),
        WebSearchFreshness::Year => Some(366),
    };
    if let Some(days) = days {
        let since = Utc::now() - TimeDelta::days(days);
        body["startPublishedDate"] = since.to_rfc3339_opts(SecondsFormat::Millis, true).into();
    }
    if let Some(country) = &req.country {
        body["userLocation"] = country.as_str().into();
    }
    request.header("x-api-key", key).json(&body)
}

fn searxng(request: RequestBuilder, req: &WebSearchRequest) -> RequestBuilder {
    let mut query = vec![("q", req.query.as_str()), ("format", "json")];
    if req.freshness != WebSearchFreshness::Any {
        query.push(("time_range", req.freshness.as_str()));
    }
    query.extend(
        req.language
            .as_deref()
            .map(|language| ("language", language)),
    );
    request.query(&query).header("accept", "application/json")
}

/// The search address of the person's SearXNG, however they pasted it.
fn instance(address: &str) -> Result<Url, Failure> {
    let wrong = |why: &str| {
        Failure::new(
            WebSearchErrorCode::NotConfigured,
            format!(
                "SearXNG: {why}. The address is in the settings of the Other Web Search plugin"
            ),
        )
    };
    let address = address.split(['?', '#']).next().unwrap_or_default();
    let address = address.trim_end_matches('/');
    let address = address.strip_suffix("/search").unwrap_or(address);
    let address = if address.contains("://") {
        address.to_string()
    } else {
        format!("http://{address}")
    };
    let url = Url::parse(&format!("{address}/search"))
        .map_err(|_| wrong("the saved address is not a web address"))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if at_home(&url) => Ok(url),
        // Everybody on the way would read what the person searches for.
        "http" => Err(wrong("a server on the internet needs an https:// address")),
        _ => Err(wrong("the saved address is not a web address")),
    }
}

/// Whether the address is on this computer or its network.
fn at_home(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
        }
        Err(_) => {
            !host.contains('.')
                || [
                    ".local",
                    ".lan",
                    ".home",
                    ".internal",
                    ".localhost",
                    ".home.arpa",
                ]
                .iter()
                .any(|end| host.ends_with(end))
        }
    }
}

/// Markup in the texts is taken off by Astra.
fn hit(service: Service, result: &Value) -> Option<WebSearchHit> {
    let word = |name: &str| result[name].as_str().unwrap_or_default();
    let url = word("url");
    if url.is_empty() {
        return None;
    }
    let (snippet, date) = match service {
        Service::Brave => (word("description").to_string(), word("page_age")),
        Service::Tavily => (word("content").to_string(), word("published_date")),
        Service::Exa => {
            let parts = result["highlights"].as_array().into_iter().flatten();
            let parts: Vec<&str> = parts.filter_map(Value::as_str).collect();
            (parts.join(" … "), word("publishedDate"))
        }
        Service::Searxng => (word("content").to_string(), word("publishedDate")),
    };
    let title = Some(word("title")).filter(|title| !title.is_empty());
    let mut hit = WebSearchHit::new(title.unwrap_or(url), url).with_snippet(snippet);
    hit.published = day(date);
    Some(hit)
}

/// `2026-12-31` out of `2026-12-31T10:00:00`, or out of `Thu, 31 Dec 2026 10:00:00 GMT`.
fn day(date: &str) -> Option<String> {
    let iso = date.get(..10).unwrap_or_default();
    if chrono::NaiveDate::parse_from_str(iso, "%Y-%m-%d").is_ok() {
        return Some(iso.to_string());
    }
    let date = DateTime::parse_from_rfc2822(date).ok()?;
    Some(date.format("%Y-%m-%d").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_read_however_it_was_pasted() {
        for (pasted, read) in [
            ("localhost:8080", "http://localhost:8080/search"),
            ("http://192.168.1.5:8080/", "http://192.168.1.5:8080/search"),
            (
                "https://s.example.org/search?q=x",
                "https://s.example.org/search",
            ),
            (
                "https://example.org/searxng",
                "https://example.org/searxng/search",
            ),
            ("http://[::1]:8080", "http://[::1]:8080/search"),
        ] {
            assert_eq!(instance(pasted).unwrap().as_str(), read);
        }
        for wrong in ["http://s.example.org", "http://8.8.8.8", "ftp://nas"] {
            let refused = instance(wrong).unwrap_err();
            assert_eq!(refused.code, WebSearchErrorCode::NotConfigured, "{wrong}");
        }
    }

    #[test]
    fn dates_of_every_service_become_a_day() {
        assert_eq!(day("2026-12-31T10:00:00").as_deref(), Some("2026-12-31"));
        let mail = day("Thu, 31 Dec 2026 10:00:00 GMT");
        assert_eq!(mail.as_deref(), Some("2026-12-31"));
        assert_eq!(day("вчера"), None);
        assert_eq!(day(""), None);
    }
}

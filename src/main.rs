//! Brave Search, Tavily, Exa and SearXNG as one web search provider of Astra.
//!
//! Astra shows a plugin as ONE provider, so the services share it: the one the person put first is
//! asked, then the others that are set up, until one answers. [`services`] knows how each is asked
//! and read, [`http`] what a failure means to Astra.

mod http;
mod services;
mod settings;

use std::sync::Arc;
use std::time::{Duration, Instant};

use astra_plugin_sdk::prelude::*;
use tokio::sync::RwLock;

use http::Failure;
use services::Endpoints;
use settings::Settings;

/// Astra stops waiting for a plugin's search after 30 seconds.
const TIME_FOR_ALL: Duration = Duration::from_secs(27);
/// Short enough that a silent service leaves time for the next one.
const TIME_FOR_ONE: Duration = Duration::from_secs(12);

struct OtherWebSearch {
    endpoints: Endpoints,
    settings: RwLock<Arc<Settings>>,
    client: reqwest::Client,
}

impl Default for OtherWebSearch {
    fn default() -> Self {
        Self::at(Endpoints::default())
    }
}

impl OtherWebSearch {
    fn at(endpoints: Endpoints) -> Self {
        Self {
            endpoints,
            settings: RwLock::default(),
            client: http::client(),
        }
    }

    async fn search(&self, req: &WebSearchRequest) -> Result<Vec<WebSearchHit>, Failure> {
        let settings = self.settings.read().await.clone();
        let started = Instant::now();
        let mut failed: Option<Failure> = None;
        for service in settings.order() {
            let left = TIME_FOR_ALL.saturating_sub(started.elapsed());
            if left < Duration::from_secs(1) {
                break;
            }
            let answer = services::search(
                &self.client,
                &self.endpoints,
                service,
                &settings,
                req,
                left.min(TIME_FOR_ONE),
            );
            match answer.await {
                Ok(hits) => return Ok(hits),
                Err(failure) => {
                    tracing::warn!("{}", failure.message);
                    // The code is the first service's: it is the one the person wants working.
                    failed = Some(match failed {
                        Some(first) => first.and(&failure),
                        None => failure,
                    });
                }
            }
        }
        Err(failed.unwrap_or_else(|| {
            Failure::new(
                WebSearchErrorCode::NotConfigured,
                "no search service is set up: a key for Brave Search, Tavily or Exa, or a SearXNG \
                 address, goes into the settings of the Other Web Search plugin",
            )
        }))
    }
}

#[astra::plugin]
impl OtherWebSearch {
    #[hook]
    async fn on_config(&self, _ctx: &PluginContext, new: Settings) {
        *self.settings.write().await = Arc::new(new.trimmed());
    }

    #[hook]
    async fn web_search(
        &self,
        _ctx: &PluginContext,
        req: WebSearchRequest,
    ) -> anyhow::Result<WebSearchResponse> {
        Ok(match self.search(&req).await {
            Ok(hits) => WebSearchResponse::hits(hits),
            Err(failure) => failure.into(),
        })
    }
}

astra::main!(OtherWebSearch::default());

#[cfg(test)]
mod tests;

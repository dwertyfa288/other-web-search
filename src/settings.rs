//! What the person entered in the plugin's settings.

use astra_plugin_sdk::prelude::*;

use crate::services::Service;

#[astra::config]
#[derive(Clone, Default)]
pub struct Settings {
    pub brave_key: String,
    pub tavily_key: String,
    pub exa_key: String,
    pub searxng: String,
    /// A service's name, as the settings show it.
    pub ask_first: String,
}

impl Settings {
    /// Keys and addresses are pasted, often with a line break.
    pub fn trimmed(mut self) -> Self {
        for text in [
            &mut self.brave_key,
            &mut self.tavily_key,
            &mut self.exa_key,
            &mut self.searxng,
        ] {
            *text = text.trim().to_string();
        }
        self
    }

    /// The service's key, or for SearXNG its address.
    pub fn of(&self, service: Service) -> &str {
        match service {
            Service::Brave => &self.brave_key,
            Service::Tavily => &self.tavily_key,
            Service::Exa => &self.exa_key,
            Service::Searxng => &self.searxng,
        }
    }

    /// The services that are set up, the person's first choice in front.
    pub fn order(&self) -> Vec<Service> {
        let mut order: Vec<Service> = Service::ALL
            .into_iter()
            .filter(|service| !self.of(*service).is_empty())
            .collect();
        order.sort_by_key(|service| service.name() != self.ask_first);
        order
    }
}

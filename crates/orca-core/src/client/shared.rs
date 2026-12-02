//! The session's current client and settings, shared with what the session wired (its
//! sub-agents, their compactor, their tool pipeline). A session can swap its client after the
//! agents were wired (the web host resolves the router's model on the Lead's first turn; a new
//! router key makes a new client), so the agents read the current one on every request instead
//! of keeping a copy of the one they were wired with.

use std::sync::{Arc, RwLock};

use super::OpenAiClient;
use crate::config::OrcaConfig;

#[derive(Clone)]
pub struct SharedClient {
    inner: Arc<RwLock<(OpenAiClient, Arc<OrcaConfig>)>>,
}

impl SharedClient {
    pub fn new(client: OpenAiClient, config: OrcaConfig) -> Self {
        Self {
            inner: Arc::new(RwLock::new((client, Arc::new(config)))),
        }
    }

    /// The current client (a cheap clone: its HTTP pool is shared).
    pub fn client(&self) -> OpenAiClient {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    /// The current settings.
    pub fn config(&self) -> Arc<OrcaConfig> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }

    /// Replace both (the session's client or settings changed).
    pub fn set(&self, client: OpenAiClient, config: OrcaConfig) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = (client, Arc::new(config));
    }
}

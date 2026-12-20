//! OpenOrca core: configuration (byte-compatible with the C# `config.json`), the
//! OpenAI-compatible chat client and the agent loop.

pub mod agent;
pub mod attachments;
pub mod brand;
pub mod chat;
pub mod client;
pub mod config;
pub mod engine_prefs;
pub mod engines;
pub mod hooks;
pub mod live;
pub mod local_sothoth;
pub mod logging;
pub mod media_route;
pub mod names;
pub mod net_error;
pub mod orchestration;
pub mod profiles;
pub mod progress;
pub mod router_available;
pub mod router_link;
pub mod router_mode;
pub mod session;
pub mod slots;
pub mod sso;
pub mod sync;

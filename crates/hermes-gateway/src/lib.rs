//! Multi-platform Hermes gateway daemon (`hermes-gateway`), mirrored 1:1 from
//! `./reference/hermes-agent/gateway/`, `cron/`, `bots/`, and `session_rules/`.

pub mod adapter;
pub mod bots;
pub mod chunking;
pub mod cron;
pub mod daemon;
pub mod delivery;
pub mod ipc;
pub mod pairing;
pub mod platforms;
pub mod session;
pub mod session_rules_automation;
pub mod session_rules_gw;

use std::sync::Arc;

use hermes_core::agent::AIAgent;

/// Injectable factory producing a live `AIAgent` for a gateway session key/id and optional model.
pub type GatewayAgentFactory =
    Arc<dyn Fn(&str, Option<&str>) -> Result<AIAgent, String> + Send + Sync + 'static>;

/// Injectable profile-aware factory producing a live `AIAgent` for `(profile, session_id, model)`.
pub type ProfileAgentFactory =
    Arc<dyn Fn(&str, &str, Option<&str>) -> Result<AIAgent, String> + Send + Sync + 'static>;

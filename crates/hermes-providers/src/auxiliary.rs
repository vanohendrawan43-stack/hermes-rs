//! `AuxiliaryClient` implementing `hermes_types::traits::AuxiliaryLlm`
//! (`agent/auxiliary_client.py::call_llm`) for compression, summaries, smart
//! approvals, and background reviews.

use std::sync::Arc;

use async_trait::async_trait;
use hermes_types::traits::{AuxiliaryLlm, AuxiliaryLlmRequest};
use hermes_types::wire::Message;
use hermes_types::{HermesError, Result};
use tokio_util::sync::CancellationToken;

use crate::{CompletionRequest, ProviderTransport};

/// Auxiliary LLM client backed by any `ProviderTransport`.
pub struct AuxiliaryClient {
    transport: Arc<dyn ProviderTransport>,
    default_model: String,
}

impl AuxiliaryClient {
    pub fn new(transport: Arc<dyn ProviderTransport>, default_model: impl Into<String>) -> Self {
        Self {
            transport,
            default_model: default_model.into(),
        }
    }
}

#[async_trait]
impl AuxiliaryLlm for AuxiliaryClient {
    async fn call_llm(&self, request: AuxiliaryLlmRequest) -> Result<Message> {
        let model = request
            .model_override
            .unwrap_or_else(|| self.default_model.clone());
        let mut req = CompletionRequest::new(model, request.messages);
        req.temperature = request.temperature;
        req.max_tokens = request.max_tokens;
        req.stream = false;

        let resp = self
            .transport
            .complete(req, CancellationToken::new())
            .await
            .map_err(|e| HermesError::Provider {
                provider: format!("auxiliary({})", request.task),
                message: e.to_string(),
            })?;

        Ok(resp.message)
    }
}

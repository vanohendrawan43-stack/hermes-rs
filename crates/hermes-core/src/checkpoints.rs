//! Turn checkpoints & rewind/rollback (`agent/checkpoints/`).

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult};

/// A recorded transcript checkpoint before a user turn or tool mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpoint {
    pub index: usize,
    pub message_len: usize,
    pub label: String,
}

/// Manages ordered turn checkpoints for `/undo`, `/rewind`, and `/rollback`.
#[derive(Debug, Default, Clone)]
pub struct CheckpointManager {
    checkpoints: Vec<TurnCheckpoint>,
}

impl CheckpointManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, message_len: usize, label: impl Into<String>) -> TurnCheckpoint {
        let cp = TurnCheckpoint {
            index: self.checkpoints.len(),
            message_len,
            label: label.into(),
        };
        self.checkpoints.push(cp.clone());
        cp
    }

    pub fn list(&self) -> &[TurnCheckpoint] {
        &self.checkpoints
    }

    /// Compute the target message length for rewinding to `checkpoint_index`,
    /// pruning any newer checkpoints.
    pub fn rewind_len(&mut self, checkpoint_index: usize) -> CoreResult<usize> {
        let cp = self
            .checkpoints
            .get(checkpoint_index)
            .ok_or_else(|| {
                CoreError::Checkpoint(format!("invalid checkpoint index {checkpoint_index}"))
            })?
            .clone();
        self.checkpoints.truncate(checkpoint_index);
        Ok(cp.message_len)
    }
}

//! Bound user-device backend (`terminal_backends/device.py`).
//! Never selected via `terminal.backend`; bound explicitly to a connected
//! companion device channel implementing `DeviceExecTransport`.

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;

use crate::{ExecOutput, ExecRequest, ProcessStatus, SandboxError, SandboxResult, TerminalBackend};

/// Transport channel to a bound user device (`tools/user_device/`).
#[async_trait]
pub trait DeviceExecTransport: Send + Sync {
    async fn exec_on_device(&self, request: ExecRequest) -> SandboxResult<ExecOutput>;
    async fn fetch_file_from_device(&self, remote_path: &str) -> SandboxResult<Vec<u8>>;
}

/// Terminal backend delegating execution to a bound user device.
pub struct DeviceBackend {
    device_id: String,
    cwd: Mutex<String>,
    transport: Arc<dyn DeviceExecTransport>,
}

impl DeviceBackend {
    pub fn new(
        device_id: impl Into<String>,
        initial_cwd: impl Into<String>,
        transport: Arc<dyn DeviceExecTransport>,
    ) -> Self {
        Self {
            device_id: device_id.into(),
            cwd: Mutex::new(initial_cwd.into()),
            transport,
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }
}

#[async_trait]
impl TerminalBackend for DeviceBackend {
    fn backend_name(&self) -> &str {
        "device"
    }

    fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput> {
        let out = self.transport.exec_on_device(request).await?;
        if let Some(ref updated) = out.cwd {
            *self.cwd.lock() = updated.clone();
        }
        Ok(out)
    }

    async fn fetch_file(&self, remote_path: &str) -> SandboxResult<Vec<u8>> {
        self.transport.fetch_file_from_device(remote_path).await
    }

    async fn fetch_realpath(&self, remote_path: &str) -> SandboxResult<String> {
        Ok(remote_path.to_owned())
    }

    async fn start_process(&self, _command: &str, _cwd: Option<&str>) -> SandboxResult<String> {
        Err(SandboxError::Process(
            "bound device backend does not support detached background processes".to_string(),
        ))
    }

    async fn poll_process(&self, _process_id: &str) -> SandboxResult<ProcessStatus> {
        Err(SandboxError::Process(
            "bound device backend does not support detached background processes".to_string(),
        ))
    }

    async fn write_stdin(&self, _process_id: &str, _data: &str) -> SandboxResult<()> {
        Err(SandboxError::Process(
            "bound device backend does not support detached background processes".to_string(),
        ))
    }

    async fn kill_process(&self, _process_id: &str) -> SandboxResult<()> {
        Ok(())
    }

    async fn cleanup(&self) -> SandboxResult<()> {
        Ok(())
    }
}

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use hermes_sandbox::daytona::{DAYTONA_MAX_DISK_GIB, DaytonaBackend, DaytonaConfig};
use hermes_sandbox::device::{DeviceBackend, DeviceExecTransport};
use hermes_sandbox::docker::validate_docker_mount;
use hermes_sandbox::local::LocalBackend;
use hermes_sandbox::modal::{ModalAuth, ModalBackend, ModalConfig};
use hermes_sandbox::ssh::{SshBackend, SshConfig};
use hermes_sandbox::vercel::{VercelSandboxBackend, VercelSandboxConfig};
use hermes_sandbox::{
    EXIT_CODE_INTERRUPTED, EXIT_CODE_TIMEOUT, ExecOutput, ExecRequest, SandboxResult,
    TerminalBackend,
};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn test_local_backend_native_windows_and_posix() {
    let tmp = TempDir::new().unwrap();
    let subdir = tmp.path().join("nested_dir");
    fs::create_dir_all(&subdir).unwrap();
    let sample_file = subdir.join("hello.txt");
    fs::write(&sample_file, b"hello hermes sandbox").unwrap();

    let backend = LocalBackend::new(tmp.path());
    assert_eq!(backend.backend_name(), "local");
    assert!(backend.is_local());
    assert!(backend.uses_host_filesystem());

    // 1. Env snapshot persistence
    backend.set_env("HERMES_TEST_VAR", "rust_native_ok");
    let env_cmd = if cfg!(windows) {
        "Write-Output $env:HERMES_TEST_VAR"
    } else {
        "echo $HERMES_TEST_VAR"
    };
    let out = backend.execute(ExecRequest::new(env_cmd)).await.unwrap();
    assert_eq!(out.returncode, 0);
    assert!(out.output.contains("rust_native_ok"));

    // 2. CWD persistence across calls
    let cd_cmd = if cfg!(windows) {
        "Set-Location nested_dir"
    } else {
        "cd nested_dir"
    };
    let out_cd = backend.execute(ExecRequest::new(cd_cmd)).await.unwrap();
    assert_eq!(out_cd.returncode, 0);
    assert!(
        backend.cwd().to_ascii_lowercase().ends_with("nested_dir"),
        "expected CWD to persist into nested_dir, got {}",
        backend.cwd()
    );

    // 3. fetch_file, fetch_file_chunks, fetch_realpath (relative to persisted CWD!)
    let bytes = backend.fetch_file("hello.txt").await.unwrap();
    assert_eq!(bytes, b"hello hermes sandbox");
    let chunks = backend.fetch_file_chunks("hello.txt", 6).await.unwrap();
    assert_eq!(chunks.len(), 4);
    let real = backend.fetch_realpath("hello.txt").await.unwrap();
    assert!(real.to_ascii_lowercase().ends_with("hello.txt"));

    // 4. Timeout enforcement -> returncode 124
    let sleep_cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 5"
    } else {
        "sleep 5"
    };
    let mut timeout_req = ExecRequest::new(sleep_cmd);
    timeout_req.timeout = Duration::from_millis(250);
    let out_to = backend.execute(timeout_req).await.unwrap();
    assert!(out_to.timed_out);
    assert_eq!(out_to.returncode, EXIT_CODE_TIMEOUT);

    // 5. Cancellation -> returncode 130
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut cancel_req = ExecRequest::new(sleep_cmd);
    cancel_req.cancel = cancel;
    let out_cancel = backend.execute(cancel_req).await.unwrap();
    assert!(out_cancel.interrupted);
    assert_eq!(out_cancel.returncode, EXIT_CODE_INTERRUPTED);

    // 6. Long-lived background process lifecycle
    let proc_cmd = if cfg!(windows) {
        "Write-Output 'bg_ready'; Start-Sleep -Seconds 5"
    } else {
        "echo bg_ready; sleep 5"
    };
    let pid = backend.start_process(proc_cmd, None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = backend.poll_process(&pid).await.unwrap();
    assert_eq!(status.id, pid);
    backend.kill_process(&pid).await.unwrap();
    backend.cleanup().await.unwrap();
}

#[test]
fn test_docker_mount_guards_and_ssh_framing() {
    // Blocked sensitive mounts
    assert!(validate_docker_mount("/:/host").is_err());
    assert!(validate_docker_mount("/etc:/etc:ro").is_err());
    assert!(validate_docker_mount("/var/run/docker.sock:/var/run/docker.sock").is_err());
    assert!(validate_docker_mount("C:\\Windows:/win").is_err());
    assert!(validate_docker_mount("/home/alice/.ssh:/root/.ssh").is_err());
    assert!(validate_docker_mount("/app/.env:/workspace/.env").is_err());

    // Safe workspace mounts
    assert!(validate_docker_mount("/tmp/work:/workspace").is_ok());
    assert!(validate_docker_mount("D:\\hermes-rs:/workspace").is_ok());

    // SSH command quoting & env passthrough
    let mut ssh_cfg = SshConfig::new("example.com", "ubuntu");
    ssh_cfg
        .env_passthrough
        .insert("FOO".to_string(), "bar'baz".to_string());
    let ssh = SshBackend::new(ssh_cfg);
    let rendered =
        ssh.format_remote_command("ls -la", "/srv/app", &BTreeMap::new(), "__HERMES_CWD__:");
    assert!(rendered.contains("export FOO='bar'\\''baz';"));
    assert!(rendered.contains("cd '/srv/app' && ls -la"));
    assert!(rendered.contains("__HERMES_CWD__:"));
}

#[tokio::test]
async fn test_managed_modal_wiremock_lifecycle() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/sandboxes"))
        .and(header("authorization", "Bearer nous-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sandboxId": "sb_modal_1"
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/sandboxes/sb_modal_1/execs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "running",
            "execId": "ignored"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(r"^/v1/sandboxes/sb_modal_1/execs/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "completed",
            "output": "modal ok",
            "returncode": 0,
            "cwd": "/root/work"
        })))
        .mount(&server)
        .await;

    Mock::given(method("DELETE"))
        .and(path("/v1/sandboxes/sb_modal_1"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let backend = ModalBackend::new(ModalConfig {
        auth: ModalAuth::ManagedGateway {
            gateway_origin: server.uri(),
            nous_user_token: "nous-tok".to_string(),
        },
        image: "python:3.12".to_string(),
        cwd: "/root".to_string(),
        task_id: "t1".to_string(),
        persistent_filesystem: true,
    })
    .unwrap();

    let out = backend
        .execute(ExecRequest::new("echo modal ok"))
        .await
        .unwrap();
    assert_eq!(out.returncode, 0);
    assert_eq!(out.output, "modal ok");
    assert_eq!(backend.cwd(), "/root/work");
    backend.cleanup().await.unwrap();
}

#[tokio::test]
async fn test_daytona_and_vercel_sandbox_wiremock() {
    let server = MockServer::start().await;

    // Daytona mocks
    Mock::given(method("POST"))
        .and(path("/sandbox"))
        .and(wiremock::matchers::body_partial_json(json!({
            "resources": { "disk": DAYTONA_MAX_DISK_GIB }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "day_1" })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/toolbox/day_1/process/execute"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "daytona ok",
            "exitCode": 0
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/toolbox/day_1/files/download"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"file-bytes".to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sandbox/day_1/stop"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut day_cfg = DaytonaConfig::new("daytona-key", "ubuntu:24.04", "task1");
    day_cfg.api_url = server.uri();
    day_cfg.disk_gib = 50; // must be clamped to 10 GiB!
    let daytona = DaytonaBackend::new(day_cfg).unwrap();
    let d_out = daytona.execute(ExecRequest::new("uname")).await.unwrap();
    assert_eq!(d_out.output, "daytona ok");
    assert_eq!(daytona.fetch_file("/tmp/a").await.unwrap(), b"file-bytes");
    daytona.cleanup().await.unwrap();

    // Vercel Sandbox mocks (with transient 503 retry on create!)
    Mock::given(method("POST"))
        .and(path("/v1/sandboxes"))
        .respond_with(ResponseTemplate::new(503).set_body_string("transient"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sandboxes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sandbox": { "id": "vc_1" }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sandboxes/vc_1/cmd"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": "vercel ok",
            "exitCode": 0
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sandboxes/vc_1/stop"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut vc_cfg = VercelSandboxConfig::new("vc-tok", "prj_123");
    vc_cfg.api_url = server.uri();
    let vercel = VercelSandboxBackend::new(vc_cfg).unwrap();
    let v_out = vercel
        .execute(ExecRequest::new("python3 -V"))
        .await
        .unwrap();
    assert_eq!(v_out.output, "vercel ok");
    vercel.cleanup().await.unwrap();
}

struct MockDeviceTransport;

#[async_trait]
impl DeviceExecTransport for MockDeviceTransport {
    async fn exec_on_device(&self, _request: ExecRequest) -> SandboxResult<ExecOutput> {
        Ok(ExecOutput {
            output: "device ok".to_string(),
            returncode: 0,
            timed_out: false,
            interrupted: false,
            cwd: Some("/Users/demo/project".to_string()),
        })
    }

    async fn fetch_file_from_device(&self, _remote_path: &str) -> SandboxResult<Vec<u8>> {
        Ok(b"from-device".to_vec())
    }
}

#[tokio::test]
async fn test_device_backend() {
    let dev = DeviceBackend::new("macbook-1", "/Users/demo", Arc::new(MockDeviceTransport));
    assert_eq!(dev.backend_name(), "device");
    assert_eq!(dev.device_id(), "macbook-1");
    let out = dev.execute(ExecRequest::new("pwd")).await.unwrap();
    assert_eq!(out.output, "device ok");
    assert_eq!(dev.cwd(), "/Users/demo/project");
    assert_eq!(dev.fetch_file("a.txt").await.unwrap(), b"from-device");
}

#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration tests for Fase 15 — Win32 Job Object process-tree sandbox,
//! Cross-OS ServiceManager, and HeadlessTrayBackend.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use hermes_os::{
    HeadlessTrayBackend, ProcessSandboxGuard, SandboxLimits, ServiceManager, ServicePlatform,
    ServiceSpec, TrayAction, TrayController, TrayStatus, is_pid_alive,
};
use tempfile::TempDir;

#[cfg(windows)]
#[test]
fn test_win32_job_object_kills_parent_and_grandchild_atomically() {
    let dir = TempDir::new().expect("tempdir");
    let pid_file = dir.path().join("grandchild.pid");
    let pid_file_str = pid_file.to_string_lossy().replace('\'', "''");

    // Wait 400ms so the test attaches the Job Object before the grandchild is spawned,
    // guaranteeing the grandchild inherits the Job Object membership.
    let ps_script = format!(
        "Start-Sleep -Milliseconds 400; \
         $p = Start-Process powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden; \
         Set-Content -Path '{pid_file_str}' -Value $p.Id; \
         Start-Sleep -Seconds 60"
    );

    let mut parent = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn parent powershell");

    let parent_pid = parent.id();
    let guard = ProcessSandboxGuard::attach_pid(
        parent_pid,
        &SandboxLimits {
            kill_on_close: true,
            max_memory_mb: Some(1024),
            max_active_processes: Some(16),
        },
    )
    .expect("attach Win32 Job Object");

    // Wait up to 10s for grandchild PID file to appear.
    let deadline = Instant::now() + Duration::from_secs(10);
    let grandchild_pid: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(parsed) = raw.trim().parse::<u32>()
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for grandchild PID file"
        );
        std::thread::sleep(Duration::from_millis(100));
    };

    assert!(
        is_pid_alive(parent_pid),
        "parent PID {parent_pid} should be alive before drop"
    );
    assert!(
        is_pid_alive(grandchild_pid),
        "grandchild PID {grandchild_pid} should be alive before drop"
    );

    // Dropping the RAII guard triggers TerminateJobObject + CloseHandle (KILL_ON_JOB_CLOSE).
    drop(guard);
    let _ = parent.wait();

    // Poll up to 3s for OS kernel process cleanup.
    let kill_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < kill_deadline
        && (is_pid_alive(parent_pid) || is_pid_alive(grandchild_pid))
    {
        std::thread::sleep(Duration::from_millis(50));
    }

    assert!(
        !is_pid_alive(parent_pid),
        "parent PID {parent_pid} must be dead after Job Object drop"
    );
    assert!(
        !is_pid_alive(grandchild_pid),
        "grandchild PID {grandchild_pid} must be dead after Job Object drop"
    );
}

#[test]
fn test_cross_os_service_manager_descriptors_and_dry_run_lifecycle() {
    let dir = TempDir::new().expect("tempdir");
    let mut spec = ServiceSpec::default_gateway(
        PathBuf::from(r"C:\hermes\hermes.exe"),
        PathBuf::from(r"C:\Users\demo\.hermes"),
    );
    spec.env
        .insert("HERMES_PROFILE".to_string(), "default".to_string());

    let mgr = ServiceManager::new(spec).with_base_dir(dir.path());

    // 1. Windows Task Scheduler XML (user-level LeastPrivilege, OnLogon, zero UAC)
    let win_xml = mgr.render_descriptor(ServicePlatform::WindowsTaskScheduler);
    assert!(win_xml.content.contains("<LogonTrigger>"));
    assert!(
        win_xml
            .content
            .contains("<RunLevel>LeastPrivilege</RunLevel>")
    );
    assert!(win_xml.install_cmd[0].eq_ignore_ascii_case("schtasks"));

    // 2. Windows sc.exe
    let win_sc = mgr.render_descriptor(ServicePlatform::WindowsSc);
    assert!(win_sc.content.contains("sc.exe create hermes-gateway"));
    assert_eq!(win_sc.install_cmd[0], "sc.exe");

    // 3. Linux systemd --user
    let linux = mgr.render_descriptor(ServicePlatform::LinuxSystemdUser);
    assert!(linux.content.contains("[Unit]"));
    assert!(linux.content.contains("[Service]"));
    assert!(linux.content.contains("WantedBy=default.target"));
    assert!(linux.content.contains("HERMES_PROFILE=default"));

    // 4. macOS launchd plist
    let mac = mgr.render_descriptor(ServicePlatform::MacOsLaunchd);
    assert!(mac.content.contains("<plist version=\"1.0\">"));
    assert!(mac.content.contains("ai.nousresearch.hermes-gateway"));
    assert!(mac.content.contains("<key>KeepAlive</key>"));

    // 5. Dry-run install writes unit file safely without calling OS binaries; uninstall cleans up.
    let rep_install = mgr
        .install(ServicePlatform::WindowsTaskScheduler, true)
        .expect("dry-run install");
    assert!(rep_install.ok);
    assert!(rep_install.dry_run);
    assert!(rep_install.unit_path.exists());

    let rep_uninstall = mgr
        .uninstall(ServicePlatform::WindowsTaskScheduler, true)
        .expect("dry-run uninstall");
    assert!(rep_uninstall.ok);
    assert!(!rep_uninstall.unit_path.exists());
}

#[test]
fn test_tray_controller_state_transitions_and_actions() {
    let backend = HeadlessTrayBackend::new();
    let mut ctrl = TrayController::new(backend, "http://127.0.0.1:8642/dashboard").expect("init");
    assert_eq!(ctrl.state().status, TrayStatus::Stopped);
    assert!(!ctrl.state().menu[0].enabled); // OpenDashboard disabled when Stopped

    ctrl.backend().push_action(TrayAction::ToggleGateway);
    assert_eq!(
        ctrl.step().expect("step 1"),
        Some(TrayAction::ToggleGateway)
    );
    assert_eq!(ctrl.state().status, TrayStatus::Running);
    assert!(ctrl.state().menu[0].enabled); // OpenDashboard enabled when Running

    ctrl.update_status(TrayStatus::Paused, 3)
        .expect("update status");
    assert!(ctrl.state().tooltip.contains("Paused"));
    assert!(ctrl.state().tooltip.contains("3 active sessions"));

    ctrl.backend().push_action(TrayAction::Quit);
    assert_eq!(ctrl.step().expect("step quit"), Some(TrayAction::Quit));
    assert!(ctrl.should_quit());
    assert!(ctrl.backend().history().len() >= 3);
}

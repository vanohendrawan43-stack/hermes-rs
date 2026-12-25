//! Cross-OS Background Service Manager (`service.rs`, Fase 15).
//!
//! Generates and manages user-level / system background services for:
//! - **Windows**: Task Scheduler XML (`OnLogon`, `LeastPrivilege` — zero UAC/Admin) + `sc.exe`
//! - **Linux**: `systemd --user` unit (`hermes-gateway.service`)
//! - **macOS**: `launchd` LaunchAgent plist (`ai.nousresearch.hermes-gateway.plist`)

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::{OsError, OsResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServicePlatform {
    WindowsTaskScheduler,
    WindowsSc,
    LinuxSystemdUser,
    MacOsLaunchd,
}

impl ServicePlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::WindowsTaskScheduler
        } else if cfg!(target_os = "macos") {
            Self::MacOsLaunchd
        } else {
            Self::LinuxSystemdUser
        }
    }

    pub fn parse_str(s: &str) -> OsResult<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "windows" | "windows_task_scheduler" | "schtasks" | "task_scheduler" => {
                Ok(Self::WindowsTaskScheduler)
            }
            "windows_sc" | "sc" => Ok(Self::WindowsSc),
            "linux" | "systemd" | "linux_systemd_user" => Ok(Self::LinuxSystemdUser),
            "macos" | "darwin" | "launchd" | "macos_launchd" => Ok(Self::MacOsLaunchd),
            other => Err(OsError::Service(format!(
                "unknown service platform '{other}' (expected windows, sc, systemd, or launchd)"
            ))),
        }
    }
}

/// Configuration describing the Hermes background service to install/manage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceSpec {
    pub name: String,
    pub description: String,
    pub binary_path: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub env: BTreeMap<String, String>,
}

impl ServiceSpec {
    pub fn default_gateway(binary_path: PathBuf, working_dir: PathBuf) -> Self {
        Self {
            name: "hermes-gateway".to_string(),
            description: "Hermes Multi-Platform AI Gateway Daemon".to_string(),
            binary_path,
            args: vec!["gateway".to_string(), "run".to_string()],
            working_dir,
            env: BTreeMap::new(),
        }
    }
}

/// Rendered service descriptor and exact OS control commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceDescriptor {
    pub platform: ServicePlatform,
    pub unit_path: PathBuf,
    pub content: String,
    pub install_cmd: Vec<String>,
    pub uninstall_cmd: Vec<String>,
    pub start_cmd: Vec<String>,
    pub stop_cmd: Vec<String>,
    pub status_cmd: Vec<String>,
}

/// Result of a service lifecycle operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceActionReport {
    pub action: String,
    pub platform: ServicePlatform,
    pub dry_run: bool,
    pub unit_path: PathBuf,
    pub command: Vec<String>,
    pub ok: bool,
    pub output: String,
}

/// Cross-OS background service manager.
pub struct ServiceManager {
    spec: ServiceSpec,
    base_dir: Option<PathBuf>,
}

impl ServiceManager {
    pub fn new(spec: ServiceSpec) -> Self {
        Self {
            spec,
            base_dir: None,
        }
    }

    /// Override output directory (useful for isolated tests or custom packaging).
    pub fn with_base_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.base_dir = Some(dir.into());
        self
    }

    fn resolve_unit_path(&self, platform: ServicePlatform) -> PathBuf {
        if let Some(ref base) = self.base_dir {
            let filename = match platform {
                ServicePlatform::WindowsTaskScheduler => format!("{}.xml", self.spec.name),
                ServicePlatform::WindowsSc => format!("{}.sc.cmd", self.spec.name),
                ServicePlatform::LinuxSystemdUser => format!("{}.service", self.spec.name),
                ServicePlatform::MacOsLaunchd => {
                    format!("ai.nousresearch.{}.plist", self.spec.name)
                }
            };
            return base.join(filename);
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        match platform {
            ServicePlatform::WindowsTaskScheduler => home
                .join(".hermes")
                .join("service")
                .join(format!("{}.xml", self.spec.name)),
            ServicePlatform::WindowsSc => home
                .join(".hermes")
                .join("service")
                .join(format!("{}.sc.cmd", self.spec.name)),
            ServicePlatform::LinuxSystemdUser => home
                .join(".config")
                .join("systemd")
                .join("user")
                .join(format!("{}.service", self.spec.name)),
            ServicePlatform::MacOsLaunchd => home
                .join("Library")
                .join("LaunchAgents")
                .join(format!("ai.nousresearch.{}.plist", self.spec.name)),
        }
    }

    /// Render the service descriptor (XML / systemd unit / launchd plist / sc.exe script)
    /// and exact management commands without modifying the host OS.
    pub fn render_descriptor(&self, platform: ServicePlatform) -> ServiceDescriptor {
        let unit_path = self.resolve_unit_path(platform);
        let bin = self.spec.binary_path.to_string_lossy().to_string();
        let args_joined = self.spec.args.join(" ");
        let workdir = self.spec.working_dir.to_string_lossy().to_string();

        match platform {
            ServicePlatform::WindowsTaskScheduler => {
                let task_name = format!("Hermes\\{}", self.spec.name);
                let content = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
  <RegistrationInfo>\n\
    <Description>{desc}</Description>\n\
  </RegistrationInfo>\n\
  <Triggers>\n\
    <LogonTrigger>\n\
      <Enabled>true</Enabled>\n\
    </LogonTrigger>\n\
  </Triggers>\n\
  <Principals>\n\
    <Principal id=\"Author\">\n\
      <LogonType>InteractiveToken</LogonType>\n\
      <RunLevel>LeastPrivilege</RunLevel>\n\
    </Principal>\n\
  </Principals>\n\
  <Settings>\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n\
    <RestartOnFailure>\n\
      <Interval>PT1M</Interval>\n\
      <Count>999</Count>\n\
    </RestartOnFailure>\n\
  </Settings>\n\
  <Actions Context=\"Author\">\n\
    <Exec>\n\
      <Command>{bin}</Command>\n\
      <Arguments>{args}</Arguments>\n\
      <WorkingDirectory>{workdir}</WorkingDirectory>\n\
    </Exec>\n\
  </Actions>\n\
</Task>\n",
                    desc = xml_escape(&self.spec.description),
                    bin = xml_escape(&bin),
                    args = xml_escape(&args_joined),
                    workdir = xml_escape(&workdir),
                );
                let unit_str = unit_path.to_string_lossy().to_string();
                ServiceDescriptor {
                    platform,
                    unit_path,
                    content,
                    install_cmd: vec![
                        "schtasks".into(),
                        "/Create".into(),
                        "/TN".into(),
                        task_name.clone(),
                        "/XML".into(),
                        unit_str,
                        "/F".into(),
                    ],
                    uninstall_cmd: vec![
                        "schtasks".into(),
                        "/Delete".into(),
                        "/TN".into(),
                        task_name.clone(),
                        "/F".into(),
                    ],
                    start_cmd: vec![
                        "schtasks".into(),
                        "/Run".into(),
                        "/TN".into(),
                        task_name.clone(),
                    ],
                    stop_cmd: vec![
                        "schtasks".into(),
                        "/End".into(),
                        "/TN".into(),
                        task_name.clone(),
                    ],
                    status_cmd: vec![
                        "schtasks".into(),
                        "/Query".into(),
                        "/TN".into(),
                        task_name,
                        "/FO".into(),
                        "LIST".into(),
                    ],
                }
            }
            ServicePlatform::WindowsSc => {
                let bin_path_val = format!("\"{bin}\" {args_joined}").trim().to_string();
                let content = format!(
                    "@echo off\nsc.exe create {name} binPath= \"{bin_path_val}\" start= auto DisplayName= \"{desc}\"\n",
                    name = self.spec.name,
                    desc = self.spec.description,
                );
                ServiceDescriptor {
                    platform,
                    unit_path,
                    content,
                    install_cmd: vec![
                        "sc.exe".into(),
                        "create".into(),
                        self.spec.name.clone(),
                        format!("binPath= {bin_path_val}"),
                        "start= auto".into(),
                    ],
                    uninstall_cmd: vec!["sc.exe".into(), "delete".into(), self.spec.name.clone()],
                    start_cmd: vec!["sc.exe".into(), "start".into(), self.spec.name.clone()],
                    stop_cmd: vec!["sc.exe".into(), "stop".into(), self.spec.name.clone()],
                    status_cmd: vec!["sc.exe".into(), "query".into(), self.spec.name.clone()],
                }
            }
            ServicePlatform::LinuxSystemdUser => {
                let mut env_lines = String::new();
                for (k, v) in &self.spec.env {
                    env_lines.push_str(&format!("Environment=\"{k}={v}\"\n"));
                }
                let exec_start = if args_joined.is_empty() {
                    bin
                } else {
                    format!("{bin} {args_joined}")
                };
                let unit_name = format!("{}.service", self.spec.name);
                let content = format!(
                    "[Unit]\n\
Description={desc}\n\
After=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
WorkingDirectory={workdir}\n\
ExecStart={exec_start}\n\
{env_lines}Restart=on-failure\n\
RestartSec=5\n\
\n\
[Install]\n\
WantedBy=default.target\n",
                    desc = self.spec.description,
                );
                ServiceDescriptor {
                    platform,
                    unit_path,
                    content,
                    install_cmd: vec![
                        "systemctl".into(),
                        "--user".into(),
                        "enable".into(),
                        "--now".into(),
                        unit_name.clone(),
                    ],
                    uninstall_cmd: vec![
                        "systemctl".into(),
                        "--user".into(),
                        "disable".into(),
                        "--now".into(),
                        unit_name.clone(),
                    ],
                    start_cmd: vec![
                        "systemctl".into(),
                        "--user".into(),
                        "start".into(),
                        unit_name.clone(),
                    ],
                    stop_cmd: vec![
                        "systemctl".into(),
                        "--user".into(),
                        "stop".into(),
                        unit_name.clone(),
                    ],
                    status_cmd: vec![
                        "systemctl".into(),
                        "--user".into(),
                        "status".into(),
                        unit_name,
                    ],
                }
            }
            ServicePlatform::MacOsLaunchd => {
                let label = format!("ai.nousresearch.{}", self.spec.name);
                let mut prog_args = format!("    <string>{}</string>\n", xml_escape(&bin));
                for a in &self.spec.args {
                    prog_args.push_str(&format!("    <string>{}</string>\n", xml_escape(a)));
                }
                let env_block = if self.spec.env.is_empty() {
                    String::new()
                } else {
                    let mut b = String::from("  <key>EnvironmentVariables</key>\n  <dict>\n");
                    for (k, v) in &self.spec.env {
                        b.push_str(&format!(
                            "    <key>{}</key>\n    <string>{}</string>\n",
                            xml_escape(k),
                            xml_escape(v)
                        ));
                    }
                    b.push_str("  </dict>\n");
                    b
                };
                let content = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n\
  <string>{label}</string>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
{prog_args}  </array>\n\
  <key>WorkingDirectory</key>\n\
  <string>{workdir}</string>\n\
{env_block}  <key>RunAtLoad</key>\n\
  <true/>\n\
  <key>KeepAlive</key>\n\
  <true/>\n\
</dict>\n\
</plist>\n",
                    label = xml_escape(&label),
                    workdir = xml_escape(&workdir),
                );
                let unit_str = unit_path.to_string_lossy().to_string();
                ServiceDescriptor {
                    platform,
                    unit_path,
                    content,
                    install_cmd: vec![
                        "launchctl".into(),
                        "load".into(),
                        "-w".into(),
                        unit_str.clone(),
                    ],
                    uninstall_cmd: vec!["launchctl".into(), "unload".into(), "-w".into(), unit_str],
                    start_cmd: vec!["launchctl".into(), "start".into(), label.clone()],
                    stop_cmd: vec!["launchctl".into(), "stop".into(), label.clone()],
                    status_cmd: vec!["launchctl".into(), "list".into(), label],
                }
            }
        }
    }

    pub fn install(
        &self,
        platform: ServicePlatform,
        dry_run: bool,
    ) -> OsResult<ServiceActionReport> {
        let desc = self.render_descriptor(platform);
        write_descriptor(&desc.unit_path, &desc.content)?;
        run_action(
            "install",
            platform,
            &desc.unit_path,
            &desc.install_cmd,
            dry_run,
        )
    }

    pub fn uninstall(
        &self,
        platform: ServicePlatform,
        dry_run: bool,
    ) -> OsResult<ServiceActionReport> {
        let desc = self.render_descriptor(platform);
        let report = run_action(
            "uninstall",
            platform,
            &desc.unit_path,
            &desc.uninstall_cmd,
            dry_run,
        )?;
        if desc.unit_path.exists() {
            let _ = fs::remove_file(&desc.unit_path);
        }
        Ok(report)
    }

    pub fn start(&self, platform: ServicePlatform, dry_run: bool) -> OsResult<ServiceActionReport> {
        let desc = self.render_descriptor(platform);
        run_action("start", platform, &desc.unit_path, &desc.start_cmd, dry_run)
    }

    pub fn stop(&self, platform: ServicePlatform, dry_run: bool) -> OsResult<ServiceActionReport> {
        let desc = self.render_descriptor(platform);
        run_action("stop", platform, &desc.unit_path, &desc.stop_cmd, dry_run)
    }

    pub fn status(
        &self,
        platform: ServicePlatform,
        dry_run: bool,
    ) -> OsResult<ServiceActionReport> {
        let desc = self.render_descriptor(platform);
        run_action(
            "status",
            platform,
            &desc.unit_path,
            &desc.status_cmd,
            dry_run,
        )
    }
}

fn write_descriptor(path: &Path, content: &str) -> OsResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

fn run_action(
    action: &str,
    platform: ServicePlatform,
    unit_path: &Path,
    cmd: &[String],
    dry_run: bool,
) -> OsResult<ServiceActionReport> {
    if dry_run || cmd.is_empty() {
        return Ok(ServiceActionReport {
            action: action.to_string(),
            platform,
            dry_run: true,
            unit_path: unit_path.to_path_buf(),
            command: cmd.to_vec(),
            ok: true,
            output: format!("[dry-run] {}", cmd.join(" ")),
        });
    }
    let out = Command::new(&cmd[0]).args(&cmd[1..]).output()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    Ok(ServiceActionReport {
        action: action.to_string(),
        platform,
        dry_run: false,
        unit_path: unit_path.to_path_buf(),
        command: cmd.to_vec(),
        ok: out.status.success(),
        output: text.trim().to_string(),
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

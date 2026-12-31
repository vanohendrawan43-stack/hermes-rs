//! Entrypoint for `hermes-desktop` — 100% Pure Rust GPU Native Desktop App.

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
fn parse_cli_args() -> (Option<String>, Option<std::path::PathBuf>, Option<String>) {
    let mut profile = None;
    let mut workspace = None;
    let mut model = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" | "-p" => profile = args.next(),
            "--workspace" | "-w" => workspace = args.next().map(std::path::PathBuf::from),
            "--model" | "-m" => model = args.next(),
            _ => {}
        }
    }
    (profile, workspace, model)
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
fn main() -> eframe::Result {
    let (profile_override, workspace_override, model_override) = parse_cli_args();
    let root_paths = match hermes_types::paths::HermesPaths::resolve(None) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("failed to resolve Hermes paths: {err}");
            return Ok(());
        }
    };
    // Redirect all `log_stderr(...)` diagnostics to `$HERMES_HOME/logs/desktop.log` so errors
    // are never lost under Windows `#![windows_subsystem = "windows"]` (DESK-07).
    hermes_types::redaction::set_log_file_redirect(Some(
        root_paths.home().join("logs").join("desktop.log"),
    ));

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Hermes Workspace — Native Rust")
        .with_inner_size([1320.0, 840.0])
        .with_min_inner_size([960.0, 640.0]);
    if let Ok(dyn_img) = image::load_from_memory(include_bytes!("../assets/app-icon.png")) {
        let rgba = dyn_img.to_rgba8();
        let (width, height) = rgba.dimensions();
        let icon = egui::IconData {
            rgba: rgba.into_raw(),
            width,
            height,
        };
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Hermes Workspace — Native Rust",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(hermes_desktop::app::HermesDesktopApp::new(
                cc,
                root_paths,
                profile_override,
                workspace_override,
                model_override,
            )))
        }),
    )
}

#[cfg(not(any(target_os = "windows", target_os = "macos", feature = "linux-gui")))]
fn main() {
    eprintln!(
        "hermes-desktop was built without GUI support for this headless Linux target.\n\
         Rebuild with `--features linux-gui` on a Linux desktop environment, or use `hermes --tui` / `hermes gateway run`."
    );
}

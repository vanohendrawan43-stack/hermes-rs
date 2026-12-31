//! Clipboard image/file paste (`Ctrl+V`) and dropped-bytes attachment helpers.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use hermes_types::redaction::log_stderr;
use image::{ImageFormat, RgbaImage};
use uuid::Uuid;

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod win32_keys {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }

    pub fn is_key_down(vkey: i32) -> bool {
        // SAFETY: `GetAsyncKeyState` is a pure read-only Win32 query taking a virtual-key code.
        unsafe { GetAsyncKeyState(vkey) < 0 }
    }
}

/// Returns `true` while the physical Ctrl key (`VK_CONTROL = 0x11`) is held on Windows.
pub fn is_ctrl_down_windows() -> bool {
    #[cfg(target_os = "windows")]
    {
        win32_keys::is_key_down(0x11)
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Returns `true` while both Ctrl (`0x11`) and `V` (`0x56`) are physically held on Windows.
pub fn is_ctrl_v_down_windows() -> bool {
    #[cfg(target_os = "windows")]
    {
        win32_keys::is_key_down(0x11) && win32_keys::is_key_down(0x56)
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Result of attempting to paste an image or copied file list from the OS clipboard.
#[derive(Debug, Clone)]
pub enum ClipboardPasteResult {
    None,
    Image {
        path: PathBuf,
        width: u32,
        height: u32,
    },
    Files(Vec<PathBuf>),
}

/// Encodes raw RGBA pixels as a PNG file inside `dir` and returns the saved file path.
pub fn save_rgba_as_png_attachment(
    dir: &Path,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
) -> Result<PathBuf, String> {
    if width == 0 || height == 0 {
        return Err("clipboard image has zero dimensions".to_string());
    }
    let img = RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| "clipboard image RGBA buffer length mismatch".to_string())?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create tmp_attachments directory: {e}"))?;
    let ts = Utc::now().format("%Y%m%d_%H%M%S");
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    let path = dir.join(format!("clipboard_{ts}_{short_id}.png"));
    img.save_with_format(&path, ImageFormat::Png)
        .map_err(|e| format!("failed to save clipboard PNG: {e}"))?;
    Ok(path)
}

/// Reads an image (screenshot / Copy Image) OR copied file list (`CF_HDROP` from Explorer)
/// from the OS clipboard with 4× retry on transient `ClipboardOccupied` locks.
pub fn paste_clipboard_attachment(dir: &Path) -> Result<ClipboardPasteResult, String> {
    const MAX_ATTEMPTS: usize = 4;
    const RETRY_DELAY: Duration = Duration::from_millis(25);

    for attempt in 0..MAX_ATTEMPTS {
        let mut clipboard = match arboard::Clipboard::new() {
            Ok(cb) => cb,
            Err(arboard::Error::ClipboardOccupied) if attempt + 1 < MAX_ATTEMPTS => {
                std::thread::sleep(RETRY_DELAY);
                continue;
            }
            Err(err) => {
                log_stderr(
                    "WARN",
                    "clipboard",
                    &format!("failed to open OS clipboard: {err}"),
                );
                return Ok(ClipboardPasteResult::None);
            }
        };

        // 1. Try bitmap/screenshot image first (Win+Shift+S / Snipping Tool / browser Copy Image).
        match clipboard.get_image() {
            Ok(img_data) => {
                let width =
                    u32::try_from(img_data.width).map_err(|_| "clipboard image width overflow")?;
                let height = u32::try_from(img_data.height)
                    .map_err(|_| "clipboard image height overflow")?;
                let path =
                    save_rgba_as_png_attachment(dir, width, height, img_data.bytes.into_owned())?;
                return Ok(ClipboardPasteResult::Image {
                    path,
                    width,
                    height,
                });
            }
            Err(arboard::Error::ClipboardOccupied) if attempt + 1 < MAX_ATTEMPTS => {
                std::thread::sleep(RETRY_DELAY);
                continue;
            }
            Err(arboard::Error::ContentNotAvailable) => {}
            Err(err) => {
                log_stderr(
                    "WARN",
                    "clipboard",
                    &format!("clipboard.get_image() failed: {err}"),
                );
            }
        }

        // 2. Try copied files (`CF_HDROP`, e.g. Ctrl+C on an image/file in Windows Explorer).
        match clipboard.get().file_list() {
            Ok(paths) if !paths.is_empty() => {
                let existing: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
                if !existing.is_empty() {
                    return Ok(ClipboardPasteResult::Files(existing));
                }
            }
            Err(arboard::Error::ClipboardOccupied) if attempt + 1 < MAX_ATTEMPTS => {
                std::thread::sleep(RETRY_DELAY);
                continue;
            }
            Err(arboard::Error::ContentNotAvailable) | Ok(_) => {}
            Err(err) => {
                log_stderr(
                    "WARN",
                    "clipboard",
                    &format!("clipboard.get().file_list() failed: {err}"),
                );
            }
        }

        return Ok(ClipboardPasteResult::None);
    }

    Ok(ClipboardPasteResult::None)
}

/// Saves raw dropped bytes (e.g. an image dragged directly from a browser tab) into `dir`.
pub fn save_dropped_bytes_attachment(
    dir: &Path,
    raw_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create tmp_attachments directory: {e}"))?;
    let safe_name: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_name = if safe_name.trim_matches('_').is_empty() {
        "dropped_file.bin".to_string()
    } else {
        safe_name
    };
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    let path = dir.join(format!("drop_{short_id}_{final_name}"));
    std::fs::write(&path, bytes).map_err(|e| format!("failed to write dropped file: {e}"))?;
    Ok(path)
}

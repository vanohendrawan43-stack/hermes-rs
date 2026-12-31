//! Clipboard image paste (`Ctrl+V`) and dropped-bytes attachment helpers.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use std::path::{Path, PathBuf};

use chrono::Utc;
use image::{ImageFormat, RgbaImage};
use uuid::Uuid;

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

/// Reads an image from the OS clipboard (`Win+Shift+S` / Copy Image) and saves it as a PNG
/// inside `dir`. Returns `Ok(None)` when the clipboard contains text or no image so normal
/// text pasting into `TextEdit` continues uninterrupted.
pub fn paste_clipboard_image_to_file(dir: &Path) -> Result<Option<(PathBuf, u32, u32)>, String> {
    let mut clipboard = match arboard::Clipboard::new() {
        Ok(cb) => cb,
        Err(_) => return Ok(None),
    };
    let img_data = match clipboard.get_image() {
        Ok(data) => data,
        Err(arboard::Error::ContentNotAvailable) => return Ok(None),
        Err(_) => return Ok(None),
    };
    let width = u32::try_from(img_data.width).map_err(|_| "clipboard image width overflow")?;
    let height = u32::try_from(img_data.height).map_err(|_| "clipboard image height overflow")?;
    let path = save_rgba_as_png_attachment(dir, width, height, img_data.bytes.into_owned())?;
    Ok(Some((path, width, height)))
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

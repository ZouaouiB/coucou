// T24 fork — reads the user's Windows 11 desktop wallpaper so the island notch
// can render an authentic wallpaper-sampled Mica backdrop (like the Windows 11
// taskbar) without screen capture, extra crates, or Acrylic resize lag.
//
// Returns `None` when the wallpaper signature matches `prev_sig` (so polling is
// a single metadata stat) or on non-Windows platforms.

use serde::Serialize;

#[cfg(any(windows, test))]
const MAX_WALLPAPER_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicaWallpaper {
    pub signature: String,
    pub data_url: String,
}

#[cfg(any(windows, test))]
pub fn detect_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(any(windows, test))]
pub fn signature_key(path: &str, len: u64, mtime_secs: u64) -> String {
    format!("{path}|{len}|{mtime_secs}")
}

#[tauri::command]
pub fn t24_mica_wallpaper(prev_sig: Option<String>) -> Option<MicaWallpaper> {
    #[cfg(windows)]
    {
        return native::read_wallpaper(prev_sig.as_deref());
    }
    #[cfg(not(windows))]
    {
        let _ = prev_sig;
        None
    }
}

#[cfg(windows)]
mod native {
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    use ::windows::core::w;
    use ::windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    use super::{detect_mime, signature_key, MicaWallpaper, MAX_WALLPAPER_BYTES};

    fn registry_wallpaper_path() -> Option<PathBuf> {
        let mut needed: u32 = 0;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Control Panel\\Desktop"),
                w!("WallPaper"),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut needed),
            )
        };
        if status.is_err() || needed < 2 {
            return None;
        }
        let mut buf = vec![0u16; (needed as usize).div_ceil(2)];
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Control Panel\\Desktop"),
                w!("WallPaper"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut needed),
            )
        };
        if status.is_err() {
            return None;
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        let raw = String::from_utf16_lossy(&buf[..len]);
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    fn wallpaper_path() -> Option<PathBuf> {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let transcoded = PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Themes")
                .join("TranscodedWallpaper");
            if transcoded.is_file() {
                return Some(transcoded);
            }
        }
        registry_wallpaper_path().filter(|p| p.is_file())
    }

    pub fn read_wallpaper(prev_sig: Option<&str>) -> Option<MicaWallpaper> {
        let path = wallpaper_path()?;
        let meta = std::fs::metadata(&path).ok()?;
        let len = meta.len();
        if len == 0 || len > MAX_WALLPAPER_BYTES {
            return None;
        }
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let sig = signature_key(&path.to_string_lossy(), len, mtime_secs);
        if prev_sig == Some(sig.as_str()) {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_WALLPAPER_BYTES {
            return None;
        }
        let mime = detect_mime(&bytes)?;
        let encoded = crate::claude::base64_for(&bytes);
        Some(MicaWallpaper {
            signature: sig,
            data_url: format!("data:{mime};base64,{encoded}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_supported_wallpaper_formats() {
        assert_eq!(detect_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(
            detect_mime(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]),
            Some("image/png")
        );
        assert_eq!(detect_mime(b"BM\x00\x00"), Some("image/bmp"));
        assert_eq!(detect_mime(b"RIFF\x00\x00\x00\x00WEBP"), Some("image/webp"));
        assert_eq!(detect_mime(b"not an image"), None);
    }

    #[test]
    fn signature_captures_path_size_and_mtime() {
        assert_eq!(
            signature_key("C:\\wp.jpg", 421392, 1700000000),
            "C:\\wp.jpg|421392|1700000000"
        );
    }
}

//! 版本检查与一键自动更新（WinHTTP + gh-proxy.org 回退）

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

pub const REPO_URL: &str = "https://github.com/HaujetZhao/IME-Indicator";
pub const RELEASES_URL: &str = "https://github.com/HaujetZhao/IME-Indicator/releases";
const LATEST_API_URL: &str =
    "https://api.github.com/repos/HaujetZhao/IME-Indicator/releases/latest";
const GH_PROXY_PREFIX: &str = "https://gh-proxy.org/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        download_url: String,
    },
    Downloading,
    ReadyToRestart,
    Error(String),
}

/// 启动时静默清理上次更新留下的 `.old*` 备份
pub fn cleanup_old_exe() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let prefix = format!("{name}.old");
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Some(fname) = entry.file_name().to_str() {
                if fname.starts_with(&prefix) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
}

fn available_old_exe_path(exe: &std::path::Path) -> PathBuf {
    let mut base = exe.as_os_str().to_os_string();
    base.push(".old");
    let primary = PathBuf::from(&base);
    if !primary.exists() || fs::remove_file(&primary).is_ok() {
        return primary;
    }
    // 前一个 .old 仍被未退出进程占用时，改用唯一后缀避开冲突
    let mut n = 1u32;
    loop {
        let mut p = base.clone();
        p.push(format!(".{n}"));
        let candidate = PathBuf::from(p);
        if !candidate.exists() || fs::remove_file(&candidate).is_ok() {
            return candidate;
        }
        n += 1;
    }
}

fn new_exe_path(exe: &std::path::Path) -> PathBuf {
    let mut p = exe.as_os_str().to_os_string();
    p.push(".new");
    PathBuf::from(p)
}

/// 异步检查最新版本（直连失败自动回退 gh-proxy.org）
pub fn check_for_updates(state: Arc<Mutex<UpdateStatus>>, on_done: Box<dyn Fn() + Send>) {
    *state.lock().unwrap() = UpdateStatus::Checking;
    thread::spawn(move || {
        let result = fetch_latest_release();
        let next = match result {
            Ok((tag, url)) => {
                if is_newer_version(&tag, env!("CARGO_PKG_VERSION")) {
                    UpdateStatus::Available {
                        version: tag,
                        download_url: url,
                    }
                } else {
                    UpdateStatus::UpToDate
                }
            }
            Err(e) => UpdateStatus::Error(e),
        };
        *state.lock().unwrap() = next;
        on_done();
    });
}

/// 异步下载并替换当前 exe（直连失败自动回退 gh-proxy.org）
pub fn download_and_install(
    download_url: String,
    state: Arc<Mutex<UpdateStatus>>,
    on_done: Box<dyn Fn() + Send>,
) {
    *state.lock().unwrap() = UpdateStatus::Downloading;
    thread::spawn(move || {
        let next = match install_update(&download_url) {
            Ok(()) => UpdateStatus::ReadyToRestart,
            Err(e) => UpdateStatus::Error(e),
        };
        *state.lock().unwrap() = next;
        on_done();
    });
}

fn fetch_latest_release() -> Result<(String, String), String> {
    let bytes = http_get_with_proxy_fallback(LATEST_API_URL)?;
    let body = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let tag = extract_json_string(&body, "tag_name")
        .ok_or_else(|| "missing tag_name in release response".to_string())?;
    let url = extract_exe_download_url(&body)
        .ok_or_else(|| "no .exe asset found in release".to_string())?;
    Ok((tag, url))
}

fn install_update(download_url: &str) -> Result<(), String> {
    let bytes = http_get_with_proxy_fallback(download_url)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new_path = new_exe_path(&exe);
    let old_path = available_old_exe_path(&exe);

    fs::write(&new_path, &bytes).map_err(|e| e.to_string())?;
    fs::rename(&exe, &old_path).map_err(|e| e.to_string())?;
    if let Err(e) = fs::rename(&new_path, &exe) {
        let _ = fs::rename(&old_path, &exe);
        return Err(e.to_string());
    }
    Ok(())
}

fn http_get_with_proxy_fallback(url: &str) -> Result<Vec<u8>, String> {
    match http_get_bytes(url) {
        Ok(bytes) => Ok(bytes),
        Err(direct_err) => {
            let proxied = format!("{GH_PROXY_PREFIX}{url}");
            http_get_bytes(&proxied).map_err(|proxy_err| {
                format!("direct: {direct_err}; proxy: {proxy_err}")
            })
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn http_get_bytes(url: &str) -> Result<Vec<u8>, String> {
    let url_w = to_wide(url);
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: windows::core::PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: windows::core::PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };

    unsafe {
        WinHttpCrackUrl(&url_w[..url_w.len() - 1], 0, &mut comps)
            .map_err(|e| format!("WinHttpCrackUrl: {e}"))?;

        let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
        let path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
        let is_https = comps.nScheme == WINHTTP_INTERNET_SCHEME(2);

        let ua_w = to_wide("IME-Indicator-Updater");
        let session = WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen failed".into());
        }

        let _ = WinHttpSetTimeouts(session, 5000, 5000, 5000, 15000);

        let host_w = to_wide(&host);
        let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), comps.nPort, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpConnect failed".into());
        }

        let method_w = to_wide("GET");
        let path_w = to_wide(if path.is_empty() { "/" } else { &path });
        let flags = if is_https {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req = WinHttpOpenRequest(
            conn,
            PCWSTR(method_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpOpenRequest failed".into());
        }

        let send_ok = WinHttpSendRequest(req, None, None, 0, 0, 0);
        if send_ok.is_err() || WinHttpReceiveResponse(req, std::ptr::null_mut()).is_err() {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttp request failed".into());
        }

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_err()
            || !(200..300).contains(&status_code)
        {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(format!("HTTP {status_code}"));
        }

        let mut out = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req, &mut avail).is_err() || avail == 0 {
                break;
            }
            let mut chunk = vec![0u8; avail as usize];
            let mut read: u32 = 0;
            if WinHttpReadData(req, chunk.as_mut_ptr().cast(), avail, &mut read).is_err()
                || read == 0
            {
                break;
            }
            out.extend_from_slice(&chunk[..read as usize]);
        }

        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);
        Ok(out)
    }
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\"");
    let idx = json.find(&pattern)?;
    let rest = &json[idx + pattern.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let stripped = after_colon.strip_prefix('"')?;
    let end = stripped.find('"')?;
    Some(stripped[..end].to_string())
}

fn extract_exe_download_url(json: &str) -> Option<String> {
    let mut rest = json;
    let key = "\"browser_download_url\"";
    while let Some(idx) = rest.find(key) {
        let after = &rest[idx + key.len()..];
        if let Some(colon) = after.find(':') {
            let after_colon = after[colon + 1..].trim_start();
            if let Some(stripped) = after_colon.strip_prefix('"') {
                if let Some(end) = stripped.find('"') {
                    let url = &stripped[..end];
                    if url.ends_with(".exe") {
                        return Some(url.to_string());
                    }
                }
            }
        }
        rest = &rest[idx + key.len()..];
    }
    None
}

fn parse_version(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches('v');
    let mut parts = clean.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn is_newer_version(remote: &str, local: &str) -> bool {
    parse_version(remote) > parse_version(local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_compare() {
        assert!(is_newer_version("v0.16.0", "0.15.0"));
        assert!(is_newer_version("v1.0.0", "0.15.0"));
        assert!(!is_newer_version("v0.15.0", "0.15.0"));
        assert!(!is_newer_version("v0.14.9", "0.15.0"));
    }

    #[test]
    fn test_extract_release_fields() {
        let sample = r#"{"tag_name": "v0.16.0", "assets": [{"browser_download_url": "https://example.com/a.zip"}, {"browser_download_url": "https://example.com/IME-Indicator.exe"}]}"#;
        assert_eq!(extract_json_string(sample, "tag_name").as_deref(), Some("v0.16.0"));
        assert_eq!(
            extract_exe_download_url(sample).as_deref(),
            Some("https://example.com/IME-Indicator.exe")
        );
    }
}

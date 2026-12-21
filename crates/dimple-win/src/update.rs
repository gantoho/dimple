//! Client self-update over the GitHub Releases channel (ADR-0024).
//!
//! The only place in the product that touches the network: WinHTTP requests
//! to `api.github.com` (release metadata) and the release asset CDN. GitHub
//! asset downloads redirect from `github.com` to a CDN host and WinHTTP does
//! not reliably follow cross-host redirects, so redirect hops are followed
//! explicitly here. The replacement itself is delegated to an inline
//! PowerShell updater that waits for this process to exit, verifies the
//! SHA256 of the downloaded zip, swaps the exe at the running image's path
//! and restarts the app.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::error::{WinError, WinResultExt};

const API_LATEST: &str = "https://api.github.com/repos/gantoho/dimple/releases/latest";
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Deserialize)]
struct ReleaseDto {
    tag_name: String,
    prerelease: bool,
    assets: Vec<AssetDto>,
}

#[derive(Debug, Deserialize)]
struct AssetDto {
    name: String,
    browser_download_url: String,
}

/// A published release and the two assets the updater needs.
#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub version: String,
    pub zip_url: String,
    pub sha256_url: String,
}

/// Current application version (without the leading `v`).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Path of the running `dimple.exe`; the updater replaces exactly this copy.
pub fn current_exe_path() -> Result<std::path::PathBuf, WinError> {
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    // SAFETY: The buffer is valid for the call; the path is read back only up
    // to the returned length.
    unsafe {
        let mut buffer = vec![0u16; 32_768];
        let length = GetModuleFileNameW(None, &mut buffer);
        if length == 0 {
            return Err(WinError::last_os_error("GetModuleFileNameW"));
        }
        buffer.truncate(length as usize);
        Ok(std::path::PathBuf::from(String::from_utf16_lossy(&buffer)))
    }
}

/// Compares `vX.Y.Z`-style versions segment by segment.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |text: &str| -> Vec<u64> {
        text.trim_start_matches('v')
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parse(candidate), parse(current));
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    false
}

/// Checks GitHub for the newest published release and returns it when it is
/// newer than `current` (`Ok(None)` when already up to date or no release is
/// published yet).
pub fn check_for_update(current: &str) -> Result<Option<ReleaseInfo>, WinError> {
    let (status, body) = get(API_LATEST)?;
    if status == 404 {
        // No release has been published yet.
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(WinError::update(format!("检查失败：HTTP {status}")));
    }
    let release: ReleaseDto = serde_json::from_slice(&body)
        .map_err(|error| WinError::update(format!("无法解析发布信息：{error}")))?;
    if release.prerelease {
        return Ok(None);
    }
    let version = release.tag_name.trim_start_matches('v').to_owned();
    if !is_newer(&version, current) {
        return Ok(None);
    }
    let zip = release
        .assets
        .iter()
        .find(|asset| asset.name.starts_with("dimple-") && asset.name.ends_with("-windows-x64.zip"))
        .ok_or_else(|| WinError::update("发布中没有 windows-x64 资产"))?;
    let sha = release
        .assets
        .iter()
        .find(|asset| asset.name.ends_with(".zip.sha256"))
        .ok_or_else(|| WinError::update("发布中没有 SHA256 校验文件"))?;
    Ok(Some(ReleaseInfo {
        version,
        zip_url: zip.browser_download_url.clone(),
        sha256_url: sha.browser_download_url.clone(),
    }))
}

/// Downloads `url` into `dest` (overwrites). Retries once on transport or
/// server errors; GitHub asset delivery goes through a CDN and transient
/// 5xx responses are common enough to retry (interaction spec 3.8: failures
/// stay visible and never touch the existing installation).
pub fn download(url: &str, dest: &Path) -> Result<(), WinError> {
    let mut last = Err(WinError::update("下载失败"));
    for attempt in 0..2 {
        match get(url) {
            Ok((status, body)) if (200..300).contains(&status) => {
                let mut file = File::create(dest).map_err(|error| {
                    WinError::update(format!("无法写入 {}：{error}", dest.display()))
                })?;
                file.write_all(&body)
                    .map_err(|error| WinError::update(format!("写入失败：{error}")))?;
                return Ok(());
            }
            Ok((status, _)) => {
                last = Err(WinError::update(format!(
                    "下载失败：HTTP {status}（{}）",
                    host_of(url)
                )));
            }
            Err(error) => {
                last = Err(error);
            }
        }
        if attempt == 0 {
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
    }
    last
}

fn host_of(url: &str) -> &str {
    url.strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("unknown")
}

/// Spawns the detached updater: waits for `pid` to exit, verifies the zip
/// against the `.sha256` sidecar, replaces the exe at `exe_path` and restarts
/// it. Failures keep the existing installation untouched.
pub fn spawn_updater(
    pid: u32,
    zip_path: &Path,
    sha256_file: &Path,
    exe_path: &Path,
) -> Result<(), WinError> {
    // One inline command; no script files are written to disk.
    let command = format!(
        "-NoProfile -ExecutionPolicy Bypass -Command \"\
$ErrorActionPreference = 'Stop'; try {{ \
while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 200 }}; \
$zip = '{zip}'; $sha = (Get-Content '{sha}').Split(' ')[0].Trim(); \
if ((Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant() -ne $sha) {{ exit 2 }}; \
$tmp = Join-Path $env:TEMP ('dimple-update-' + [guid]::NewGuid().ToString('N')); \
Expand-Archive -Path $zip -DestinationPath $tmp -Force; \
Move-Item (Join-Path $tmp 'dimple.exe') '{exe}' -Force; \
Remove-Item $tmp -Recurse -Force; \
Start-Process '{exe}' }} catch {{ exit 3 }}\"",
        pid = pid,
        zip = native_path(zip_path),
        sha = native_path(sha256_file),
        exe = native_path(exe_path),
    );
    let mut cmdline: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    // Resolve Windows PowerShell by its fixed system location; CreateProcess
    // does not reliably locate a bare `powershell.exe` through PATH.
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let shell = format!("{system_root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let shell_wide: Vec<u16> = shell.encode_utf16().chain(std::iter::once(0)).collect();
    let startup = STARTUPINFOW::default();
    // SAFETY: The command line and application path live in NUL-terminated
    // buffers owned here for the duration of the call; the updater runs
    // detached and does not reference this process's memory.
    unsafe {
        let mut info = PROCESS_INFORMATION::default();
        let created = CreateProcessW(
            PCWSTR(shell_wide.as_ptr()),
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            None,
            &startup,
            &mut info,
        );
        if created.is_err() {
            // Fall back to letting CreateProcess search by command line.
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(cmdline.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                None,
                &startup,
                &mut info,
            )
            .context("CreateProcessW(updater)")?;
        }
        let _ = CloseHandle(info.hProcess);
        let _ = CloseHandle(info.hThread);
    }
    Ok(())
}

fn native_path(path: &Path) -> String {
    path.display().to_string().replace('\'', "''")
}

/// WinHTTP GET over HTTPS following redirect hops explicitly; returns the
/// HTTP status and body of the final hop.
fn get(url: &str) -> Result<(u16, Vec<u8>), WinError> {
    let mut current = url.to_owned();
    for _hop in 0..MAX_REDIRECTS {
        let (status, location, body) = request(&current)?;
        if (300..400).contains(&status) {
            if let Some(location) = location {
                current = resolve_location(&current, &location);
                continue;
            }
            return Err(WinError::update(format!(
                "下载被重定向但缺少目标地址（HTTP {status}）"
            )));
        }
        return Ok((status, body));
    }
    Err(WinError::update("下载重定向次数过多"))
}

/// Resolves a `Location` header value against the request URL.
fn resolve_location(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.to_owned();
    }
    let Some(origin_end) = base.find("://").map(|index| index + 3) else {
        return location.to_owned();
    };
    if location.starts_with('/') {
        match base[origin_end..].find('/') {
            Some(path_start) => format!("{}{}", &base[..origin_end + path_start], location),
            None => format!("{base}{location}"),
        }
    } else {
        match base.rfind('/') {
            Some(last) => format!("{}{}", &base[..last + 1], location),
            None => format!("{base}/{location}"),
        }
    }
}

/// One request/response round; returns the status, the `Location` header when
/// present, and the body.
fn request(url: &str) -> Result<(u16, Option<String>, Vec<u8>), WinError> {
    // SAFETY: WinHTTP handles are closed on every path; the read buffer is
    // sized before each call and only initialized bytes are kept.
    unsafe {
        let session = WinHttpOpen(
            w!("Dimple/1.0 (+https://github.com/gantoho/dimple)"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(WinError::last_os_error("WinHttpOpen"));
        }
        // Generous but finite timeouts so a stalled link fails with a clear
        // error instead of hanging the download forever.
        let _ = WinHttpSetTimeouts(session, 30_000, 30_000, 30_000, 120_000);
        let result = (|| {
            let (host, path) = split_url(url)?;
            let connect = WinHttpConnect(session, PCWSTR(host.as_ptr()), 443, 0);
            if connect.is_null() {
                return Err(WinError::last_os_error("WinHttpConnect"));
            }
            let request = WinHttpOpenRequest(
                connect,
                w!("GET"),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            if request.is_null() {
                return Err(WinError::last_os_error("WinHttpOpenRequest"));
            }
            let request_result = (|| {
                WinHttpSendRequest(request, None, None, 0, 0, 0).context("WinHttpSendRequest")?;
                WinHttpReceiveResponse(request, std::ptr::null_mut())
                    .context("WinHttpReceiveResponse")?;
                let status = http_status(request)?;
                let location = redirect_location(request);
                let mut body = Vec::new();
                loop {
                    let mut available = 0u32;
                    WinHttpQueryDataAvailable(request, &mut available)
                        .context("WinHttpQueryDataAvailable")?;
                    if available == 0 {
                        break;
                    }
                    let start = body.len();
                    body.resize(start + available as usize, 0);
                    let mut read = 0u32;
                    WinHttpReadData(
                        request,
                        body[start..].as_mut_ptr() as *mut _,
                        available,
                        &mut read,
                    )
                    .context("WinHttpReadData")?;
                    body.truncate(start + read as usize);
                }
                Ok((status, location, body))
            })();
            let _ = WinHttpCloseHandle(request);
            request_result
        })();
        let _ = WinHttpCloseHandle(session);
        result
    }
}

/// Reads the HTTP status code of a completed response.
fn http_status(request: *mut core::ffi::c_void) -> Result<u16, WinError> {
    // SAFETY: The buffer receives the numeric status code through the API's
    // in/out length parameter.
    unsafe {
        let mut status: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut index = 0u32;
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut core::ffi::c_void),
            &mut size,
            &mut index,
        )
        .context("WinHttpQueryHeaders")?;
        Ok(status as u16)
    }
}

/// Reads the `Location` header of a redirect response. The first call learns
/// the required size; the second fills the value.
fn redirect_location(request: *mut core::ffi::c_void) -> Option<String> {
    // SAFETY: The API reports the required size; the buffer is allocated to
    // that size before the second call.
    unsafe {
        let mut size = 0u32;
        let mut index = 0u32;
        if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            None,
            &mut size,
            &mut index,
        )
        .is_err()
            || size == 0
        {
            return None;
        }
        let mut buffer = vec![0u16; (size as usize / 2).max(1)];
        let mut index = 0u32;
        if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            &mut size,
            &mut index,
        )
        .is_err()
        {
            return None;
        }
        let length = buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..length]))
    }
}

/// Splits `https://host/path` into a NUL-terminated host and path.
fn split_url(url: &str) -> Result<(Vec<u16>, Vec<u16>), WinError> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| WinError::update(format!("不支持的更新地址：{url}")))?;
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    let host: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
    let path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    Ok((host, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_numeric_versions_segment_by_segment() {
        assert!(is_newer("0.1.4", "0.1.3"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(is_newer("0.2", "0.1.9"));
        assert!(!is_newer("0.1.3", "0.1.3"));
        assert!(!is_newer("0.1.2", "0.1.3"));
    }

    #[test]
    fn resolves_absolute_and_relative_redirects() {
        let base = "https://github.com/gantoho/dimple/releases/download/v0.1.3/a.zip";
        assert_eq!(
            resolve_location(base, "https://objects.githubusercontent.com/x"),
            "https://objects.githubusercontent.com/x"
        );
        assert_eq!(
            resolve_location(base, "/asset.zip"),
            "https://github.com/asset.zip"
        );
        assert_eq!(
            resolve_location(base, "sibling.zip"),
            "https://github.com/gantoho/dimple/releases/download/v0.1.3/sibling.zip"
        );
    }
}

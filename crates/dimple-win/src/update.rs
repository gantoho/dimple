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

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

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
/// Failure receipt written by the detached updater when hashing, extraction,
/// replacement or restart fails. Read and removed on the next launch so the
/// user sees why the previous update did not complete.
pub const UPDATE_RESULT_FILE: &str = "update-result.txt";

/// Path of the updater failure receipt inside the update cache directory.
pub fn update_result_path(directory: &Path) -> PathBuf {
    directory.join(UPDATE_RESULT_FILE)
}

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
    parse_release(&body, current)
}

/// Parses a release payload and selects the assets for a newer stable release.
fn parse_release(body: &[u8], current: &str) -> Result<Option<ReleaseInfo>, WinError> {
    let release: ReleaseDto = serde_json::from_slice(body)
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
/// it. Failures keep the existing installation untouched and leave a receipt
/// in the update cache so the next launch can explain what went wrong.
pub fn spawn_updater(
    pid: u32,
    zip_path: &Path,
    sha256_file: &Path,
    exe_path: &Path,
) -> Result<(), WinError> {
    let result_directory = zip_path
        .parent()
        .ok_or_else(|| WinError::invalid("update archive path"))?;
    let result_path = update_result_path(result_directory);
    // Drop any stale receipt from an earlier attempt before handing off.
    let _ = fs::remove_file(&result_path);
    let command = build_updater_command(pid, zip_path, sha256_file, exe_path, &result_path);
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

/// Inline PowerShell updater. Every failure path writes a short receipt and
/// exits non-zero so the next launch can report the reason; only a full
/// replacement reaches `Start-Process`.
fn build_updater_command(
    pid: u32,
    zip_path: &Path,
    sha256_file: &Path,
    exe_path: &Path,
    result_path: &Path,
) -> String {
    format!(
        "-NoProfile -ExecutionPolicy Bypass -Command \"\
$ErrorActionPreference = 'Stop'; try {{ \
while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 200 }}; \
$result = '{result}'; $zip = '{zip}'; $sha = (Get-Content '{sha}').Split(' ')[0].Trim(); \
if ((Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant() -ne $sha) {{ \
Set-Content -LiteralPath $result -Value 'sha256-mismatch' -Encoding UTF8 -ErrorAction SilentlyContinue; exit 2 }}; \
$tmp = Join-Path $env:TEMP ('dimple-update-' + [guid]::NewGuid().ToString('N')); \
Expand-Archive -Path $zip -DestinationPath $tmp -Force; \
Move-Item (Join-Path $tmp 'dimple.exe') '{exe}' -Force; \
Remove-Item $tmp -Recurse -Force; \
Start-Process '{exe}' }} catch {{ \
try {{ Set-Content -LiteralPath $result -Value ('failed: ' + $_.Exception.Message) -Encoding UTF8 -ErrorAction SilentlyContinue }} catch {{}}; exit 3 }}\"",
        pid = pid,
        result = native_path(result_path),
        zip = native_path(zip_path),
        sha = native_path(sha256_file),
        exe = native_path(exe_path),
    )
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

    #[test]
    fn release_parsing_selects_assets_and_rejects_incomplete_payloads() {
        let release = br#"{
            "tag_name": "v0.2.0",
            "prerelease": false,
            "assets": [
                { "name": "dimple-0.2.0-windows-x64.zip", "browser_download_url": "https://example.test/a.zip" },
                { "name": "dimple-0.2.0-windows-x64.zip.sha256", "browser_download_url": "https://example.test/a.sha" }
            ]
        }"#;
        let selected = parse_release(release, "0.1.9")
            .expect("release parses")
            .expect("newer release");
        assert_eq!(selected.version, "0.2.0");
        assert_eq!(selected.zip_url, "https://example.test/a.zip");
        assert_eq!(selected.sha256_url, "https://example.test/a.sha");

        let same_version = parse_release(release, "0.2.0").expect("same version parses");
        assert!(same_version.is_none());

        let prerelease = br#"{
            "tag_name": "v0.2.0",
            "prerelease": true,
            "assets": [
                { "name": "dimple-0.2.0-windows-x64.zip", "browser_download_url": "https://example.test/a.zip" },
                { "name": "dimple-0.2.0-windows-x64.zip.sha256", "browser_download_url": "https://example.test/a.sha" }
            ]
        }"#;
        assert!(
            parse_release(prerelease, "0.1.9")
                .expect("prerelease parses")
                .is_none()
        );

        let missing_zip = br#"{
            "tag_name": "v0.2.0",
            "prerelease": false,
            "assets": [
                { "name": "dimple-0.2.0-windows-x64.zip.sha256", "browser_download_url": "https://example.test/a.sha" }
            ]
        }"#;
        assert!(parse_release(missing_zip, "0.1.9").is_err());

        let missing_sha = br#"{
            "tag_name": "v0.2.0",
            "prerelease": false,
            "assets": [
                { "name": "dimple-0.2.0-windows-x64.zip", "browser_download_url": "https://example.test/a.zip" }
            ]
        }"#;
        assert!(parse_release(missing_sha, "0.1.9").is_err());

        assert!(parse_release(b"not json", "0.1.9").is_err());
    }

    #[test]
    fn updater_command_stops_on_errors_and_writes_failure_receipts() {
        let zip = Path::new("C:/tmp/dimple-0.2.0-windows-x64.zip");
        let sha = Path::new("C:/tmp/dimple-0.2.0-windows-x64.zip.sha256");
        let exe = Path::new("C:/tmp's/dimple.exe");
        let result = update_result_path(Path::new("C:/tmp"));
        let command = build_updater_command(4242, zip, sha, exe, &result);
        assert!(command.contains("$ErrorActionPreference = 'Stop'"));
        assert!(command.contains("Get-Process -Id 4242"));
        assert!(command.contains("Get-FileHash $zip -Algorithm SHA256"));
        assert!(command.contains("sha256-mismatch"));
        assert!(command.contains("Set-Content -LiteralPath $result"));
        assert!(command.contains("failed: "));
        assert!(command.contains("exit 2"));
        assert!(command.contains("exit 3"));
        assert!(command.contains("C:/tmp's/dimple.exe".replace('\'', "''").as_str()));
        assert!(command.contains("Start-Process"));
        assert_eq!(result, PathBuf::from("C:/tmp").join(UPDATE_RESULT_FILE));
    }

    fn temp_test_dir(name: &str) -> PathBuf {
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join("target")
                    .join("test-tmp")
            });
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = base.join(format!(
            "dimple-updater-test-{}-{stamp}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create updater test directory");
        dir
    }

    /// A PID that already exited so the updater script skips its wait loop.
    fn finished_pid() -> u32 {
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit"])
            .spawn()
            .expect("spawn short-lived helper process");
        let pid = child.id();
        let _ = child.wait();
        pid
    }

    fn powershell_output(script: &str) -> String {
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .expect("run powershell");
        assert!(
            output.status.success(),
            "powershell failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn sha256_of(path: &Path) -> String {
        let script = format!(
            "(Get-FileHash -LiteralPath '{}' -Algorithm SHA256).Hash.ToLowerInvariant()",
            native_path(path)
        );
        powershell_output(&script).to_lowercase()
    }

    fn wait_for_failure_receipt(path: &Path) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if let Ok(text) = fs::read_to_string(path) {
                let receipt = text.trim_start_matches('\u{feff}').trim().to_owned();
                if !receipt.is_empty() {
                    return receipt;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "updater did not leave a failure receipt at {}",
                path.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    #[ignore = "spawns the real PowerShell updater; run during fault-injection verification"]
    fn updater_script_records_sha_mismatch_without_touching_exe() {
        let dir = temp_test_dir("sha-mismatch");
        let zip = dir.join("dimple-0.2.0-windows-x64.zip");
        let sha = dir.join("dimple-0.2.0-windows-x64.zip.sha256");
        let exe = dir.join("dimple.exe");
        fs::write(&zip, b"corrupt download payload").expect("write zip");
        fs::write(
            &sha,
            format!("{}  dimple-0.2.0-windows-x64.zip\n", "0".repeat(64)),
        )
        .expect("write sha");
        fs::write(&exe, b"old exe").expect("write old exe");

        spawn_updater(finished_pid(), &zip, &sha, &exe).expect("spawn updater");
        let receipt = wait_for_failure_receipt(&update_result_path(&dir));
        assert!(
            receipt.contains("sha256-mismatch"),
            "unexpected receipt: {receipt}"
        );
        assert_eq!(fs::read(&exe).expect("read old exe"), b"old exe");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "spawns the real PowerShell updater; run during fault-injection verification"]
    fn updater_script_records_extract_failure_for_corrupt_archive() {
        let dir = temp_test_dir("extract-failure");
        let zip = dir.join("dimple-0.2.0-windows-x64.zip");
        let sha = dir.join("dimple-0.2.0-windows-x64.zip.sha256");
        let exe = dir.join("dimple.exe");
        fs::write(&zip, b"not a valid zip archive").expect("write corrupt zip");
        let hash = sha256_of(&zip);
        fs::write(&sha, format!("{hash}  dimple-0.2.0-windows-x64.zip\n")).expect("write sha");
        fs::write(&exe, b"old exe").expect("write old exe");

        spawn_updater(finished_pid(), &zip, &sha, &exe).expect("spawn updater");
        let receipt = wait_for_failure_receipt(&update_result_path(&dir));
        assert!(
            receipt.starts_with("failed:"),
            "unexpected receipt: {receipt}"
        );
        assert!(!receipt.contains("sha256-mismatch"));
        assert_eq!(fs::read(&exe).expect("read old exe"), b"old exe");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "spawns the real PowerShell updater; run during fault-injection verification"]
    fn updater_script_records_replace_failure_when_exe_is_locked() {
        let dir = temp_test_dir("exe-locked");
        let source_dir = dir.join("source");
        fs::create_dir_all(&source_dir).expect("create source dir");
        let source_exe = source_dir.join("dimple.exe");
        fs::write(&source_exe, b"new exe").expect("write new exe");
        let zip = dir.join("dimple-0.2.0-windows-x64.zip");
        let compress = format!(
            "Compress-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
            native_path(&source_exe),
            native_path(&zip)
        );
        let _ = powershell_output(&compress);
        let sha = dir.join("dimple-0.2.0-windows-x64.zip.sha256");
        let hash = sha256_of(&zip);
        fs::write(&sha, format!("{hash}  dimple-0.2.0-windows-x64.zip\n")).expect("write sha");
        let exe = dir.join("dimple.exe");
        fs::write(&exe, b"old exe").expect("write old exe");

        // Hold the installed exe without FILE_SHARE_DELETE so Move-Item fails.
        let ready = dir.join("locked.ready");
        let stop = dir.join("locked.stop");
        let lock_script = format!(
            "$fs = [System.IO.File]::Open('{exe}','Open','ReadWrite','Read'); \
Set-Content -LiteralPath '{ready}' -Value 'locked'; \
while (-not (Test-Path -LiteralPath '{stop}')) {{ Start-Sleep -Milliseconds 50 }}; \
$fs.Close()",
            exe = native_path(&exe),
            ready = native_path(&ready),
            stop = native_path(&stop),
        );
        let mut locker = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &lock_script])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn exe locker");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "exe locker never became ready"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        spawn_updater(finished_pid(), &zip, &sha, &exe).expect("spawn updater");
        let receipt = wait_for_failure_receipt(&update_result_path(&dir));
        let _ = fs::write(&stop, b"stop");
        let status = locker.wait().expect("wait for exe locker");
        assert!(status.success());
        assert!(
            receipt.starts_with("failed:"),
            "unexpected receipt: {receipt}"
        );
        assert_eq!(fs::read(&exe).expect("read old exe"), b"old exe");
        let _ = fs::remove_dir_all(&dir);
    }
}

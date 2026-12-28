//! Versioned on-disk storage for the layered copy history (ADR-0069,
//! ADR-0070).
//!
//! The index (`history.json`) contains only metadata. Full text payloads and
//! PNG images live in per-entry files named by their content fingerprints and
//! are read lazily by the history UI. Successful saves demote in-memory
//! payloads to file-backed sources so idle history does not keep all payload
//! bytes resident.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dimple_core::{RichTextDoc, RichTextSpan, RichTextStyle};
use serde::{Deserialize, Serialize};

use super::history::{
    CopyHistory, CopyHistoryEntry, HISTORY_SINGLE_IMAGE_MAX_BYTES, HISTORY_SINGLE_TEXT_MAX_BYTES,
    HistoryMeta, HistoryPng, HistoryText, ImageFingerprint, TextFingerprint, TextPayload,
    now_unix_seconds,
};

const HISTORY_DIR_NAME: &str = "history";
const MANIFEST_FILE_NAME: &str = "history.json";
const IMAGES_DIR_NAME: &str = "images";
const TEXT_DIR_NAME: &str = "text";
const MANIFEST_VERSION: u32 = 2;
/// Bound for reading/writing the metadata-only index. Payloads have their own
/// per-item and total-history limits.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
/// Upper bound for a single serialized text payload file (including DTO
/// overhead and JSON escaping); the in-memory stored_bytes budget is stricter.
const MAX_TEXT_PAYLOAD_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct PersistedHistory {
    version: u32,
    entries: Vec<PersistedEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PersistedEntry {
    Text {
        captured_at: u64,
        #[serde(default)]
        pinned: bool,
        size: usize,
        chars: usize,
        lines: usize,
        summary: String,
        rich: bool,
        fingerprint_bytes: u64,
        first: u64,
        second: u64,
    },
    Image {
        captured_at: u64,
        #[serde(default)]
        pinned: bool,
        size: usize,
        width: u32,
        height: u32,
        first: u64,
        second: u64,
    },
}

#[derive(Serialize, Deserialize)]
struct PersistedTextPayload {
    text: String,
    #[serde(default)]
    rich: Option<PersistedRichTextDoc>,
}

#[derive(Serialize, Deserialize)]
struct PersistedRichTextDoc {
    plain: String,
    spans: Vec<PersistedRichTextSpan>,
    foreground: Option<u32>,
    background: Option<u32>,
    font_family: Option<String>,
    font_size_px: Option<u32>,
    html_fragment: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct PersistedRichTextSpan {
    text: String,
    style: PersistedRichTextStyle,
}

#[derive(Serialize, Deserialize)]
struct PersistedRichTextStyle {
    foreground: Option<u32>,
    background: Option<u32>,
    bold: bool,
    italic: bool,
    underline: bool,
    font_family: Option<String>,
    font_size_px: Option<u32>,
}

fn persist_rich_text(doc: &RichTextDoc) -> PersistedRichTextDoc {
    PersistedRichTextDoc {
        plain: doc.plain.clone(),
        spans: doc
            .spans
            .iter()
            .map(|span| PersistedRichTextSpan {
                text: span.text.clone(),
                style: PersistedRichTextStyle {
                    foreground: span.style.foreground,
                    background: span.style.background,
                    bold: span.style.bold,
                    italic: span.style.italic,
                    underline: span.style.underline,
                    font_family: span.style.font_family.clone(),
                    font_size_px: span.style.font_size_px,
                },
            })
            .collect(),
        foreground: doc.foreground,
        background: doc.background,
        font_family: doc.font_family.clone(),
        font_size_px: doc.font_size_px,
        html_fragment: doc.html_fragment.clone(),
    }
}

fn restore_rich_text(doc: PersistedRichTextDoc) -> RichTextDoc {
    RichTextDoc {
        plain: doc.plain,
        spans: doc
            .spans
            .into_iter()
            .map(|span| RichTextSpan {
                text: span.text,
                style: RichTextStyle {
                    foreground: span.style.foreground,
                    background: span.style.background,
                    bold: span.style.bold,
                    italic: span.style.italic,
                    underline: span.style.underline,
                    font_family: span.style.font_family,
                    font_size_px: span.style.font_size_px,
                },
            })
            .collect(),
        foreground: doc.foreground,
        background: doc.background,
        font_family: doc.font_family,
        font_size_px: doc.font_size_px,
        html_fragment: doc.html_fragment,
    }
}

fn history_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(HISTORY_DIR_NAME)
}

fn image_file_name(fingerprint: &ImageFingerprint) -> String {
    format!(
        "{:016x}-{:016x}-{}x{}.png",
        fingerprint.first, fingerprint.second, fingerprint.width, fingerprint.height
    )
}

fn image_path(data_dir: &Path, fingerprint: &ImageFingerprint) -> PathBuf {
    history_dir(data_dir)
        .join(IMAGES_DIR_NAME)
        .join(image_file_name(fingerprint))
}

fn text_file_name(fingerprint: &TextFingerprint) -> String {
    format!(
        "{:016x}-{:016x}-{}.json",
        fingerprint.first, fingerprint.second, fingerprint.bytes
    )
}

fn text_path(data_dir: &Path, fingerprint: &TextFingerprint) -> PathBuf {
    history_dir(data_dir)
        .join(TEXT_DIR_NAME)
        .join(text_file_name(fingerprint))
}

fn temp_path(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

fn write_atomic(destination: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = temp_path(destination);
    if let Err(error) = fs::write(&temporary, bytes) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("写入 {} 失败：{error}", destination.display()));
    }
    if let Err(error) = fs::rename(&temporary, destination) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("替换 {} 失败：{error}", destination.display()));
    }
    Ok(())
}

fn file_has_len(path: &Path, len: u64) -> bool {
    fs::metadata(path)
        .ok()
        .is_some_and(|metadata| metadata.is_file() && metadata.len() == len)
}

fn file_exists_nonempty(path: &Path) -> bool {
    fs::metadata(path)
        .ok()
        .is_some_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn serialize_text_payload(payload: &TextPayload) -> Result<Vec<u8>, String> {
    let persisted = PersistedTextPayload {
        text: payload.text.as_ref().clone(),
        rich: payload.rich.as_deref().map(persist_rich_text),
    };
    let bytes = serde_json::to_vec(&persisted)
        .map_err(|error| format!("序列化复制历史文字失败：{error}"))?;
    if bytes.len() as u64 > MAX_TEXT_PAYLOAD_FILE_BYTES {
        return Err("复制历史文字载荷超过文件大小上限".to_owned());
    }
    Ok(bytes)
}

/// Loads one text payload referenced by the index. Called by `HistoryText`
/// only when the entry is needed (preview, copy, edit or pin).
pub(in crate::app) fn load_text_payload(path: &Path) -> Result<Arc<TextPayload>, String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("无法读取复制历史文字载荷：{error}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_TEXT_PAYLOAD_FILE_BYTES {
        return Err("复制历史文字载荷无效或超过大小上限".to_owned());
    }
    let bytes = fs::read(path).map_err(|error| format!("无法读取复制历史文字载荷：{error}"))?;
    let persisted: PersistedTextPayload = serde_json::from_slice(&bytes)
        .map_err(|error| format!("复制历史文字载荷格式无效：{error}"))?;
    Ok(Arc::new(TextPayload {
        text: Arc::new(persisted.text),
        rich: persisted.rich.map(restore_rich_text).map(Arc::new),
    }))
}

/// Persists the index and any missing payload files, then demotes in-memory
/// payloads of persisted entries to file-backed sources (ADR-0070).
pub(in crate::app) fn save_history(
    data_dir: &Path,
    history: &mut CopyHistory,
) -> Result<(), String> {
    let persisted_index: Vec<usize> = history
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.is_persistable().then_some(index))
        .collect();
    if persisted_index.is_empty() {
        return clear_history(data_dir);
    }

    let directory = history_dir(data_dir);
    let images = directory.join(IMAGES_DIR_NAME);
    let texts = directory.join(TEXT_DIR_NAME);
    for path in [&images, &texts] {
        fs::create_dir_all(path)
            .map_err(|error| format!("无法创建复制历史目录 {}：{error}", path.display()))?;
    }

    let mut referenced_images = HashSet::new();
    let mut referenced_texts = HashSet::new();
    let mut entries = Vec::with_capacity(persisted_index.len());
    for index in &persisted_index {
        let entry = history.entries.get(*index).expect("index checked above");
        match entry {
            CopyHistoryEntry::Text { text, meta } => {
                let fingerprint = text.fingerprint();
                let name = text_file_name(&fingerprint);
                let path = texts.join(&name);
                if !file_exists_nonempty(&path) {
                    let payload = text.load()?;
                    let bytes = serialize_text_payload(&payload)?;
                    write_atomic(&path, &bytes)?;
                }
                referenced_texts.insert(name);
                entries.push(PersistedEntry::Text {
                    captured_at: meta.captured_at,
                    pinned: meta.pinned,
                    size: text.stored_bytes(),
                    chars: text.chars(),
                    lines: text.lines(),
                    summary: text.summary().to_owned(),
                    rich: text.has_rich(),
                    fingerprint_bytes: fingerprint.bytes,
                    first: fingerprint.first,
                    second: fingerprint.second,
                });
            }
            CopyHistoryEntry::Image {
                png,
                fingerprint,
                meta,
            } => {
                let name = image_file_name(fingerprint);
                let path = images.join(&name);
                if !file_has_len(&path, png.len() as u64) {
                    let bytes = png.load()?;
                    write_atomic(&path, &bytes)?;
                }
                referenced_images.insert(name);
                entries.push(PersistedEntry::Image {
                    captured_at: meta.captured_at,
                    pinned: meta.pinned,
                    size: png.len(),
                    width: fingerprint.width,
                    height: fingerprint.height,
                    first: fingerprint.first,
                    second: fingerprint.second,
                });
            }
        }
    }

    let manifest = PersistedHistory {
        version: MANIFEST_VERSION,
        entries,
    };
    let bytes =
        serde_json::to_vec(&manifest).map_err(|error| format!("序列化复制历史失败：{error}"))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "复制历史清单超过大小上限（{} MiB）",
            MAX_MANIFEST_BYTES / (1024 * 1024)
        ));
    }
    write_atomic(&directory.join(MANIFEST_FILE_NAME), &bytes)?;

    // Only after the index is safely replaced do in-memory payloads become
    // file-backed. The index now references the files written above.
    for index in &persisted_index {
        if let Some(entry) = history.entries.get_mut(*index) {
            match entry {
                CopyHistoryEntry::Text { text, .. } if !text.is_file() => {
                    text.set_file_source(text_path(data_dir, &text.fingerprint()));
                }
                CopyHistoryEntry::Image {
                    png, fingerprint, ..
                } if !png.is_file() => {
                    png.set_file_source(image_path(data_dir, fingerprint));
                }
                _ => {}
            }
        }
    }

    prune_directory(&images, &referenced_images);
    prune_directory(&texts, &referenced_texts);
    Ok(())
}

fn prune_directory(directory: &Path, referenced: &HashSet<String>) {
    if let Ok(read_dir) = fs::read_dir(directory) {
        for item in read_dir.flatten() {
            let Some(name) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !referenced.contains(&name) {
                let _ = fs::remove_file(item.path());
            }
        }
    }
}

/// Removes all persisted copy-history data. Missing directories are success.
pub(in crate::app) fn clear_history(data_dir: &Path) -> Result<(), String> {
    let directory = history_dir(data_dir);
    match fs::remove_dir_all(&directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "无法删除复制历史目录 {}：{error}",
            directory.display()
        )),
    }
}

#[derive(Deserialize)]
struct VersionProbe {
    version: u32,
}

// Version 1 (ADR-0069) stored full text/rich payloads inside the manifest.
// Kept only for migration on load; never written again.
mod v1 {
    use super::*;

    #[derive(Deserialize)]
    pub(super) struct PersistedHistory {
        pub(super) version: u32,
        pub(super) entries: Vec<PersistedEntry>,
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub(super) enum PersistedEntry {
        Text {
            text: String,
            #[serde(default)]
            rich: Option<PersistedRichTextDoc>,
        },
        Image {
            width: u32,
            height: u32,
            first: u64,
            second: u64,
        },
    }
}

/// Loads a version-1 or version-2 history index. Payloads for v2 are not read
/// here; `HistoryText`/`HistoryPng` load them on demand. v1 entries are read
/// into memory for migration by the caller's next save.
pub(in crate::app) fn load_history(data_dir: &Path) -> Result<CopyHistory, String> {
    let directory = history_dir(data_dir);
    let manifest_path = directory.join(MANIFEST_FILE_NAME);
    let metadata = match fs::metadata(&manifest_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CopyHistory::default());
        }
        Err(error) => return Err(format!("无法读取复制历史清单：{error}")),
    };
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return Err("复制历史清单无效或超过大小上限".to_owned());
    }
    let bytes =
        fs::read(&manifest_path).map_err(|error| format!("无法读取复制历史清单：{error}"))?;
    let probe: VersionProbe =
        serde_json::from_slice(&bytes).map_err(|error| format!("复制历史清单格式无效：{error}"))?;
    match probe.version {
        1 => load_history_v1(data_dir, &bytes),
        2 => load_history_v2(data_dir, &bytes),
        version => Err(format!("不支持的复制历史清单版本：{version}")),
    }
}

fn load_history_v1(data_dir: &Path, bytes: &[u8]) -> Result<CopyHistory, String> {
    let persisted: v1::PersistedHistory =
        serde_json::from_slice(bytes).map_err(|error| format!("复制历史清单格式无效：{error}"))?;
    if persisted.version != 1 {
        return Err("复制历史清单版本不一致".to_owned());
    }
    let now = now_unix_seconds();
    let mut history = CopyHistory::default();
    for entry in persisted.entries.into_iter().rev() {
        match entry {
            v1::PersistedEntry::Text { text, rich } => {
                if text.is_empty() {
                    continue;
                }
                history.record(CopyHistoryEntry::text_at(
                    text,
                    rich.map(restore_rich_text).map(Arc::new),
                    now,
                ));
            }
            v1::PersistedEntry::Image {
                width,
                height,
                first,
                second,
            } => {
                let fingerprint = ImageFingerprint {
                    width,
                    height,
                    first,
                    second,
                };
                let path = image_path(data_dir, &fingerprint);
                let Ok(metadata) = fs::metadata(&path) else {
                    log::warn!("persisted copy history image is missing: {path:?}");
                    continue;
                };
                if !metadata.is_file()
                    || metadata.len() == 0
                    || metadata.len() > HISTORY_SINGLE_IMAGE_MAX_BYTES as u64
                {
                    log::warn!("persisted copy history image is invalid or too large: {path:?}");
                    continue;
                }
                let Ok(png) = fs::read(&path) else {
                    log::warn!("failed to read persisted copy history image: {path:?}");
                    continue;
                };
                history.record(CopyHistoryEntry::image_at(Arc::new(png), fingerprint, now));
            }
        }
    }
    Ok(history)
}

fn load_history_v2(data_dir: &Path, bytes: &[u8]) -> Result<CopyHistory, String> {
    let persisted: PersistedHistory =
        serde_json::from_slice(bytes).map_err(|error| format!("复制历史清单格式无效：{error}"))?;
    if persisted.version != MANIFEST_VERSION {
        return Err("复制历史清单版本不一致".to_owned());
    }
    let mut history = CopyHistory::default();
    for entry in persisted.entries.into_iter().rev() {
        match entry {
            PersistedEntry::Text {
                captured_at,
                pinned,
                size,
                chars,
                lines,
                summary,
                rich,
                fingerprint_bytes,
                first,
                second,
            } => {
                if size == 0 || size > HISTORY_SINGLE_TEXT_MAX_BYTES {
                    log::warn!("persisted copy history text entry is too large");
                    continue;
                }
                let fingerprint = TextFingerprint {
                    bytes: fingerprint_bytes,
                    first,
                    second,
                };
                let path = text_path(data_dir, &fingerprint);
                if !file_exists_nonempty(&path) {
                    log::warn!("persisted copy history text file is missing: {path:?}");
                    continue;
                }
                let mut entry = CopyHistoryEntry::Text {
                    text: HistoryText::from_file(
                        path,
                        summary,
                        chars,
                        lines,
                        size,
                        rich,
                        fingerprint,
                    ),
                    meta: HistoryMeta {
                        captured_at,
                        pinned,
                    },
                };
                if pinned {
                    entry.set_pinned(true);
                }
                history.record(entry);
            }
            PersistedEntry::Image {
                captured_at,
                pinned,
                size,
                width,
                height,
                first,
                second,
            } => {
                if size == 0 || size > HISTORY_SINGLE_IMAGE_MAX_BYTES {
                    log::warn!("persisted copy history image entry is too large");
                    continue;
                }
                let fingerprint = ImageFingerprint {
                    width,
                    height,
                    first,
                    second,
                };
                let path = image_path(data_dir, &fingerprint);
                if !file_has_len(&path, size as u64) {
                    log::warn!("persisted copy history image file is missing or changed: {path:?}");
                    continue;
                }
                history.record(CopyHistoryEntry::Image {
                    png: HistoryPng::from_file(path, size),
                    fingerprint,
                    meta: HistoryMeta {
                        captured_at,
                        pinned,
                    },
                });
            }
        }
    }
    Ok(history)
}

//! Repository-level consistency checks that run as part of `cargo test`.
//!
//! These keep living documentation, release metadata, crate dependency
//! direction and the unsafe boundary aligned without separate CI scripts.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repository root")
}

fn read_text(path: &Path) -> String {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

fn integer_constant(text: &str, name: &str) -> i64 {
    let marker = format!("{name}:");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("{name} not found"));
    let rest = &text[start + marker.len()..];
    let equals = rest
        .find('=')
        .unwrap_or_else(|| panic!("assignment for {name} not found"));
    let after = rest[equals + 1..].trim_start();
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("invalid value for {name}"))
}

fn collect_files(dir: &Path, extension: &str, files: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, extension, files);
        } else if path.extension().and_then(|value| value.to_str()) == Some(extension) {
            files.push(path);
        }
    }
}

fn workspace_version(root: &Path) -> String {
    let manifest = read_text(&root.join("Cargo.toml"));
    let mut in_workspace_package = false;
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_workspace_package = line == "[workspace.package]";
            continue;
        }
        if !in_workspace_package {
            continue;
        }
        if let Some(value) = line.strip_prefix("version = \"")
            && let Some(end) = value.find('"')
        {
            return value[..end].to_owned();
        }
    }
    panic!("workspace package version not found in Cargo.toml");
}

fn normal_dependencies(manifest: &str) -> BTreeSet<String> {
    let mut in_dependencies = false;
    let mut dependencies = BTreeSet::new();
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_dependencies = line == "[dependencies]";
            continue;
        }
        if !in_dependencies {
            continue;
        }
        if let Some((key, _)) = line.split_once('=') {
            let name = key.trim().split('.').next().unwrap_or("").trim();
            if !name.is_empty() {
                dependencies.insert(name.to_owned());
            }
        }
    }
    dependencies
}

fn section_has_bullet(notes: &str, heading: &str) -> bool {
    let mut in_section = false;
    for raw in notes.lines() {
        let line = raw.trim_end();
        if line == heading {
            in_section = true;
            continue;
        }
        if in_section && line.starts_with("## ") {
            break;
        }
        if !in_section {
            continue;
        }
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('-')
            && rest.chars().next().is_some_and(char::is_whitespace)
            && !rest.trim().is_empty()
        {
            return true;
        }
    }
    false
}

fn local_link_targets(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut targets = Vec::new();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == b']' && bytes[index + 1] == b'(' {
            let start = index + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b')' && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b')' {
                targets.push(text[start..end].to_owned());
            }
            index = end.saturating_add(1);
            continue;
        }
        index += 1;
    }
    targets
}

#[test]
fn documentation_scope_markers_match_code_and_docs() {
    let root = repo_root();
    let stale_phrases = [
        ("AGENTS.md", "无自动更新"),
        ("README.md", "自动更新、插件系统"),
        ("docs/ARCHITECTURE.md", "缩放限制 10%"),
        ("docs/INTERACTION_SPEC.md", "自动更新、云同步"),
    ];
    for (relative, phrase) in stale_phrases {
        let text = read_text(&root.join(relative));
        assert!(
            !text.contains(phrase),
            "stale documentation phrase in {relative}: {phrase}"
        );
    }

    let living_docs = [
        "AGENTS.md",
        "README.md",
        "docs/ARCHITECTURE.md",
        "docs/INTERACTION_SPEC.md",
        "docs/VISUAL_SPEC.md",
        "docs/IMPLEMENTATION_PLAN.md",
    ];
    let stale_values = [
        "Alt+H",
        "Alt+P",
        "10%–800%",
        "10%-800%",
        "400 × 480",
        "400×480",
        "主窗口高 480 DIP",
    ];
    for doc in living_docs {
        let text = read_text(&root.join(doc));
        for pattern in stale_values {
            assert!(
                !text.contains(pattern),
                "stale documentation value in {doc}: {pattern}"
            );
        }
    }

    let ui = read_text(&root.join("crates/dimple-win/src/app_ui.rs"));
    let width = integer_constant(&ui, "MAIN_CLIENT_WIDTH_DIP");
    let height = integer_constant(&ui, "MAIN_CLIENT_HEIGHT_DIP");
    let size_marker = format!("{width} × {height}");
    for doc in [
        "README.md",
        "docs/ARCHITECTURE.md",
        "docs/INTERACTION_SPEC.md",
        "docs/VISUAL_SPEC.md",
    ] {
        let text = read_text(&root.join(doc));
        assert!(
            text.contains(&size_marker),
            "{doc} must mention current main window client size '{size_marker}'"
        );
    }

    for doc in [
        "README.md",
        "docs/INTERACTION_SPEC.md",
        "docs/ARCHITECTURE.md",
    ] {
        let text = read_text(&root.join(doc));
        for hotkey in ["Alt+Q", "Alt+W", "Alt+E", "Alt+V", "Alt+D", "Alt+S"] {
            assert!(
                text.contains(hotkey),
                "{doc} must mention current default hotkey {hotkey}"
            );
        }
    }

    let config = read_text(&root.join("crates/dimple-app/src/config.rs"));
    let schema = integer_constant(&config, "CONFIG_SCHEMA_VERSION");
    let architecture = read_text(&root.join("docs/ARCHITECTURE.md"));
    let schema_marker = format!("CONFIG_SCHEMA_VERSION = {schema}");
    assert!(
        architecture.contains(&schema_marker),
        "docs/ARCHITECTURE.md must record {schema_marker}"
    );

    for doc in [
        "README.md",
        "docs/ARCHITECTURE.md",
        "docs/INTERACTION_SPEC.md",
    ] {
        let text = read_text(&root.join(doc));
        assert!(
            text.contains("25%–800%"),
            "{doc} must mention current pin zoom range 25%–800%"
        );
    }

    let plan = read_text(&root.join("docs/IMPLEMENTATION_PLAN.md"));
    let latest_milestone = plan
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("### M")?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if digits.is_empty() || !rest[digits.len()..].starts_with('：') {
                return None;
            }
            digits.parse::<u32>().ok()
        })
        .max()
        .expect("no milestone headings found in docs/IMPLEMENTATION_PLAN.md");
    let readme = read_text(&root.join("README.md"));
    let milestone_range = format!("M0–M{latest_milestone}");
    assert!(
        readme.contains(&milestone_range),
        "README.md must reference current milestone range {milestone_range}"
    );
}

#[test]
fn local_markdown_links_resolve() {
    let root = repo_root();
    let mut files = vec![root.join("README.md"), root.join("AGENTS.md")];
    collect_files(&root.join("docs"), "md", &mut files);
    files.sort();
    assert!(!files.is_empty());

    let mut missing = Vec::new();
    for file in &files {
        let text = read_text(file);
        let base_dir = file.parent().expect("document parent directory");
        for raw_target in local_link_targets(&text) {
            let target = raw_target.trim_matches(|c| c == '<' || c == '>');
            if target.starts_with("http://")
                || target.starts_with("https://")
                || target.starts_with("mailto:")
                || target.starts_with('#')
                || target.contains('`')
            {
                continue;
            }
            let path_part = target.split('#').next().unwrap_or("");
            if path_part.is_empty() {
                continue;
            }
            if !base_dir.join(path_part).exists() {
                let relative = file
                    .strip_prefix(&root)
                    .unwrap_or(file)
                    .to_string_lossy()
                    .replace('\\', "/");
                missing.push(format!("{relative} -> {target}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "broken local documentation links:\n{}",
        missing.join("\n")
    );
}

#[test]
fn versioned_release_notes_and_resources_match_manifest() {
    let root = repo_root();
    let version = workspace_version(&root);
    let tag = format!("v{version}");
    let notes_path = root.join("docs/releases").join(format!("{tag}.md"));
    assert!(
        notes_path.is_file(),
        "missing release notes for {tag} at docs/releases/{tag}.md"
    );
    let notes = read_text(&notes_path);
    let expected_title = format!("# Dimple {tag} 发布说明");
    assert!(
        notes.starts_with(&expected_title),
        "docs/releases/{tag}.md must start with '{expected_title}'"
    );
    assert!(
        section_has_bullet(&notes, "## 本次更新"),
        "docs/releases/{tag}.md must contain at least one bullet under '## 本次更新'"
    );

    let readme = read_text(&root.join("README.md"));
    let notes_link = format!("docs/releases/{tag}.md");
    assert!(
        readme.contains(&notes_link),
        "README.md must link the current release notes {notes_link}"
    );

    let parts: Vec<&str> = version.split('.').collect();
    assert_eq!(
        parts.len(),
        3,
        "version must have three numeric segments: {version}"
    );
    let numbers: Vec<u32> = parts
        .iter()
        .map(|part| {
            part.parse::<u32>()
                .unwrap_or_else(|_| panic!("version segment must be numeric: {part}"))
        })
        .collect();
    let numeric_version = format!("{},{},{},0", numbers[0], numbers[1], numbers[2]);
    let rc = read_text(&root.join("crates/dimple-app/windows/dimple.rc"));
    for field in ["FILEVERSION", "PRODUCTVERSION"] {
        let expected = format!("{field} {numeric_version}");
        assert!(
            rc.contains(&expected),
            "dimple.rc {field} must match Cargo.toml version {numeric_version}"
        );
    }
    for field in ["FileVersion", "ProductVersion"] {
        let expected = format!("VALUE \"{field}\", \"{version}\"");
        assert!(
            rc.contains(&expected),
            "dimple.rc {field} string must match Cargo.toml version {version}"
        );
    }
}

#[test]
fn crate_dependency_direction_matches_architecture() {
    let root = repo_root();
    let deps = |crate_name: &str| {
        normal_dependencies(&read_text(
            &root.join("crates").join(crate_name).join("Cargo.toml"),
        ))
    };
    let core = deps("dimple-core");
    let expected_core: BTreeSet<String> = ["thiserror".to_owned()].into_iter().collect();
    assert_eq!(
        core, expected_core,
        "dimple-core must depend only on thiserror"
    );

    let win = deps("dimple-win");
    assert!(
        !win.contains("dimple-render"),
        "dimple-win must not depend on dimple-render"
    );
    let render = deps("dimple-render");
    assert!(
        !render.contains("dimple-win"),
        "dimple-render must not depend on dimple-win"
    );
    let app = deps("dimple-app");
    for required in ["dimple-core", "dimple-win", "dimple-render"] {
        assert!(app.contains(required), "dimple-app must compose {required}");
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[test]
fn tagged_release_notes_match_their_tags() {
    let root = repo_root();
    let Ok(output) = std::process::Command::new("git")
        .args(["tag", "--list", "v*"])
        .current_dir(&root)
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    for tag in String::from_utf8_lossy(&output.stdout).lines() {
        let tag = tag.trim();
        if tag.is_empty() {
            continue;
        }
        let relative = format!("docs/releases/{tag}.md");
        let path = root.join(&relative);
        if !path.is_file() {
            continue;
        }
        let spec = format!("{tag}:{relative}");
        let Ok(shown) = std::process::Command::new("git")
            .args(["show", &spec])
            .current_dir(&root)
            .output()
        else {
            continue;
        };
        if !shown.status.success() {
            continue;
        }
        let historical = normalize_newlines(&String::from_utf8_lossy(&shown.stdout));
        let current = normalize_newlines(&read_text(&path));
        assert_eq!(
            current, historical,
            "{relative} is frozen by tag {tag} and must not be modified"
        );
    }
}

#[test]
fn core_and_app_sources_forbid_unsafe() {
    let root = repo_root();
    for relative in [
        "crates/dimple-core/src/lib.rs",
        "crates/dimple-app/src/lib.rs",
        "crates/dimple-app/src/main.rs",
    ] {
        let text = read_text(&root.join(relative));
        assert!(
            text.contains("#![forbid(unsafe_code)]"),
            "{relative} must forbid unsafe_code"
        );
    }

    let mut files = Vec::new();
    collect_files(&root.join("crates/dimple-core/src"), "rs", &mut files);
    collect_files(&root.join("crates/dimple-app/src"), "rs", &mut files);
    for file in files {
        let text = read_text(&file);
        let has_unsafe_keyword = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|token| token == "unsafe");
        assert!(
            !has_unsafe_keyword,
            "unsafe code is only allowed in dimple-win and dimple-render: {}",
            file.display()
        );
    }
}

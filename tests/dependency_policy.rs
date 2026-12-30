//! 依赖策略检查：把 GPUI 技术栈的升级约束固化成测试。
//!
//! 这些检查不需要硬件或 UI，也不会启动应用：
//! - `gpui-kit` / `gpui-fps` 只跟随 1.1 的补丁版本；
//! - 两者都固定使用 `gpui-fast` 后端，不能悄悄切回默认后端；
//! - 已解析的 Kit crate 必须属于 1.x 且不低于 1.1.0（允许同族 1.1/1.2 混用）；
//! - gpui-fast 系列必须同为 0.1.25+，且不能出现同名多版本（重复核心）。
//! - `[patch.crates-io]` 的 `nokhwa`、`nokhwa-bindings-linux` 与 `gpui-fast`
//!   必须精确匹配对应包名并指向各自 vendor 目录；vendor 版本与 Cargo.lock
//!   唯一版本一致，lock 条目不带 source/checksum（确认是本地 path 补丁），
//!   且 vendor 源码中确实包含声明的修复。
//!
//! 迁移到 1.1 之前（1.0 / 0.13 + gpui-pre）这些测试会失败；升级后通过。
//! 解析函数另外用 fixture 覆盖“旧版本被拒绝”的红灯路径和“1.1 / 1.2 被接受”的绿灯路径。
//!
//! 边界：校验本包的 Cargo.toml、已解析的 Cargo.lock、`src/**`/`examples/**`/`tests/**`
//! 的依赖收敛（`self_update` 只能在 `src/update.rs`，`ureq` 只能在 `src/webhook.rs`，
//! `axum`/`tokio` 只能在 `src/test_service.rs`，`resvg` 只能在 `src/overlay.rs`，
//! `url` 只能在 `src/settings.rs`，`base64` 只能在 webhook/test_service，
//! `serde` 只能在 `src/domain/scan.rs` 与 `src/settings.rs`；`nokhwa` 只能留在
//! `src/capture/`，`domain` 不得依赖 `nokhwa`/`gpui_kit`/`gpui_fps`）以及 `vendor/`
//! 补丁的包名映射、锁定版本、path 来源与修复内容（`gpui-fast` 补丁收紧
//! path cache 预算，避免动态图表/HUD/检测标签持续堆积一次性 path）。
//! 其它 crate（含 `[dev-dependencies]`）通过 feature 合并重新启用 `gpui-pre`
//! 时，官方 gpui 已经是 lock 里的可选依赖，lock 不会变化，这里也发现不了；
//! 需要时用 `cargo tree -i gpui` 做人工核对。

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use common::{skip_char_literal, skip_raw_string};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_repo_file(name: &str) -> String {
    let path = repo_root().join(name);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// 取出 Cargo.toml 中 `name = { ... }` 的内联表内容。
///
/// 只依赖本仓库的写法：依赖以内联表声明，且表以第一个 `}` 结束。
/// 如果以后改成跨行表或其它写法，这里会明确报错而不是静默通过。
fn dependency_table<'a>(manifest: &'a str, name: &str) -> Result<&'a str, String> {
    let opening = format!("\n{name} = {{");
    let start = manifest
        .find(&opening)
        .ok_or_else(|| format!("{name} not found as an inline table in Cargo.toml"))?
        + opening.len();
    let end = manifest[start..]
        .find('}')
        .ok_or_else(|| format!("unterminated table for {name}"))?
        + start;
    Ok(&manifest[start..end])
}

/// 读取内联表里的 `version = "..."`。
fn version_requirement(table: &str) -> Result<&str, String> {
    let prefix = "version = \"";
    let start = table
        .find(prefix)
        .ok_or_else(|| "missing version field".to_string())?
        + prefix.len();
    let end = table[start..]
        .find('"')
        .ok_or_else(|| "unterminated version field".to_string())?
        + start;
    Ok(&table[start..end])
}

/// 把 Cargo.lock 解析成 `crate 名 -> 版本列表`。
///
/// 保留重复项：同名 crate 的多版本共存（例如两个 GPUI 核心）必须能被发现，
/// 不能被后出现的块覆盖。
fn lock_packages(lock: &str) -> BTreeMap<&str, Vec<&str>> {
    let mut packages: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for block in lock.split("[[package]]").skip(1) {
        let name = lock_value(block, "name");
        let version = lock_value(block, "version");
        if let (Some(name), Some(version)) = (name, version) {
            packages.entry(name).or_default().push(version);
        }
    }
    packages
}

/// 取出 Cargo.lock 中指定包名的所有 `[[package]]` 块。
fn lock_package_blocks<'a>(lock: &'a str, name: &str) -> Vec<&'a str> {
    lock.split("[[package]]")
        .skip(1)
        .filter(|block| lock_value(block, "name") == Some(name))
        .collect()
}

fn lock_value<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key} = \"");
    block.lines().find_map(|line| {
        line.trim()
            .strip_prefix(prefix.as_str())
            .and_then(|rest| rest.split('"').next())
    })
}

/// 取唯一版本；同名多版本视为“重复核心”直接失败。
fn single_version<'a>(
    packages: &'a BTreeMap<&str, Vec<&str>>,
    name: &str,
) -> Result<&'a str, String> {
    let versions = packages
        .get(name)
        .ok_or_else(|| format!("{name} is missing from Cargo.lock"))?;
    match versions.as_slice() {
        [version] => Ok(version),
        _ => Err(format!(
            "{name} resolved to multiple versions: {versions:?}"
        )),
    }
}

fn version_parts(version: &str) -> Result<(u32, u32, u32), String> {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|part| part.parse().ok());
    let minor = parts.next().and_then(|part| part.parse().ok());
    let patch = parts.next().and_then(|part| part.parse().ok());
    match (major, minor, patch) {
        (Some(major), Some(minor), Some(patch)) => Ok((major, minor, patch)),
        _ => Err(format!("unexpected version {version:?}")),
    }
}

/// 构造一段最小可用的 1.1 lock：六个 Kit crate + gpui-fast 0.1.25，再追加 `extra`。
fn kit_lock_fixture(extra: &str) -> String {
    let mut lock = String::new();
    for name in [
        "gpui-kit",
        "gpui-fps",
        "gpui-base",
        "gpui-component",
        "gpui-component-macros",
        "gpui-kit-assets",
    ] {
        lock.push_str(&format!(
            "[[package]]\nname = \"{name}\"\nversion = \"1.1.0\"\n\n"
        ));
    }
    lock.push_str("[[package]]\nname = \"gpui-fast\"\nversion = \"0.1.25\"\n\n");
    lock.push_str(extra);
    lock
}

fn check_backend(table: &str, name: &str) -> Result<(), String> {
    if !table.contains("default-features = false") {
        return Err(format!("{name} must disable default features"));
    }
    if table.contains("\"gpui-pre\"") {
        return Err(format!(
            "{name} must not enable the gpui-pre snapshot backend"
        ));
    }
    if !table.contains("\"gpui-fast\"") {
        return Err(format!("{name} must enable the gpui-fast backend"));
    }
    Ok(())
}

fn check_manifest(manifest: &str) -> Result<(), String> {
    for name in ["gpui-kit", "gpui-fps"] {
        let table = dependency_table(manifest, name)?;
        let requirement = version_requirement(table)?;
        if requirement != "~1.1" {
            return Err(format!(
                "{name} should track the 1.1 patch line with \"~1.1\", got {requirement:?}"
            ));
        }
        check_backend(table, name)?;
    }

    Ok(())
}

fn check_lock(lock: &str) -> Result<(), String> {
    let packages = lock_packages(lock);

    // 1.x 已用官方 gpui 取代 gpui-pre 快照；出现该包说明有人加回了 0.13 依赖。
    if packages.contains_key("gpui-pre") {
        return Err("Cargo.lock still contains the pre-1.0 gpui-pre snapshot core".to_string());
    }

    // Kit 同族 crate 必须同属 1.x，且整体不低于 1.1.0。
    // 上游 gpui-kit / gpui-fps 1.1.0 对同族 crate 使用 caret 约束，允许
    // gpui-base / gpui-component 等解析到更高的兼容 1.x minor（当前为 1.2.0）。
    // 名单按 gpui-kit facade 的组成固定；上游新增 crate 时需要同步更新。
    for name in [
        "gpui-kit",
        "gpui-fps",
        "gpui-base",
        "gpui-component",
        "gpui-component-macros",
        "gpui-kit-assets",
    ] {
        let version = single_version(&packages, name)?;
        let (major, minor, _) = version_parts(version)?;
        if major != 1 {
            return Err(format!("{name} should resolve to 1.x, got {version}"));
        }
        if (major, minor) < (1, 1) {
            return Err(format!("{name} should resolve to 1.1+, got {version}"));
        }
    }

    // gpui-fast 全家桶同版本发布，必须都在 0.1.25+，且不能混入旧版。
    let mut fast_version: Option<&str> = None;
    for name in packages.keys().filter(|name| name.starts_with("gpui-fast")) {
        let version = single_version(&packages, name)?;
        let (major, minor, patch) = version_parts(version)?;
        if (major, minor) != (0, 1) || patch < 25 {
            return Err(format!(
                "{name} should be on gpui-fast 0.1.25+, got {version}"
            ));
        }
        match fast_version {
            Some(expected) if expected != version => {
                return Err(format!(
                    "gpui-fast crates resolved to different versions: {expected} and {version}"
                ));
            }
            Some(_) => {}
            None => fast_version = Some(version),
        }
    }
    if fast_version.is_none() {
        return Err("gpui-fast is missing from Cargo.lock".to_string());
    }

    Ok(())
}

#[test]
fn repository_manifest_follows_the_policy() {
    check_manifest(&read_repo_file("Cargo.toml")).expect("Cargo.toml must follow the GPUI policy");
}

#[test]
fn repository_lock_follows_the_policy() {
    check_lock(&read_repo_file("Cargo.lock")).expect("Cargo.lock must follow the GPUI policy");
}

#[test]
fn upgraded_manifest_is_accepted() {
    let manifest = r#"
[dependencies]
gpui-kit = { version = "~1.1", default-features = false, features = [
    "gpui-fast",
] }
gpui-fps = { version = "~1.1", default-features = false, features = ["gpui-fast"] }
"#;
    check_manifest(manifest).expect("the 1.1 manifest must pass");
}

#[test]
fn pre_upgrade_manifest_is_rejected() {
    let manifest = r#"
[dependencies]
gpui-kit = { version = "0.13", default-features = false, features = [
    "gpui-fast",
] }
gpui-fps = { version = "0.13", default-features = false, features = ["gpui-fast"] }
"#;
    let error = check_manifest(manifest).expect_err("0.13 must be rejected");
    assert!(error.contains("0.13"), "unexpected error: {error}");
}

#[test]
fn fps_dependency_must_disable_default_features() {
    let manifest = r#"
[dependencies]
gpui-kit = { version = "~1.1", default-features = false, features = ["gpui-fast"] }
gpui-fps = { version = "~1.1", features = ["gpui-fast"] }
"#;
    let error = check_manifest(manifest).expect_err("gpui-fps defaults must be rejected");
    assert!(error.contains("gpui-fps"), "unexpected error: {error}");
}

#[test]
fn fps_dependency_must_not_enable_the_snapshot_backend() {
    let manifest = r#"
[dependencies]
gpui-kit = { version = "~1.1", default-features = false, features = ["gpui-fast"] }
gpui-fps = { version = "~1.1", default-features = false, features = ["gpui-fast", "gpui-pre"] }
"#;
    let error = check_manifest(manifest).expect_err("gpui-fps gpui-pre must be rejected");
    assert!(error.contains("gpui-fps"), "unexpected error: {error}");
    assert!(error.contains("gpui-pre"), "unexpected error: {error}");
}

#[test]
fn manifest_with_snapshot_backend_is_rejected() {
    let manifest = r#"
[dependencies]
gpui-kit = { version = "~1.1", default-features = false, features = [
    "gpui-pre",
] }
gpui-fps = { version = "~1.1", default-features = false, features = ["gpui-fast"] }
"#;
    let error = check_manifest(manifest).expect_err("gpui-pre must be rejected");
    assert!(error.contains("gpui-pre"), "unexpected error: {error}");
}

#[test]
fn upgraded_lock_is_accepted() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.1.0"

[[package]]
name = "gpui-fps"
version = "1.1.0"

[[package]]
name = "gpui-base"
version = "1.2.0"

[[package]]
name = "gpui-component"
version = "1.2.0"

[[package]]
name = "gpui-component-macros"
version = "1.2.0"

[[package]]
name = "gpui-kit-assets"
version = "1.2.0"

[[package]]
name = "gpui-fast"
version = "0.1.25"
"#;
    check_lock(lock).expect("the 1.1/1.2 lock must pass");
}

#[test]
fn upgraded_lock_with_multiple_gpui_fast_platform_crates_is_accepted() {
    let lock = kit_lock_fixture(
        r#"
[[package]]
name = "gpui-fast-linux"
version = "0.1.25"

[[package]]
name = "gpui-fast-wgpu"
version = "0.1.25"
"#,
    );
    check_lock(&lock).expect("all gpui-fast platform crates on 0.1.25 must pass");
}

#[test]
fn pre_upgrade_lock_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "0.13.0"

[[package]]
name = "gpui-fps"
version = "0.13.0"

[[package]]
name = "gpui-base"
version = "0.13.0"

[[package]]
name = "gpui-component"
version = "0.13.0"

[[package]]
name = "gpui-component-macros"
version = "0.13.0"

[[package]]
name = "gpui-kit-assets"
version = "0.13.0"

[[package]]
name = "gpui-fast"
version = "0.1.22"

[[package]]
name = "gpui-pre"
version = "0.3.16"
"#;
    let error = check_lock(lock).expect_err("0.13 lock must be rejected");
    assert!(error.contains("gpui-pre"), "unexpected error: {error}");
}

#[test]
fn lock_with_mixed_kit_majors_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.1.0"

[[package]]
name = "gpui-fps"
version = "1.1.0"

[[package]]
name = "gpui-base"
version = "2.0.0"

[[package]]
name = "gpui-component"
version = "1.2.0"

[[package]]
name = "gpui-component-macros"
version = "1.2.0"

[[package]]
name = "gpui-kit-assets"
version = "1.2.0"

[[package]]
name = "gpui-fast"
version = "0.1.25"
"#;
    let error = check_lock(lock).expect_err("mixed Kit majors must be rejected");
    assert!(
        error.contains("should resolve to 1.x"),
        "unexpected error: {error}"
    );
}

#[test]
fn lock_with_pre_1_1_kit_version_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.1.0"

[[package]]
name = "gpui-fps"
version = "1.1.0"

[[package]]
name = "gpui-base"
version = "1.0.0"

[[package]]
name = "gpui-component"
version = "1.1.0"

[[package]]
name = "gpui-component-macros"
version = "1.1.0"

[[package]]
name = "gpui-kit-assets"
version = "1.1.0"

[[package]]
name = "gpui-fast"
version = "0.1.25"
"#;
    let error = check_lock(lock).expect_err("pre-1.1 Kit crates must be rejected");
    assert!(error.contains("1.1+"), "unexpected error: {error}");
}

#[test]
fn lock_with_duplicate_gpui_fast_versions_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.1.0"

[[package]]
name = "gpui-fps"
version = "1.1.0"

[[package]]
name = "gpui-base"
version = "1.1.0"

[[package]]
name = "gpui-component"
version = "1.1.0"

[[package]]
name = "gpui-component-macros"
version = "1.1.0"

[[package]]
name = "gpui-kit-assets"
version = "1.1.0"

[[package]]
name = "gpui-fast"
version = "0.1.25"

[[package]]
name = "gpui-fast"
version = "0.1.24"
"#;
    let error = check_lock(lock).expect_err("duplicate cores must be rejected");
    assert!(
        error.contains("multiple versions"),
        "unexpected error: {error}"
    );
}

#[test]
fn lock_with_mixed_gpui_fast_family_versions_is_rejected() {
    let lock = kit_lock_fixture(
        r#"
[[package]]
name = "gpui-fast-linux"
version = "0.1.26"
"#,
    );
    let error = check_lock(&lock).expect_err("a mismatched platform crate must be rejected");
    assert!(
        error.contains("different versions"),
        "unexpected error: {error}"
    );
}

#[test]
fn lock_with_stale_gpui_fast_platform_crate_is_rejected() {
    let lock = kit_lock_fixture(
        r#"
[[package]]
name = "gpui-fast-linux"
version = "0.1.24"
"#,
    );
    let error = check_lock(&lock).expect_err("0.1.24 must be rejected");
    assert!(error.contains("0.1.25+"), "unexpected error: {error}");
}

#[test]
fn lock_with_newer_gpui_fast_minor_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.1.0"

[[package]]
name = "gpui-fps"
version = "1.1.0"

[[package]]
name = "gpui-base"
version = "1.1.0"

[[package]]
name = "gpui-component"
version = "1.1.0"

[[package]]
name = "gpui-component-macros"
version = "1.1.0"

[[package]]
name = "gpui-kit-assets"
version = "1.1.0"

[[package]]
name = "gpui-fast"
version = "0.2.0"
"#;
    let error = check_lock(lock).expect_err("gpui-fast 0.2 is a breaking core change");
    assert!(error.contains("0.1.25+"), "unexpected error: {error}");
}

/// Recursively collect every `.rs` file under `directory`.
fn rust_files(directory: &std::path::Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => panic!("read {}: {error}", directory.display()),
        };
        for entry in entries {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn identifier_occurs(source: &str, name: &str) -> bool {
    let bytes = source.as_bytes();
    let needle = name.as_bytes();
    if needle.is_empty() || needle.len() > bytes.len() {
        return false;
    }
    let token_char = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut start = 0;
    while let Some(offset) = source[start..].find(name) {
        let index = start + offset;
        let before_ok = index == 0 || !token_char(bytes[index - 1]);
        let after = index + needle.len();
        let after_ok = after == bytes.len() || !token_char(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        start = index + needle.len();
    }
    false
}

/// Strip comments and string/char literals so dependency references in prose,
/// raw strings or character literals cannot produce false positives/negatives.
fn strip_comments_and_strings(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut output = String::with_capacity(source.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            let mut depth = 1usize;
            while index < bytes.len() && depth > 0 {
                if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
                    depth += 1;
                    index += 2;
                } else if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                    depth -= 1;
                    index += 2;
                } else {
                    if bytes[index] == b'\n' {
                        output.push('\n');
                    }
                    index += 1;
                }
            }
            continue;
        }
        if let Some(next) = skip_raw_string(bytes, index) {
            output.push_str("\"\"");
            index = next;
            continue;
        }
        if bytes[index] == b'\''
            && let Some(next) = skip_char_literal(bytes, index)
        {
            output.push_str("''");
            index = next;
            continue;
        }
        if bytes[index] == b'b'
            && bytes.get(index + 1) == Some(&b'\'')
            && let Some(next) = skip_char_literal(bytes, index + 1)
        {
            output.push_str("''");
            index = next;
            continue;
        }
        let quote_index = if bytes[index] == b'"' {
            Some(index)
        } else if bytes[index] == b'b' && bytes.get(index + 1) == Some(&b'"') {
            Some(index + 1)
        } else {
            None
        };
        if let Some(quote) = quote_index {
            let mut cursor = quote + 1;
            while cursor < bytes.len() {
                if bytes[cursor] == b'\\' {
                    cursor += 2;
                    continue;
                }
                let byte = bytes[cursor];
                cursor += 1;
                if byte == b'"' {
                    break;
                }
            }
            output.push_str("\"\"");
            index = cursor;
            continue;
        }
        let character = source[index..]
            .chars()
            .next()
            .expect("valid utf-8 boundary");
        output.push(character);
        index += character.len_utf8();
    }
    output
}

/// Whether `source` mentions the crate `name` via a path or any `use`/`extern crate`
/// form (including aliases and grouped/multiline imports).
fn mentions_crate(source: &str, name: &str) -> bool {
    let cleaned = strip_comments_and_strings(source);
    if cleaned.contains(&format!("{name}::")) {
        return true;
    }
    let mut in_import = false;
    for line in cleaned.lines() {
        let trimmed = line.trim();
        if !in_import {
            let starts_import = trimmed.starts_with("use ")
                || trimmed.starts_with("pub use ")
                || trimmed.starts_with("pub(crate) use ")
                || trimmed.starts_with("pub(super) use ")
                || trimmed.starts_with("extern crate ");
            if !starts_import {
                continue;
            }
            in_import = !trimmed.contains(';');
        }
        if identifier_occurs(trimmed, name) {
            return true;
        }
        if trimmed.contains(';') {
            in_import = false;
        }
    }
    false
}

fn assert_crate_confined_to(name: &str, owners: &[&str]) {
    let root = repo_root();
    for owner_relative in owners {
        let owner = root.join(owner_relative);
        assert!(
            mentions_crate(
                &fs::read_to_string(&owner)
                    .unwrap_or_else(|error| panic!("read {}: {error}", owner.display())),
                name
            ),
            "{owner_relative} should own the {name} dependency"
        );
    }

    let mut files = Vec::new();
    for directory in ["src", "examples", "tests"] {
        let path = root.join(directory);
        if path.is_dir() {
            files.extend(rust_files(&path));
        }
    }
    let mut offenders = Vec::new();
    for file in files {
        if owners.iter().any(|owner| root.join(owner) == file) {
            continue;
        }
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        if mentions_crate(&source, name) {
            offenders.push(file.display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "{name} must stay behind {owners:?}; leaked into: {offenders:#?}"
    );
}

#[test]
fn dependency_scanner_handles_literals_comments_and_multiline_imports() {
    let harmless = r##"
        let raw = r#"url::Url and axum::Router"#;
        let byte_raw = br#"webhook::send"#;
        let ch = '"';
        let byte_ch = b'"';
        /* outer /* nested axum:: */ still comment url:: */
        // ureq::Agent in line comment
        let text = "resvg::render";
    "##;
    assert!(!mentions_crate(harmless, "url"));
    assert!(!mentions_crate(harmless, "axum"));
    assert!(!mentions_crate(harmless, "webhook"));
    assert!(!mentions_crate(harmless, "resvg"));
    assert!(!mentions_crate(harmless, "ureq"));

    let grouped = "use foo::{\n    Bar,\n    url::Url,\n};\n";
    assert!(mentions_crate(grouped, "url"));
    let alias = "use tokio as runtime;\n";
    assert!(mentions_crate(alias, "tokio"));
    let serde_json_only = "fn f() { let _ = serde_json::json!({}); }\n";
    assert!(!mentions_crate(serde_json_only, "serde"));
    let serde_path = "fn f<T: serde::Serialize>() {}\n";
    assert!(mentions_crate(serde_path, "serde"));
}

#[test]
fn runtime_dependencies_stay_in_their_owned_modules() {
    assert_crate_confined_to("ureq", &["src/webhook.rs"]);
    assert_crate_confined_to("axum", &["src/test_service.rs"]);
    assert_crate_confined_to("tokio", &["src/test_service.rs"]);
    assert_crate_confined_to("resvg", &["src/overlay.rs"]);
    assert_crate_confined_to("url", &["src/settings.rs"]);
    assert_crate_confined_to("base64", &["src/webhook.rs", "src/test_service.rs"]);
    assert_crate_confined_to("serde", &["src/domain/scan.rs", "src/settings.rs"]);
}

#[test]
fn dependencies_keep_reviewed_features_and_versions() {
    let manifest = read_repo_file("Cargo.toml");
    let ureq = dependency_table(&manifest, "ureq").expect("ureq dependency table");
    assert!(
        ureq.contains("default-features = false") && ureq.contains("\"rustls\""),
        "ureq must disable default features and only keep rustls"
    );
    for forbidden in ["\"gzip\"", "\"native-tls\"", "\"socks-proxy\""] {
        assert!(
            !ureq.contains(forbidden),
            "ureq must not enable {forbidden}"
        );
    }

    let axum = dependency_table(&manifest, "axum").expect("axum dependency table");
    assert!(
        axum.contains("default-features = false")
            && axum.contains("\"http1\"")
            && axum.contains("\"tokio\""),
        "axum must only enable http1 + tokio"
    );
    for forbidden in ["\"json\"", "\"form\"", "\"ws\"", "\"multipart\""] {
        assert!(
            !axum.contains(forbidden),
            "axum must not enable {forbidden}"
        );
    }

    let tokio = dependency_table(&manifest, "tokio").expect("tokio dependency table");
    assert!(
        tokio.contains("default-features = false"),
        "tokio must disable default features"
    );
    for forbidden in ["\"full\"", "\"rt-multi-thread\"", "\"process\""] {
        assert!(
            !tokio.contains(forbidden),
            "tokio must not enable {forbidden}"
        );
    }

    let resvg = dependency_table(&manifest, "resvg").expect("resvg dependency table");
    assert!(
        resvg.contains("default-features = false")
            && resvg.contains("\"text\"")
            && resvg.contains("\"system-fonts\""),
        "resvg must only enable text + system-fonts"
    );

    let url = dependency_table(&manifest, "url").expect("url dependency table");
    assert!(url.contains("version = \"2\""), "url should stay on 2.x");
    let base64 = dependency_table(&manifest, "base64").expect("base64 dependency table");
    assert!(
        base64.contains("version = \"0.23\""),
        "base64 should stay on the reviewed 0.23 line"
    );
}

#[test]
fn self_update_is_confined_to_the_update_module() {
    assert_crate_confined_to("self_update", &["src/update.rs"]);
}

#[test]
fn nokhwa_stays_inside_the_capture_module() {
    let root = repo_root();
    for file in rust_files(&root.join("src")) {
        let relative = file
            .strip_prefix(&root)
            .expect("source file under repo root")
            .to_string_lossy()
            .replace('\\', "/");
        if relative.starts_with("src/capture/") {
            continue;
        }
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        assert!(
            !mentions_crate(&source, "nokhwa"),
            "{relative}: nokhwa must stay inside src/capture"
        );
    }
}

#[test]
fn domain_does_not_depend_on_hardware_or_ui_crates() {
    let root = repo_root();
    for file in rust_files(&root.join("src/domain")) {
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        for crate_name in ["nokhwa", "gpui_kit", "gpui_fps"] {
            assert!(
                !mentions_crate(&source, crate_name),
                "{}: domain must not depend on {crate_name}",
                file.display()
            );
        }
    }
}

/// Read a string field from `[package]` without pulling in a TOML parser.
fn manifest_package_field<'a>(manifest: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key} = \"");
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package && let Some(rest) = line.strip_prefix(prefix.as_str()) {
            return rest.split('"').next();
        }
    }
    None
}

/// Read `[package] version` from a Cargo manifest without pulling in a TOML parser.
fn manifest_version(manifest: &str) -> &str {
    manifest_package_field(manifest, "version").expect("manifest [package] has no literal version")
}

/// True when `[patch.crates-io]` maps exactly `package` to `path`.
fn patch_entry_is_path(manifest: &str, package: &str, path: &str) -> bool {
    let mut in_patch = false;
    let expected_path = format!("path = \"{path}\"");
    for line in manifest.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_patch = line == "[patch.crates-io]";
            continue;
        }
        if !in_patch {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() == package && value.contains(&expected_path) {
            return true;
        }
    }
    false
}

/// True when `[patch.crates-io]` maps exactly `nokhwa` to the vendored copy.
fn patches_nokhwa_to_vendor(manifest: &str) -> bool {
    patch_entry_is_path(manifest, "nokhwa", "vendor/nokhwa")
}

/// Return the brace-balanced body of `fn <name>(...)` from cleaned source.
fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
    let needle = format!("fn {name}(");
    let start = source
        .find(&needle)
        .unwrap_or_else(|| panic!("function {name} not found"));
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("function {name} has no body"));
    let mut depth = 0usize;
    for (offset, character) in source[open..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[open..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("function {name} has unbalanced braces");
}

#[test]
fn vendor_patch_detection_ignores_comments() {
    assert!(patches_nokhwa_to_vendor(
        "[patch.crates-io]\nnokhwa = { path = \"vendor/nokhwa\" }\n"
    ));
    assert!(!patches_nokhwa_to_vendor(
        "# see vendor/nokhwa/README.cam4u.md\n[dependencies]\nnokhwa = \"0.10\"\n"
    ));
}

#[test]
fn nokhwa_bindings_patch_line_does_not_satisfy_nokhwa_patch() {
    let manifest =
        "[patch.crates-io]\nnokhwa-bindings-linux = { path = \"vendor/nokhwa-bindings-linux\" }\n";
    assert!(
        !patches_nokhwa_to_vendor(manifest),
        "nokhwa-bindings-linux must not be treated as the nokhwa patch"
    );
    assert!(
        patch_entry_is_path(
            manifest,
            "nokhwa-bindings-linux",
            "vendor/nokhwa-bindings-linux"
        ),
        "the exact bindings-linux package key must be detected"
    );
}

#[test]
fn vendor_patch_detection_requires_exact_package_keys() {
    assert!(patch_entry_is_path(
        "[patch.crates-io]\nnokhwa = { path = \"vendor/nokhwa\" }\n",
        "nokhwa",
        "vendor/nokhwa"
    ));
    assert!(patch_entry_is_path(
        "[patch.crates-io]\nnokhwa-bindings-linux = { path = \"vendor/nokhwa-bindings-linux\" }\n",
        "nokhwa-bindings-linux",
        "vendor/nokhwa-bindings-linux"
    ));
    assert!(!patch_entry_is_path(
        "[patch.crates-io]\nnokhwa-bindings-linux = { path = \"vendor/nokhwa-bindings-linux\" }\n",
        "nokhwa",
        "vendor/nokhwa"
    ));
    assert!(!patch_entry_is_path(
        "[patch.crates-io]\nnokhwa = { path = \"vendor/nokhwa-bindings-linux\" }\n",
        "nokhwa",
        "vendor/nokhwa"
    ));
}

#[test]
fn vendored_nokhwa_matches_the_locked_version() {
    let manifest = read_repo_file("Cargo.toml");
    assert!(
        patches_nokhwa_to_vendor(&manifest),
        "the macOS frame-rate fix must stay applied through the vendored patch"
    );

    let vendor = read_repo_file("vendor/nokhwa/Cargo.toml");
    let vendored = manifest_version(&vendor);
    let lock = read_repo_file("Cargo.lock");
    let packages = lock_packages(&lock);
    let locked = single_version(&packages, "nokhwa").expect("nokhwa is locked");
    assert_eq!(
        vendored, locked,
        "vendor/nokhwa drifted from Cargo.lock; re-vendor the exact upstream version"
    );

    let blocks = lock_package_blocks(&lock, "nokhwa");
    assert_eq!(blocks.len(), 1, "nokhwa must appear once in Cargo.lock");
    assert!(
        lock_value(blocks[0], "source").is_none(),
        "patched nokhwa must resolve from the local path, not a registry source"
    );
    assert!(
        lock_value(blocks[0], "checksum").is_none(),
        "patched nokhwa must not carry a registry checksum"
    );

    // The patch is only justified by the AVFoundation frame-rate filter fix.
    let backend = read_repo_file("vendor/nokhwa/src/backends/capture/avfoundation.rs");
    assert!(
        backend.contains("x.format() == fourcc"),
        "the vendored AVFoundation filter fix is missing"
    );
}

#[test]
fn vendored_gpui_fast_matches_the_locked_version() {
    let manifest = read_repo_file("Cargo.toml");
    assert!(
        patch_entry_is_path(&manifest, "gpui-fast", "vendor/gpui-fast"),
        "the gpui-fast path-cache memory fix must stay applied through the exact vendor patch key"
    );

    let vendor = read_repo_file("vendor/gpui-fast/Cargo.toml");
    let vendored = manifest_version(&vendor);
    assert_eq!(
        manifest_package_field(&vendor, "license"),
        Some("Apache-2.0"),
        "vendored gpui-fast must keep its Apache-2.0 license declaration"
    );
    let license_path = repo_root().join("vendor/gpui-fast/LICENSE");
    let license = fs::read_to_string(&license_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", license_path.display()));
    assert!(
        license.contains("Apache License") && license.contains("Version 2.0"),
        "vendored gpui-fast must ship its upstream Apache-2.0 LICENSE"
    );

    let lock = read_repo_file("Cargo.lock");
    let packages = lock_packages(&lock);
    let locked = single_version(&packages, "gpui-fast").expect("gpui-fast is locked");
    assert_eq!(
        vendored, locked,
        "vendor/gpui-fast drifted from Cargo.lock; re-vendor the exact upstream version"
    );
    assert_eq!(
        locked, "0.1.25",
        "the vendored patch targets upstream 0.1.25"
    );

    let blocks = lock_package_blocks(&lock, "gpui-fast");
    assert_eq!(blocks.len(), 1, "gpui-fast must appear once in Cargo.lock");
    assert!(
        lock_value(blocks[0], "source").is_none(),
        "patched gpui-fast must resolve from the local path, not a registry source"
    );
    assert!(
        lock_value(blocks[0], "checksum").is_none(),
        "patched gpui-fast must not carry a registry checksum"
    );

    // The patch bounds both the entry count and retained bytes per generation,
    // and counts the curves referenced by the BINNED cache key as well.
    let source = read_repo_file("vendor/gpui-fast/src/fast/path_cache.rs");
    let code = strip_comments_and_strings(&source);
    assert!(
        code.contains("const KEPT: usize = 128;"),
        "vendored path cache must cap the number of retained shapes per generation"
    );
    assert!(
        code.contains("const KEPT_BYTES: usize = 256 * 1024;"),
        "vendored path cache must cap retained shape bytes per generation"
    );
    let bin = function_body(&code, "bin");
    assert!(
        bin.contains("std::mem::size_of_val(&*key.0.0)"),
        "BINNED cache must count the curves held by its key"
    );
    assert!(
        source.contains("Modified by cam4u"),
        "vendored path_cache.rs must record the cam4u modification"
    );

    let readme = read_repo_file("vendor/gpui-fast/README.cam4u.md");
    for expected in ["path_cache.rs", "KEPT_BYTES", "BINNED", "Apache-2.0"] {
        assert!(
            readme.contains(expected),
            "vendor README.cam4u.md must document {expected}"
        );
    }
}

#[test]
fn vendored_nokhwa_bindings_linux_matches_the_locked_version() {
    let manifest = read_repo_file("Cargo.toml");
    assert!(
        patch_entry_is_path(
            &manifest,
            "nokhwa-bindings-linux",
            "vendor/nokhwa-bindings-linux"
        ),
        "the V4L2 bytesused fix must stay applied through the exact vendor patch key"
    );

    let vendor = read_repo_file("vendor/nokhwa-bindings-linux/Cargo.toml");
    let vendored = manifest_version(&vendor);
    assert_eq!(
        manifest_package_field(&vendor, "license"),
        Some("Apache-2.0"),
        "vendored nokhwa-bindings-linux must keep its Apache-2.0 license declaration"
    );
    let license_path = repo_root().join("vendor/nokhwa-bindings-linux/LICENSE");
    let license = fs::read_to_string(&license_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", license_path.display()));
    assert!(
        license.contains("Apache License") && license.contains("Version 2.0"),
        "vendored nokhwa-bindings-linux must ship its upstream Apache-2.0 LICENSE"
    );
    let lock = read_repo_file("Cargo.lock");
    let packages = lock_packages(&lock);
    let locked = single_version(&packages, "nokhwa-bindings-linux")
        .expect("nokhwa-bindings-linux is locked");
    assert_eq!(
        vendored, locked,
        "vendor/nokhwa-bindings-linux drifted from Cargo.lock; re-vendor the exact upstream version"
    );
    assert_eq!(locked, "0.1.4", "the vendored patch targets upstream 0.1.4");

    let blocks = lock_package_blocks(&lock, "nokhwa-bindings-linux");
    assert_eq!(
        blocks.len(),
        1,
        "nokhwa-bindings-linux must appear once in Cargo.lock"
    );
    assert!(
        lock_value(blocks[0], "source").is_none(),
        "patched nokhwa-bindings-linux must resolve from the local path"
    );
    assert!(
        lock_value(blocks[0], "checksum").is_none(),
        "patched nokhwa-bindings-linux must not carry a registry checksum"
    );

    // Scope function checks to the Linux `mod internal`, otherwise the
    // non-Linux `todo!()` stubs would match the same function names.
    let raw = read_repo_file("vendor/nokhwa-bindings-linux/src/lib.rs");
    let linux_source = raw
        .split_once("#[cfg(not(target_os = \"linux\"))]")
        .map(|(linux, _)| linux)
        .expect("vendor bindings must have a non-Linux fallback module marker");
    let source = strip_comments_and_strings(linux_source);
    for function in ["frame", "frame_raw"] {
        let body = function_body(&source, function);
        assert!(
            body.contains("truncate_to_bytesused(data, meta.bytesused)"),
            "{function}() must truncate V4L2 frames to bytesused"
        );
    }

    let clamp = function_body(&source, "truncate_to_bytesused");
    assert!(
        clamp.contains("usize::try_from(bytesused)"),
        "truncate_to_bytesused must convert bytesused with bounds checks"
    );
    assert!(
        clamp.contains(".min(data.len())"),
        "truncate_to_bytesused must clamp bytesused to the actual data length"
    );
    assert!(
        clamp.contains("&data[..len]"),
        "truncate_to_bytesused must slice only the clamped prefix"
    );

    let readme = read_repo_file("vendor/nokhwa-bindings-linux/README.cam4u.md");
    for expected in [
        "bytesused",
        "truncate_to_bytesused",
        "no-arena-buffer",
        "Stream",
        "Apache-2.0",
    ] {
        assert!(
            readme.contains(expected),
            "vendor README.cam4u.md must document {expected}"
        );
    }
}

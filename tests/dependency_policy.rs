//! 依赖策略检查：把 GPUI 技术栈的升级约束固化成测试。
//!
//! 这些检查不需要硬件或 UI，也不会启动应用：
//! - `gpui-kit` / `gpui-fps` 只跟随 1.0 的补丁版本；
//! - 两者都固定使用 `gpui-fast` 后端，不能悄悄切回默认后端；
//! - 已解析的 Kit crate 必须属于同一个 1.0.x 版本；
//! - gpui-fast 系列必须同为 0.1.23+，且不能出现同名多版本（重复核心）。
//!
//! 迁移到 1.0 之前（0.13 + gpui-pre）这些测试会失败；升级后通过。
//! 解析函数另外用 fixture 覆盖“旧版本被拒绝”的红灯路径和“1.0 被接受”的绿灯路径。
//!
//! 边界：校验本包的 Cargo.toml、已解析的 Cargo.lock、`src/**` 的依赖收敛
//! （`self_update` 只能在 `src/update.rs`）以及 `vendor/` 补丁版本。
//! 其它 crate（含 `[dev-dependencies]`）通过 feature 合并重新启用 `gpui-pre`
//! 时，官方 gpui 已经是 lock 里的可选依赖，lock 不会变化，这里也发现不了；
//! 需要时用 `cargo tree -i gpui` 做人工核对。

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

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

/// 构造一段最小可用的 1.0 lock：六个 Kit crate + gpui-fast 0.1.23，再追加 `extra`。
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
            "[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\n\n"
        ));
    }
    lock.push_str("[[package]]\nname = \"gpui-fast\"\nversion = \"0.1.23\"\n\n");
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
        if requirement != "~1.0" {
            return Err(format!(
                "{name} should track the 1.0 patch line with \"~1.0\", got {requirement:?}"
            ));
        }
        check_backend(table, name)?;
    }

    Ok(())
}

fn check_lock(lock: &str) -> Result<(), String> {
    let packages = lock_packages(lock);

    // 1.0 已用官方 gpui 取代 gpui-pre 快照；出现该包说明有人加回了 0.13 依赖。
    if packages.contains_key("gpui-pre") {
        return Err("Cargo.lock still contains the pre-1.0 gpui-pre snapshot core".to_string());
    }

    // Kit 同族 crate 必须同属一个 1.0.x 版本。
    // 名单按 gpui-kit 1.0 facade 的组成固定；上游新增 crate 时需要同步更新。
    let mut kit_minor: Option<(u32, u32)> = None;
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
        match kit_minor {
            Some(expected) if expected != (major, minor) => {
                return Err(format!(
                    "Kit crates resolved to different 1.x minors: {}.{} and {version}",
                    expected.0, expected.1
                ));
            }
            Some(_) => {}
            None => kit_minor = Some((major, minor)),
        }
    }

    // gpui-fast 全家桶同版本发布，必须都在 0.1.23+，且不能混入旧版。
    let mut fast_version: Option<&str> = None;
    for name in packages.keys().filter(|name| name.starts_with("gpui-fast")) {
        let version = single_version(&packages, name)?;
        let (major, minor, patch) = version_parts(version)?;
        if (major, minor) != (0, 1) || patch < 23 {
            return Err(format!(
                "{name} should be on gpui-fast 0.1.23+, got {version}"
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
gpui-kit = { version = "~1.0", default-features = false, features = [
    "gpui-fast",
] }
gpui-fps = { version = "~1.0", default-features = false, features = ["gpui-fast"] }
"#;
    check_manifest(manifest).expect("the 1.0 manifest must pass");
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
gpui-kit = { version = "~1.0", default-features = false, features = ["gpui-fast"] }
gpui-fps = { version = "~1.0", features = ["gpui-fast"] }
"#;
    let error = check_manifest(manifest).expect_err("gpui-fps defaults must be rejected");
    assert!(error.contains("gpui-fps"), "unexpected error: {error}");
}

#[test]
fn fps_dependency_must_not_enable_the_snapshot_backend() {
    let manifest = r#"
[dependencies]
gpui-kit = { version = "~1.0", default-features = false, features = ["gpui-fast"] }
gpui-fps = { version = "~1.0", default-features = false, features = ["gpui-fast", "gpui-pre"] }
"#;
    let error = check_manifest(manifest).expect_err("gpui-fps gpui-pre must be rejected");
    assert!(error.contains("gpui-fps"), "unexpected error: {error}");
    assert!(error.contains("gpui-pre"), "unexpected error: {error}");
}

#[test]
fn manifest_with_snapshot_backend_is_rejected() {
    let manifest = r#"
[dependencies]
gpui-kit = { version = "~1.0", default-features = false, features = [
    "gpui-pre",
] }
gpui-fps = { version = "~1.0", default-features = false, features = ["gpui-fast"] }
"#;
    let error = check_manifest(manifest).expect_err("gpui-pre must be rejected");
    assert!(error.contains("gpui-pre"), "unexpected error: {error}");
}

#[test]
fn upgraded_lock_is_accepted() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.0.0"

[[package]]
name = "gpui-fps"
version = "1.0.0"

[[package]]
name = "gpui-base"
version = "1.0.0"

[[package]]
name = "gpui-component"
version = "1.0.0"

[[package]]
name = "gpui-component-macros"
version = "1.0.0"

[[package]]
name = "gpui-kit-assets"
version = "1.0.0"

[[package]]
name = "gpui-fast"
version = "0.1.23"
"#;
    check_lock(lock).expect("the 1.0 lock must pass");
}

#[test]
fn upgraded_lock_with_multiple_gpui_fast_platform_crates_is_accepted() {
    let lock = kit_lock_fixture(
        r#"
[[package]]
name = "gpui-fast-linux"
version = "0.1.23"

[[package]]
name = "gpui-fast-wgpu"
version = "0.1.23"
"#,
    );
    check_lock(&lock).expect("all gpui-fast platform crates on 0.1.23 must pass");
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
fn lock_with_mixed_kit_versions_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.0.0"

[[package]]
name = "gpui-fps"
version = "1.0.0"

[[package]]
name = "gpui-base"
version = "1.1.0"

[[package]]
name = "gpui-component"
version = "1.0.0"

[[package]]
name = "gpui-component-macros"
version = "1.0.0"

[[package]]
name = "gpui-kit-assets"
version = "1.0.0"

[[package]]
name = "gpui-fast"
version = "0.1.23"
"#;
    let error = check_lock(lock).expect_err("mixed Kit minors must be rejected");
    assert!(
        error.contains("different 1.x minors"),
        "unexpected error: {error}"
    );
}

#[test]
fn lock_with_duplicate_gpui_fast_versions_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.0.0"

[[package]]
name = "gpui-fps"
version = "1.0.0"

[[package]]
name = "gpui-base"
version = "1.0.0"

[[package]]
name = "gpui-component"
version = "1.0.0"

[[package]]
name = "gpui-component-macros"
version = "1.0.0"

[[package]]
name = "gpui-kit-assets"
version = "1.0.0"

[[package]]
name = "gpui-fast"
version = "0.1.23"

[[package]]
name = "gpui-fast"
version = "0.1.22"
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
version = "0.1.24"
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
version = "0.1.22"
"#,
    );
    let error = check_lock(&lock).expect_err("0.1.22 must be rejected");
    assert!(error.contains("0.1.23+"), "unexpected error: {error}");
}

#[test]
fn lock_with_newer_gpui_fast_minor_is_rejected() {
    let lock = r#"
[[package]]
name = "gpui-kit"
version = "1.0.0"

[[package]]
name = "gpui-fps"
version = "1.0.0"

[[package]]
name = "gpui-base"
version = "1.0.0"

[[package]]
name = "gpui-component"
version = "1.0.0"

[[package]]
name = "gpui-component-macros"
version = "1.0.0"

[[package]]
name = "gpui-kit-assets"
version = "1.0.0"

[[package]]
name = "gpui-fast"
version = "0.2.0"
"#;
    let error = check_lock(lock).expect_err("gpui-fast 0.2 is a breaking core change");
    assert!(error.contains("0.1.23+"), "unexpected error: {error}");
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

#[test]
fn self_update_is_confined_to_the_update_module() {
    let root = repo_root();
    let update_module = root.join("src/update.rs");
    assert!(
        fs::read_to_string(&update_module)
            .expect("read src/update.rs")
            .contains("self_update"),
        "the update module should own the self_update dependency"
    );

    let mut offenders = Vec::new();
    for file in rust_files(&root.join("src")) {
        if file == update_module {
            continue;
        }
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        if source.contains("self_update::") {
            offenders.push(file.display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "self_update must stay behind crate::update; leaked into: {offenders:#?}"
    );
}

/// Read `[package] version` from a Cargo manifest without pulling in a TOML parser.
fn manifest_version(manifest: &str) -> &str {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package
            && let Some(rest) = line.strip_prefix("version = \"")
            && let Some(version) = rest.split('"').next()
        {
            return version;
        }
    }
    panic!("manifest [package] has no literal version");
}

/// True when `[patch.crates-io]` maps `nokhwa` to the vendored copy.
fn patches_nokhwa_to_vendor(manifest: &str) -> bool {
    let mut in_patch = false;
    for line in manifest.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_patch = line == "[patch.crates-io]";
            continue;
        }
        if in_patch && line.starts_with("nokhwa") && line.contains("vendor/nokhwa") {
            return true;
        }
    }
    false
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

    // The patch is only justified by the AVFoundation frame-rate filter fix.
    let backend = read_repo_file("vendor/nokhwa/src/backends/capture/avfoundation.rs");
    assert!(
        backend.contains("x.format() == fourcc"),
        "the vendored AVFoundation filter fix is missing"
    );
}

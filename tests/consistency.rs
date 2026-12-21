//! Repository consistency checks that do not need hardware or UI.
//!
//! These are fitness functions for invariants that are otherwise only documented:
//! - `locales/en/` and `locales/zh-CN/` expose the same key tree;
//! - every literal `t!("...")` key used by the code exists in the locale files;
//! - test fixtures referenced by the suite exist on disk;
//! - every literal `CAM4U_*` environment variable name used in production `src/`
//!   code (including compile-time `option_env!` names) is documented in `README.md`;
//! - `README.md`'s architecture section lists every top-level module in `src/lib.rs`;
//! - module dependencies follow the layering documented in `src/lib.rs`.
//!
//! Locale files are split by language directory and domain
//! (`locales/en/control.en.yml`, ...), so the checks merge every file in a
//! language directory before comparing keys.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use cam4u::domain::control::ControlId;
use cam4u::i18n::Language;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct LocaleKeys {
    all: BTreeSet<String>,
    /// Keys that are actual strings; section headers (`sidebar:`) are mappings.
    leaves: BTreeSet<String>,
}

/// Parse the flat dotted key tree from one YAML file in `locales/<locale>/`.
///
/// The files only contain nested mappings, so indentation is enough: a line whose
/// value is empty opens a child mapping, any other line is a leaf key.
fn locale_keys(path: &Path) -> LocaleKeys {
    let source =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut keys = LocaleKeys {
        all: BTreeSet::new(),
        leaves: BTreeSet::new(),
    };

    for (index, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let indent = line.len() - trimmed.len();
        let (key, rest) = trimmed
            .split_once(':')
            .unwrap_or_else(|| panic!("{}:{}: expected `key: value`", path.display(), index + 1));
        let key = key.trim();
        assert!(
            !key.is_empty()
                && key
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.')),
            "{}:{}: invalid key {key:?}",
            path.display(),
            index + 1
        );

        while stack
            .last()
            .is_some_and(|(parent_indent, _)| *parent_indent >= indent)
        {
            stack.pop();
        }

        let full = stack
            .iter()
            .map(|(_, parent)| parent.as_str())
            .chain(std::iter::once(key))
            .collect::<Vec<_>>()
            .join(".");
        assert!(
            keys.all.insert(full.clone()),
            "{}:{}: duplicate key {full}",
            path.display(),
            index + 1
        );

        let value = rest.trim();
        if value.is_empty() || value.starts_with('#') {
            stack.push((indent, key.to_string()));
        } else {
            keys.leaves.insert(full);
        }
    }

    keys
}

fn locale_files(directory: &Path) -> Vec<PathBuf> {
    let locale = directory
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_else(|| panic!("locale directory has no name: {}", directory.display()));
    let suffix = format!(".{locale}");
    let mut files: Vec<PathBuf> = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "yml"))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "{} contains no locale files",
        directory.display()
    );
    for file in &files {
        let stem = file
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_else(|| panic!("locale file has no stem: {}", file.display()));
        assert!(
            stem.ends_with(&suffix),
            "{} must be named <domain>{suffix}.yml so rust-i18n loads it as {locale}",
            file.display()
        );
    }
    files
}

/// Merge every `locales/<locale>/*.yml` file into one key tree.
fn locale_tree(directory: &Path) -> LocaleKeys {
    let mut merged = LocaleKeys {
        all: BTreeSet::new(),
        leaves: BTreeSet::new(),
    };

    for file in locale_files(directory) {
        let keys = locale_keys(&file);
        for key in keys.all {
            assert!(
                merged.all.insert(key.clone()),
                "duplicate locale key {key} in {}",
                file.display()
            );
        }
        merged.leaves.extend(keys.leaves);
    }

    merged
}

/// Collect literal keys from `t!("...")`; dynamic `t!(key)` calls, comments and
/// other string/char literals are skipped.
fn literal_t_keys(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut keys = Vec::new();
    let mut index = 0;

    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
            }
            b'r' | b'b' => {
                if let Some(next) = skip_raw_string(bytes, index) {
                    index = next;
                } else {
                    index += 1;
                }
            }
            b'\'' => {
                if let Some(next) = skip_char_literal(bytes, index) {
                    index = next;
                } else {
                    index += 1;
                }
            }
            b'"' => {
                index += 1;
                while index < bytes.len() {
                    match bytes[index] {
                        b'\\' => index += 2,
                        b'"' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
            }
            b't' if bytes.get(index + 1) == Some(&b'!')
                && (index == 0
                    || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_')) =>
            {
                let mut open = index + 2;
                while open < bytes.len() && bytes[open].is_ascii_whitespace() {
                    open += 1;
                }
                if bytes.get(open) != Some(&b'(') {
                    index += 1;
                    continue;
                }

                let mut start = open + 1;
                while start < bytes.len() && bytes[start].is_ascii_whitespace() {
                    start += 1;
                }
                if start >= bytes.len() || bytes[start] != b'"' {
                    index += 1;
                    continue;
                }

                let content_start = start + 1;
                let mut end = content_start;
                let mut escaped = false;
                while end < bytes.len() {
                    match bytes[end] {
                        b'\\' => {
                            escaped = true;
                            end += 2;
                        }
                        b'"' => break,
                        _ => end += 1,
                    }
                }
                if end < bytes.len() {
                    if !escaped {
                        keys.push(source[content_start..end].to_string());
                    }
                    index = end + 1;
                    continue;
                }
                index += 1;
            }
            _ => index += 1,
        }
    }

    keys
}

/// Skip `r"..."`, `r#"..."#`, `br"..."`, etc.; returns the byte after the terminator.
fn skip_raw_string(bytes: &[u8], index: usize) -> Option<usize> {
    let mut cursor = index;
    if bytes[cursor] == b'b' {
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'r') {
        return None;
    }
    cursor += 1;

    let mut hashes = 0;
    while bytes.get(cursor) == Some(&b'#') {
        hashes += 1;
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'"') {
        return None;
    }
    cursor += 1;

    while cursor < bytes.len() {
        if bytes[cursor] == b'"' {
            let mut after = cursor + 1;
            let mut count = 0;
            while count < hashes && bytes.get(after) == Some(&b'#') {
                count += 1;
                after += 1;
            }
            if count == hashes {
                return Some(after);
            }
        }
        cursor += 1;
    }
    Some(bytes.len())
}

/// Skip `'x'`, `'\n'`, `'\''`, `b'"'`, etc.; lifetimes (`'a`) are left alone.
fn skip_char_literal(bytes: &[u8], index: usize) -> Option<usize> {
    let mut cursor = index + 1;
    if cursor >= bytes.len() {
        return None;
    }

    if bytes[cursor] == b'\\' {
        cursor += 1;
        while cursor < bytes.len() && cursor < index + 16 {
            if bytes[cursor] == b'\'' {
                return Some(cursor + 1);
            }
            cursor += 1;
        }
        return None;
    }

    if bytes.get(cursor + 1) == Some(&b'\'') {
        return Some(cursor + 2);
    }
    None
}

/// Skip a normal `"..."` string starting at `quote`; returns the byte after it.
fn skip_normal_string(bytes: &[u8], quote: usize) -> usize {
    let mut cursor = quote + 1;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => cursor = (cursor + 2).min(bytes.len()),
            b'"' => return cursor + 1,
            _ => cursor += 1,
        }
    }
    bytes.len()
}

/// Skip a brace-balanced block starting at `open`, respecting comments and literals.
fn skip_rust_block(bytes: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut index = open;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                let mut comment_depth = 1usize;
                while index < bytes.len() && comment_depth > 0 {
                    if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
                        comment_depth += 1;
                        index += 2;
                    } else if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                        comment_depth -= 1;
                        index += 2;
                    } else {
                        index += 1;
                    }
                }
            }
            b'r' | b'b' => {
                if let Some(next) = skip_raw_string(bytes, index) {
                    index = next;
                } else if bytes[index] == b'b' && bytes.get(index + 1) == Some(&b'"') {
                    index = skip_normal_string(bytes, index + 1);
                } else {
                    index += 1;
                }
            }
            b'\'' => {
                if let Some(next) = skip_char_literal(bytes, index) {
                    index = next;
                } else {
                    index += 1;
                }
            }
            b'"' => index = skip_normal_string(bytes, index),
            b'{' => {
                depth += 1;
                index += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                index += 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => index += 1,
        }
    }
    bytes.len()
}

/// Remove `#[cfg(test)]` items so test-only env vars are not required in README.
fn strip_cfg_test_items(source: &str) -> String {
    const MARKER: &str = "#[cfg(test)]";
    let bytes = source.as_bytes();
    let mut output = String::with_capacity(source.len());
    let mut index = 0;
    while let Some(offset) = source[index..].find(MARKER) {
        let marker_start = index + offset;
        output.push_str(&source[index..marker_start]);
        let after = marker_start + MARKER.len();
        let mut cursor = after;
        let mut end = bytes.len();
        while cursor < bytes.len() {
            match bytes[cursor] {
                b'{' => {
                    end = skip_rust_block(bytes, cursor);
                    break;
                }
                b';' => {
                    end = cursor + 1;
                    break;
                }
                _ => cursor += 1,
            }
        }
        output.push(' ');
        index = end;
    }
    output.push_str(&source[index..]);
    output
}

/// Collect `CAM4U_*` tokens from a text fragment into `names`.
fn collect_cam4u_names(text: &str, names: &mut BTreeSet<String>) {
    let bytes = text.as_bytes();
    let token_char = |byte: u8| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_';
    let mut search = 0;
    while let Some(offset) = text[search..].find("CAM4U_") {
        let start = search + offset;
        let before_ok = start == 0 || !token_char(bytes[start - 1]);
        let mut end = start + "CAM4U_".len();
        while end < bytes.len() && token_char(bytes[end]) {
            end += 1;
        }
        let after_ok = end == bytes.len() || !token_char(bytes[end]);
        if before_ok && after_ok && end > start + "CAM4U_".len() {
            names.insert(text[start..end].to_string());
        }
        search = end.max(start + 1);
    }
}

/// Collect `CAM4U_*` names appearing inside string literals, skipping comments,
/// raw strings and character literals.
fn literal_cam4u_env_names(source: &str) -> BTreeSet<String> {
    let bytes = source.as_bytes();
    let mut names = BTreeSet::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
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
                        index += 1;
                    }
                }
            }
            b'r' | b'b' => {
                if let Some(next) = skip_raw_string(bytes, index) {
                    index = next;
                } else if bytes[index] == b'b' && bytes.get(index + 1) == Some(&b'"') {
                    let start = index + 2;
                    let end = skip_normal_string(bytes, index + 1);
                    if end > start && bytes.get(end - 1) == Some(&b'"') {
                        collect_cam4u_names(&source[start..end - 1], &mut names);
                    }
                    index = end;
                } else {
                    index += 1;
                }
            }
            b'\'' => {
                if let Some(next) = skip_char_literal(bytes, index) {
                    index = next;
                } else {
                    index += 1;
                }
            }
            b'"' => {
                let start = index + 1;
                let end = skip_normal_string(bytes, index);
                if end > start && bytes.get(end - 1) == Some(&b'"') {
                    collect_cam4u_names(&source[start..end - 1], &mut names);
                }
                index = end;
            }
            _ => index += 1,
        }
    }
    names
}

fn rust_files(directory: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .flatten()
    {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            output.push(path);
        }
    }
}

fn lib_modules(root: &Path) -> BTreeSet<String> {
    let lib = fs::read_to_string(root.join("src/lib.rs")).expect("read src/lib.rs");
    lib.lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line
                .strip_prefix("pub(crate) mod ")
                .or_else(|| line.strip_prefix("pub mod "))
                .or_else(|| line.strip_prefix("mod "))?;
            rest.strip_suffix(';')
                .map(|module| module.trim().to_string())
        })
        .collect()
}

fn module_files(root: &Path, module: &str) -> Vec<PathBuf> {
    let directory = root.join("src").join(module);
    let mut files = Vec::new();
    if directory.is_dir() {
        rust_files(&directory, &mut files);
    } else {
        let file = root.join("src").join(format!("{module}.rs"));
        if file.is_file() {
            files.push(file);
        }
    }
    files
}

/// Collect `crate::<module>` references from source text, including grouped imports.
/// Doc comments count too: linking a lower layer to an upper one is also a smell.
fn crate_dependencies(source: &str) -> BTreeSet<String> {
    let mut dependencies = BTreeSet::new();
    let mut rest = source;

    while let Some(offset) = rest.find("crate::") {
        let after = &rest[offset + "crate::".len()..];
        let trimmed = after.trim_start();

        if let Some(group) = trimmed.strip_prefix('{') {
            for part in split_top_level(group) {
                if let Some(module) = first_module(part) {
                    dependencies.insert(module);
                }
            }
        } else if let Some(module) = first_module(trimmed) {
            dependencies.insert(module);
        }

        rest = after;
    }

    dependencies
}

fn first_module(segment: &str) -> Option<String> {
    let segment = segment.trim();
    let module: String = segment
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    (!module.is_empty() && !matches!(module.as_str(), "self" | "super" | "crate")).then_some(module)
}

/// Split a brace group at top-level commas, ignoring nested groups.
fn split_top_level(group: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut start = 0;

    for (index, ch) in group.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' if depth == 0 => {
                parts.push(&group[start..index]);
                return parts;
            }
            '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&group[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }

    parts.push(&group[start..]);
    parts
}

/// Parse the README architecture tree into full `src/...` file paths.
///
/// The tree uses four columns per nesting level (`├── ` at the top, `│   ├── `
/// below). `mod.rs` is represented by its directory and is skipped; every other
/// file is compared by full relative path, so moves and duplicate entries fail.
fn architecture_source_paths(architecture: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut inside = false;
    for line in architecture.lines() {
        if !inside {
            inside = line.trim() == "src/";
            continue;
        }
        if line.trim() == "```" {
            break;
        }
        let Some((prefix, entry)) = line.split_once("── ") else {
            continue;
        };
        let depth = prefix.chars().count() / 4 + 1;
        let token = entry.split_whitespace().next().unwrap_or_default();
        let name = token.trim_end_matches('/');
        if name.is_empty() {
            continue;
        }
        while stack.len() >= depth {
            stack.pop();
        }
        stack.push(name.to_string());
        if token.ends_with(".rs") && name != "mod.rs" {
            paths.push(format!("src/{}", stack.join("/")));
        }
    }
    paths.sort();
    paths
}

fn source_file_paths(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let mut paths: Vec<String> = files
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name != "mod.rs"))
        .map(|path| {
            path.strip_prefix(root)
                .expect("source file under the repo root")
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    paths.sort();
    paths
}

/// Top-level entries of the README tree (modules plus crate roots).
fn architecture_top_entries(architecture: &str) -> BTreeSet<&str> {
    architecture
        .lines()
        .filter_map(|line| {
            let entry = line
                .strip_prefix("├── ")
                .or_else(|| line.strip_prefix("└── "))?;
            let token = entry.split_whitespace().next()?;
            let name = token.trim_end_matches('/').trim_end_matches(".rs");
            (!matches!(name, "lib" | "main")).then_some(name)
        })
        .collect()
}

fn readme_architecture(root: &Path) -> String {
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    readme
        .split("## 架构")
        .nth(1)
        .expect("README.md has a 架构 section")
        .split("\n## ")
        .next()
        .expect("architecture section is terminated")
        .to_string()
}

#[test]
fn locale_files_have_matching_key_trees() {
    let root = repo_root();
    let mut trees = Language::ALL.iter().map(|language| {
        (
            *language,
            locale_tree(&root.join("locales").join(language.locale())),
        )
    });
    let (reference_language, reference) = trees.next().expect("at least one language");

    for (language, tree) in trees {
        assert_eq!(
            reference.all,
            tree.all,
            "locales/{}/ and locales/{}/ must keep the same key tree",
            reference_language.locale(),
            language.locale()
        );
        assert_eq!(
            reference.leaves,
            tree.leaves,
            "locales/{}/ and locales/{}/ must keep the same string keys",
            reference_language.locale(),
            language.locale()
        );
    }
}

#[test]
fn every_language_has_a_locale_directory() {
    let root = repo_root();
    for language in Language::ALL {
        let path = root.join("locales").join(language.locale());
        assert!(
            path.is_dir(),
            "Language::{:?} has no locale directory: {}",
            language,
            path.display()
        );
        // `locale_files` also asserts that the directory is not empty and that
        // every file name carries the matching `.locale` suffix.
        let files = locale_files(&path);
        assert!(
            !files.is_empty(),
            "Language::{:?} has no locale files: {}",
            language,
            path.display()
        );
    }
}

#[test]
fn every_locale_directory_maps_to_a_language() {
    let root = repo_root();
    let directory = root.join("locales");
    let mut found = 0;
    for entry in fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
    {
        let path = entry.expect("locale entry").path();
        if !path.is_dir() {
            continue;
        }
        found += 1;
        let name = path.file_name().expect("locale dir name").to_string_lossy();
        assert!(
            Language::ALL
                .iter()
                .any(|language| language.locale() == name),
            "locales/{name}/ is loaded by rust-i18n but missing from Language::ALL"
        );
    }
    assert!(found > 0, "locales/ has no language directory");
}

#[test]
fn every_control_label_key_exists_in_both_locales() {
    let root = repo_root();
    let english = locale_tree(&root.join("locales/en"));
    let chinese = locale_tree(&root.join("locales/zh-CN"));

    for id in ControlId::ALL {
        let key = id
            .label_key()
            .unwrap_or_else(|| panic!("{id:?} is missing a label key"));
        assert!(
            english.leaves.contains(key),
            "control label key {key} missing from locales/en/"
        );
        assert!(
            chinese.leaves.contains(key),
            "control label key {key} missing from locales/zh-CN/"
        );
    }
    assert!(ControlId::Other(1).label_key().is_none());
}

#[test]
fn every_literal_translation_key_exists() {
    let root = repo_root();
    let english = locale_tree(&root.join("locales/en"));

    let mut files = Vec::new();
    for directory in ["src", "tests", "examples"] {
        rust_files(&root.join(directory), &mut files);
    }

    let mut missing = BTreeSet::new();
    for file in files {
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        for key in literal_t_keys(&source) {
            if !english.leaves.contains(&key) {
                missing.insert(key);
            }
        }
    }

    assert!(
        missing.is_empty(),
        "literal translation keys missing from locales/en/: {missing:?}"
    );
}

#[test]
fn literal_key_scanner_skips_raw_strings_chars_and_comments() {
    let source = r###"
        let json = r#"{"a":"b\"c"}"#;
        let quote = b'"';
        // t!("ignored.comment")
        t! ( "scan.all" );
    "###;

    assert_eq!(literal_t_keys(source), vec!["scan.all"]);
}

#[test]
fn referenced_test_fixtures_exist() {
    let root = repo_root();
    for relative in [
        "tests/fixtures/code128.png",
        "tests/fixtures/qr.png",
        "tests/fixtures/red_16x16.jpg",
    ] {
        let path = root.join(relative);
        let metadata = fs::metadata(&path)
            .unwrap_or_else(|error| panic!("missing test fixture {}: {error}", path.display()));
        assert!(metadata.is_file(), "{} must be a file", path.display());
        assert!(metadata.len() > 0, "{} must not be empty", path.display());
    }
}

#[test]
fn cam4u_env_scanner_ignores_comments_and_test_only_code() {
    let source = r##"
        // "CAM4U_COMMENT_ONLY"
        const A: &str = "CAM4U_RUNTIME";
        const B: Option<&str> = option_env!("CAM4U_COMPILE_TIME");
        #[cfg(test)]
        mod tests {
            fn test() { let _ = std::env::var("CAM4U_TEST_ONLY"); }
        }
        #[cfg(test)]
        fn cfg_test_fn() { let _ = "CAM4U_TEST_FN"; }
        fn helper() { let _ = "x CAM4U_RUNTIME"; }
    "##;
    let production = strip_cfg_test_items(source);
    let names = literal_cam4u_env_names(&production);
    assert_eq!(
        names,
        ["CAM4U_COMPILE_TIME", "CAM4U_RUNTIME"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
}

#[test]
fn literal_cam4u_env_names_are_documented_in_readme() {
    let root = repo_root();
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let mut documented = BTreeSet::new();
    collect_cam4u_names(&readme, &mut documented);

    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let mut used = BTreeSet::new();
    for file in files {
        let relative = file
            .strip_prefix(&root)
            .expect("source file under repo root")
            .to_string_lossy()
            .replace('\\', "/");
        if relative.ends_with("/tests.rs") || relative.contains("/tests/") {
            continue;
        }
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let production = strip_cfg_test_items(&source);
        used.extend(literal_cam4u_env_names(&production));
    }

    assert!(
        !used.is_empty(),
        "expected literal CAM4U_* env vars in src/"
    );
    let missing: Vec<_> = used.difference(&documented).cloned().collect();
    assert!(
        missing.is_empty(),
        "CAM4U_* env vars used in src/ but missing from README.md: {missing:?}"
    );
}

#[test]
fn dependency_scanner_expands_grouped_imports() {
    let source = "use crate::{app, capture, domain}; use crate::ui;";

    assert_eq!(
        crate_dependencies(source),
        ["app", "capture", "domain", "ui"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
}

#[test]
fn readme_architecture_lists_exactly_the_real_modules() {
    let root = repo_root();
    let modules = lib_modules(&root);
    assert!(!modules.is_empty(), "src/lib.rs declares no modules");

    let architecture = readme_architecture(&root);
    let documented: BTreeSet<String> = architecture_top_entries(&architecture)
        .into_iter()
        .map(str::to_string)
        .collect();

    let missing: Vec<_> = modules.difference(&documented).collect();
    let extra: Vec<_> = documented.difference(&modules).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "README.md architecture modules drifted from src/lib.rs: missing={missing:?} extra={extra:?}"
    );
}

#[test]
fn architecture_parsers_ignore_nested_entries() {
    let tree = "src/
├── main.rs
├── update.rs
├── app/
│   ├── mod.rs
│   └── update.rs
└── util.rs
";
    assert_eq!(
        architecture_top_entries(tree),
        ["app", "update", "util"].into_iter().collect()
    );
    assert_eq!(
        architecture_source_paths(tree),
        [
            "src/app/update.rs",
            "src/main.rs",
            "src/update.rs",
            "src/util.rs"
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>()
    );
}

#[test]
fn readme_architecture_lists_every_source_file() {
    let root = repo_root();
    let architecture = readme_architecture(&root);

    assert_eq!(
        architecture_source_paths(&architecture),
        source_file_paths(&root),
        "README.md architecture tree drifted from src/**/*.rs"
    );
}

#[test]
fn lib_docs_cover_every_top_level_module() {
    let root = repo_root();
    let lib = fs::read_to_string(root.join("src/lib.rs")).expect("read src/lib.rs");
    let docs: String = lib
        .lines()
        .filter_map(|line| line.trim().strip_prefix("//!").map(str::trim))
        .collect::<Vec<_>>()
        .join("\n");
    for module in lib_modules(&root) {
        let marker = format!("[`{module}`]");
        assert!(
            docs.contains(&marker),
            "src/lib.rs layering docs should describe {marker}"
        );
    }
}

#[test]
fn module_dependencies_follow_the_layering() {
    // Keep this table in sync with the intended layering in src/lib.rs. `capture`
    // composes the vision worker and platform metrics; `app` is the composition
    // root. `t!` is a compile-time cross-cutting macro, not a module edge.
    const ALLOWED: &[(&str, &[&str])] = &[
        ("domain", &["domain"]),
        (
            "capture",
            &["capture", "domain", "platform", "util", "vision"],
        ),
        ("vision", &["domain", "util", "vision"]),
        ("platform", &["domain", "platform", "util"]),
        ("ui", &["domain", "ui", "util"]),
        ("update", &["domain", "settings", "update", "util"]),
        ("settings", &["settings", "util"]),
        ("test_service", &["domain", "test_service"]),
        ("overlay", &["domain", "overlay"]),
        ("webhook", &["domain", "overlay", "settings", "webhook"]),
        (
            "app",
            &[
                "app",
                "capture",
                "domain",
                "i18n",
                "overlay",
                "platform",
                "settings",
                "test_service",
                "ui",
                "update",
                "util",
                "vision",
                "webhook",
            ],
        ),
        ("i18n", &["i18n"]),
        ("util", &["util"]),
    ];

    let root = repo_root();
    let modules = lib_modules(&root);
    let allowed: BTreeSet<&str> = ALLOWED.iter().map(|(module, _)| *module).collect();
    let declared: BTreeSet<&str> = modules.iter().map(String::as_str).collect();
    assert_eq!(
        allowed, declared,
        "ALLOWED must cover exactly the top-level modules in src/lib.rs"
    );

    let mut violations = Vec::new();

    for (module, allowed) in ALLOWED {
        let files = module_files(&root, module);
        assert!(
            !files.is_empty(),
            "no Rust files found for module {module}; check the ALLOWED table"
        );

        for file in files {
            let source = fs::read_to_string(&file)
                .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
            for dependency in crate_dependencies(&source) {
                if !allowed.contains(&dependency.as_str()) {
                    violations.push(format!(
                        "{}: {module} must not depend on crate::{dependency}",
                        file.display()
                    ));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "module dependency violations:\n{}",
        violations.join("\n")
    );
}

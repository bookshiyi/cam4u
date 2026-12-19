use super::*;
use serde_json::{Value, json};
use std::fs;
use std::io;

#[test]
fn missing_file_loads_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn saved_settings_round_trip() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("nested").join("settings.json");
    let settings = AppSettings {
        webhook_enabled: true,
        webhook_url: "https://example.com/hooks/cam4u".to_string(),
        include_scan_image: true,
        update_channel: Some(UpdateChannel::Nightly),
    };
    save_settings(&path, &settings).expect("save settings");
    assert_eq!(load_settings(&path), settings);
    let value: Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(value["v"], json!(2));
    assert_eq!(value["webhook_enabled"], json!(true));
    assert_eq!(
        value["webhook_url"],
        json!("https://example.com/hooks/cam4u")
    );
    assert_eq!(value["include_scan_image"], json!(true));
    assert_eq!(value["update_channel"], json!("nightly"));
}

#[test]
fn missing_or_mistyped_fields_fall_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    let invalid_payloads = [
        r#"{"v":1,"webhook_url":"http://127.0.0.1:8765/hook"}"#,
        r#"{"v":1,"include_scan_image":true}"#,
        r#"{"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":true}"#,
        r#"{"v":1,"webhook_url":123,"include_scan_image":true}"#,
        r#"{"v":1,"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":"true"}"#,
        r#"[]"#,
        r#"null"#,
    ];
    for payload in invalid_payloads {
        fs::write(&path, payload).expect("write");
        assert_eq!(
            load_settings(&path),
            AppSettings::default(),
            "payload must fall back to defaults: {payload}"
        );
    }
}

#[test]
fn invalid_url_field_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":1,"webhook_url":"http://example.com:bad","include_scan_image":true}"#,
    )
    .expect("write");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn unsupported_settings_version_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":3,"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":true}"#,
    )
    .expect("write");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn corrupt_file_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(&path, "{not json").expect("write");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn read_error_path_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings-as-directory");
    fs::create_dir(&path).expect("create directory");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn saved_file_is_private_on_unix() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    save_settings(
        &path,
        &AppSettings {
            webhook_enabled: false,
            webhook_url: "http://127.0.0.1:8765/hook".to_string(),
            include_scan_image: false,
            update_channel: None,
        },
    )
    .expect("save settings");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn save_app_settings_updates_only_after_success() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    let mut current = AppSettings::default();

    let saved = save_app_settings(
        &path,
        &mut current,
        true,
        " HTTP://127.0.0.1:8765/hook ",
        false,
    )
    .expect("save");
    assert_eq!(saved.webhook_url, "http://127.0.0.1:8765/hook");
    assert!(saved.webhook_enabled);
    assert!(!saved.include_scan_image);
    assert_eq!(current, saved);

    let saved = save_app_settings(
        &path,
        &mut current,
        true,
        "http://127.0.0.1:8765/hook",
        true,
    )
    .expect("toggle image");
    assert!(saved.include_scan_image);
    assert_eq!(current, saved);
}

#[test]
fn save_app_settings_keeps_runtime_state_on_validation_or_io_failure() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    let initial = AppSettings {
        webhook_enabled: true,
        webhook_url: "https://example.com/hook".to_string(),
        include_scan_image: true,
        update_channel: Some(UpdateChannel::Nightly),
    };
    let mut current = initial.clone();

    let error = save_app_settings(&path, &mut current, true, "ftp://example.com", false)
        .expect_err("invalid scheme");
    assert!(matches!(
        error,
        SaveSettingsError::InvalidUrl(WebhookUrlError::Scheme)
    ));
    assert_eq!(current, initial);
    assert!(!path.exists());

    // 已有合法文件时，校验失败不能破坏旧文件。
    save_settings(&path, &initial).expect("seed settings");
    let error = save_app_settings(&path, &mut current, true, "ftp://example.com", false)
        .expect_err("invalid scheme");
    assert!(matches!(
        error,
        SaveSettingsError::InvalidUrl(WebhookUrlError::Scheme)
    ));
    assert_eq!(load_settings(&path), initial);

    // 目标路径是个目录，rename 会失败；运行态不能被修改且不能留下临时文件。
    let blocking_parent = directory.path().join("blocking-parent");
    fs::create_dir(&blocking_parent).expect("blocking parent");
    let blocking = blocking_parent.join("blocking");
    fs::create_dir(&blocking).expect("blocking directory");
    let error = save_app_settings(
        &blocking,
        &mut current,
        true,
        "https://example.com/next",
        false,
    )
    .expect_err("save failure");
    assert!(matches!(error, SaveSettingsError::Io(_)));
    assert_eq!(current, initial);
    assert_eq!(
        fs::read_dir(&blocking_parent).expect("read parent").count(),
        1,
        "failed save must remove its temporary file"
    );
}

#[test]
fn legacy_file_without_update_channel_loads_webhook_settings() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":1,"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":true}"#,
    )
    .expect("write");
    assert_eq!(
        load_settings(&path),
        AppSettings {
            webhook_enabled: true,
            webhook_url: "http://127.0.0.1:8765/hook".to_string(),
            include_scan_image: true,
            update_channel: None,
        }
    );
}

#[test]
fn invalid_update_channel_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    for payload in [
        r#"{"v":1,"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":true,"update_channel":"beta"}"#,
        r#"{"v":1,"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":true,"update_channel":123}"#,
    ] {
        fs::write(&path, payload).expect("write");
        assert_eq!(load_settings(&path), AppSettings::default(), "{payload}");
    }
}

#[test]

fn save_app_settings_preserves_update_channel_preference() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    let mut current = AppSettings {
        update_channel: Some(UpdateChannel::Nightly),
        ..AppSettings::default()
    };
    let saved = save_app_settings(&path, &mut current, true, "https://example.com/hook", true)
        .expect("save");
    assert_eq!(saved.update_channel, Some(UpdateChannel::Nightly));
    assert_eq!(current, saved);
    assert_eq!(
        load_settings(&path).update_channel,
        Some(UpdateChannel::Nightly)
    );
}

#[test]
fn webhook_url_validation_accepts_http_and_https() {
    assert_eq!(validate_webhook_url("   "), Ok(String::new()));
    assert_eq!(
        validate_webhook_url(" http://127.0.0.1:8765/hook "),
        Ok("http://127.0.0.1:8765/hook".to_string())
    );
    assert_eq!(
        validate_webhook_url("https://example.com/hooks/cam4u"),
        Ok("https://example.com/hooks/cam4u".to_string())
    );
    assert_eq!(
        validate_webhook_url("HTTP://example.com/hook"),
        Ok("http://example.com/hook".to_string())
    );
    assert_eq!(
        validate_webhook_url("http://[::1]:8765/hook"),
        Ok("http://[::1]:8765/hook".to_string())
    );
}

#[test]
fn webhook_url_validation_rejects_invalid_values() {
    assert_eq!(
        validate_webhook_url("example.com/hook"),
        Err(WebhookUrlError::Scheme)
    );
    assert_eq!(
        validate_webhook_url("ftp://example.com/hook"),
        Err(WebhookUrlError::Scheme)
    );
    assert_eq!(
        validate_webhook_url("http://"),
        Err(WebhookUrlError::MissingHost)
    );
    assert_eq!(
        validate_webhook_url("https:///hook"),
        Err(WebhookUrlError::MissingHost)
    );
    assert_eq!(
        validate_webhook_url("http://example.com/a b"),
        Err(WebhookUrlError::Whitespace)
    );
    assert_eq!(
        validate_webhook_url("http://example.com:bad/hook"),
        Err(WebhookUrlError::Invalid)
    );
    assert_eq!(
        validate_webhook_url("http://[::1/hook"),
        Err(WebhookUrlError::Invalid)
    );
    assert_eq!(
        validate_webhook_url("http://user:pass@example.com/hook"),
        Err(WebhookUrlError::Credentials)
    );
    assert_eq!(
        validate_webhook_url("http://user@example.com/hook"),
        Err(WebhookUrlError::Credentials)
    );
    assert_eq!(
        validate_webhook_url("http://example.com/ho\nok"),
        Err(WebhookUrlError::Whitespace)
    );
    assert_eq!(
        validate_webhook_url("http://example.com/ho\tok"),
        Err(WebhookUrlError::Whitespace)
    );
}

#[test]
fn redaction_removes_credentials_path_and_query() {
    assert_eq!(
        redact_webhook_url("https://user:pass@hooks.example.com/services/SECRET?token=x#frag"),
        "https://hooks.example.com"
    );
    assert_eq!(
        redact_webhook_url("http://127.0.0.1:8765/hook"),
        "http://127.0.0.1:8765"
    );
    assert_eq!(
        redact_webhook_url("http://[::1]:8765/hook"),
        "http://[::1]:8765"
    );
    assert_eq!(redact_webhook_url("not a url"), "<invalid url>");
    assert_eq!(redact_webhook_url(""), "<empty>");
}

#[test]
fn legacy_file_without_webhook_enabled_infers_switch_from_url() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":1,"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":false}"#,
    )
    .expect("write");
    assert!(load_settings(&path).webhook_enabled);

    fs::write(
        &path,
        r#"{"v":1,"webhook_url":"","include_scan_image":true}"#,
    )
    .expect("write");
    assert!(!load_settings(&path).webhook_enabled);
}

#[test]
fn disabled_webhook_keeps_url_and_requires_url_when_enabled() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    let mut current = AppSettings::default();

    let error = save_app_settings(&path, &mut current, true, "   ", false)
        .expect_err("enabled webhook needs a URL");
    assert!(matches!(
        error,
        SaveSettingsError::InvalidUrl(WebhookUrlError::Empty)
    ));
    assert_eq!(current, AppSettings::default());
    assert!(!path.exists());

    let saved = save_app_settings(&path, &mut current, false, "https://example.com/hook", true)
        .expect("disabled webhook keeps saved URL");
    assert!(!saved.webhook_enabled);
    assert_eq!(saved.webhook_url, "https://example.com/hook");
    assert_eq!(load_settings(&path), saved);

    let saved = save_app_settings(&path, &mut current, false, "", true)
        .expect("disabled webhook may have empty URL");
    assert!(!saved.webhook_enabled);
    assert_eq!(saved.webhook_url, "");
    assert_eq!(load_settings(&path), saved);
}

#[test]
fn invalid_webhook_enabled_type_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":1,"webhook_enabled":"yes","webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":true}"#,
    )
    .expect("write");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn v2_file_with_enabled_true_and_empty_url_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":2,"webhook_enabled":true,"webhook_url":"","include_scan_image":true}"#,
    )
    .expect("write");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn v2_file_round_trips_explicit_disabled_webhook_with_saved_url() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":2,"webhook_enabled":false,"webhook_url":"https://example.com/hook","include_scan_image":true,"update_channel":"nightly"}"#,
    )
    .expect("write");
    assert_eq!(
        load_settings(&path),
        AppSettings {
            webhook_enabled: false,
            webhook_url: "https://example.com/hook".to_string(),
            include_scan_image: true,
            update_channel: Some(UpdateChannel::Nightly),
        }
    );
}

#[test]
fn v2_file_missing_webhook_enabled_falls_back_to_defaults() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        r#"{"v":2,"webhook_url":"http://127.0.0.1:8765/hook","include_scan_image":true}"#,
    )
    .expect("write");
    assert_eq!(load_settings(&path), AppSettings::default());
}

#[test]
fn save_settings_rejects_invalid_webhook_state() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("settings.json");
    let enabled_without_url = AppSettings {
        webhook_enabled: true,
        webhook_url: String::new(),
        include_scan_image: false,
        update_channel: None,
    };
    let error = save_settings(&path, &enabled_without_url).expect_err("empty URL must fail");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!path.exists());

    let invalid_url = AppSettings {
        webhook_url: "ftp://invalid.test/hook".to_string(),
        ..enabled_without_url
    };
    let error = save_settings(&path, &invalid_url).expect_err("invalid URL must fail");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!path.exists());
}

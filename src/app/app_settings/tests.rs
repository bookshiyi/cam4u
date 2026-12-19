use super::*;
use std::collections::BTreeSet;

use chrono::TimeZone;
use tempfile::tempdir;

use crate::settings::{AppSettings, load_settings};

fn stamp() -> DateTime<Local> {
    Local
        .with_ymd_and_hms(2026, 12, 18, 9, 15, 4)
        .single()
        .expect("valid local time")
}

fn pipeline(log_name: &str, url: &str, enabled: bool, include: bool) -> ScanPipeline {
    let directory = tempdir().expect("temp dir");
    // 泄漏临时目录到测试结束：用 Box::leak 保持路径有效。
    let path = directory.keep();
    ScanPipeline::new(path.join(log_name), url, enabled, include).0
}

#[test]
fn saves_normalized_settings_and_configures_pipeline() {
    let directory = tempdir().expect("temp dir");
    let settings = directory.path().join("settings.json");
    let mut pipeline = pipeline("scan.jsonl", "", false, false);
    let cameras = BTreeSet::new();

    let change = persist_webhook_settings(
        &settings,
        &mut pipeline,
        " HTTP://127.0.0.1:8765/hook ",
        true,
        true,
        Some(UpdateChannel::Nightly),
        &cameras,
        stamp(),
    )
    .expect("save settings");

    assert!(change.url_changed);
    assert!(change.enabled_changed);
    assert!(change.image_changed);
    assert!(pipeline.webhook_enabled());
    assert_eq!(pipeline.webhook_url(), "http://127.0.0.1:8765/hook");
    assert!(pipeline.include_scan_image());
    assert_eq!(
        load_settings(&settings),
        AppSettings {
            webhook_enabled: true,
            webhook_url: "http://127.0.0.1:8765/hook".to_string(),
            include_scan_image: true,
            update_channel: Some(UpdateChannel::Nightly),
        }
    );
}

#[test]
fn invalid_url_does_not_write_or_change_pipeline() {
    let directory = tempdir().expect("temp dir");
    let settings = directory.path().join("settings.json");
    let mut pipeline = pipeline("scan.jsonl", "", false, false);
    let cameras = BTreeSet::new();

    let error = persist_webhook_settings(
        &settings,
        &mut pipeline,
        "ftp://example.test/hook",
        true,
        true,
        Some(UpdateChannel::Nightly),
        &cameras,
        stamp(),
    )
    .expect_err("invalid URL must fail");

    assert!(!error.is_empty());
    assert!(!settings.exists());
    assert_eq!(pipeline.webhook_url(), "");
    assert!(!pipeline.webhook_enabled());
    assert!(!pipeline.include_scan_image());
}

#[test]
fn configure_failure_rolls_back_settings_and_keeps_runtime_state() {
    let directory = tempdir().expect("temp dir");
    let settings = directory.path().join("settings.json");
    let previous = AppSettings {
        webhook_enabled: true,
        webhook_url: "https://old.example/hook".to_string(),
        include_scan_image: false,
        update_channel: Some(UpdateChannel::Nightly),
    };
    save_settings(&settings, &previous).expect("seed settings");
    let mut pipeline = pipeline("scan.jsonl", &previous.webhook_url, true, false);
    let cameras = BTreeSet::new();

    let error = persist_webhook_settings_with(
        &settings,
        &mut pipeline,
        "https://new.example/hook",
        true,
        true,
        Some(UpdateChannel::Stable),
        &cameras,
        stamp(),
        |_, _, _, _, _, _| Err(io::Error::other("boom")),
    )
    .expect_err("configure failure must fail");

    assert!(error.contains("boom"));
    assert_eq!(load_settings(&settings), previous);
    assert_eq!(pipeline.webhook_url(), previous.webhook_url);
    assert!(pipeline.webhook_enabled());
    assert!(!pipeline.include_scan_image());
}

#[test]
fn disabling_webhook_keeps_saved_url_but_turns_pipeline_off() {
    let directory = tempdir().expect("temp dir");
    let settings = directory.path().join("settings.json");
    let mut pipeline = pipeline("scan.jsonl", "https://old.example/hook", true, true);
    let cameras = BTreeSet::new();

    let change = persist_webhook_settings(
        &settings,
        &mut pipeline,
        "https://old.example/hook",
        false,
        true,
        None,
        &cameras,
        stamp(),
    )
    .expect("disable webhook");

    assert!(change.enabled_changed);
    assert!(!change.url_changed);
    assert!(!pipeline.webhook_enabled());
    assert_eq!(pipeline.webhook_url(), "https://old.example/hook");
    assert!(!pipeline.observing());
    assert_eq!(
        load_settings(&settings),
        AppSettings {
            webhook_enabled: false,
            webhook_url: "https://old.example/hook".to_string(),
            include_scan_image: true,
            update_channel: None,
        }
    );
}

#[test]
fn runtime_retry_flag_tracks_actual_worker_state() {
    let mut pipeline = pipeline("scan.jsonl", "https://example.test/hook", true, false);
    assert!(pipeline.webhook_running());
    assert!(!webhook_runtime_needs_retry(&pipeline));

    pipeline.simulate_webhook_worker_failure();
    assert!(pipeline.webhook_configured());
    assert!(!pipeline.webhook_running());
    assert!(webhook_runtime_needs_retry(&pipeline));

    pipeline
        .configure_webhook(
            "https://example.test/hook",
            true,
            false,
            &BTreeSet::new(),
            stamp(),
        )
        .expect("retry worker");
    assert!(pipeline.webhook_running());
    assert!(!webhook_runtime_needs_retry(&pipeline));
}

//! 本机扫码 Webhook 测试服务：打印 cam4u 通过 POST 推送的解析结果。
//!
//! 用法：
//! `cargo run --example webhook-receiver`
//! `cargo run --example webhook-receiver -- 127.0.0.1:9000`
//!
//! 然后在 cam4u 的应用设置中填入打印出的 URL（默认 `http://127.0.0.1:8765/hook`）。

use cam4u::test_service::{DEFAULT_ADDR, TestService};

fn main() -> std::io::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_ADDR.to_string());
    let service = TestService::start_at(&address)?;
    println!("listening on {}/", service.base_url());
    println!("webhook URL for cam4u app settings: {}", service.hook_url());
    println!(
        "open {} in a browser to inspect parsed events.",
        service.base_url()
    );
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

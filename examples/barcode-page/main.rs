//! 生成 `docs/index.html` 扫码样本页。
//!
//! 页面覆盖 cam4u 当前支持的全部码制：
//! - 一维码：Code 128 / Code 39 / Code 93 / EAN-13 / EAN-8 / UPC-A / UPC-E / ITF / Codabar
//! - 二维码：QR Code / Micro QR / rMQR
//!
//! 条码和二维码由 [Zint](https://www.zint.org.uk/) 生成为内联 SVG，产物是
//! 单文件、离线可用，可直接交给 GitHub Pages 渲染。
//!
//! 用法：
//! `cargo run --example barcode-page`
//! `cargo run --example barcode-page -- --output /tmp/cam4u-scan.html`
//!
//! 需要系统安装 zint 2.16+（macOS: `brew install zint`，Debian/Ubuntu:
//! `sudo apt install zint`）。默认写入仓库的 `docs/index.html`。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};

const TEMPLATE: &str = include_str!("template.html");
const REPO_URL: &str = "https://github.com/bookshiyi/cam4u";

const BARCODE_ARGS: &[&str] = &["--scale=3", "--height=40", "--border=10"];
const QR_ARGS: &[&str] = &["--scale=6", "--border=4", "--secure=2"];
const MICRO_QR_ARGS: &[&str] = &["--scale=10", "--border=4"];
const RMQR_ARGS: &[&str] = &["--scale=4", "--border=4"];

struct Symbol {
    file: &'static str,
    name: &'static str,
    hint: &'static str,
    value: &'static str,
    /// Zint 符号类型。
    zint_type: u32,
    args: &'static [&'static str],
    qr: bool,
}

/// 顺序与 cam4u 的 `ScanFormat::BARCODES` 一致。
/// Zint 类型：20=Code 128, 8=Code 39, 25=Code 93, 15=EAN-13,
/// 10=EAN-8, 34=UPC-A, 37=UPC-E, 3=Interleaved 2 of 5, 18=Codabar。
const BARCODES: &[Symbol] = &[
    Symbol {
        file: "code128",
        name: "Code 128",
        hint: "全字符 · 高密度",
        value: "CAM4U-128",
        zint_type: 20,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "code39",
        name: "Code 39",
        hint: "字母数字 · 工业通用",
        value: "CAM4U-39",
        zint_type: 8,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "code93",
        name: "Code 93",
        hint: "紧凑型 Code 39",
        value: "CAM4U-93",
        zint_type: 25,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "ean13",
        name: "EAN-13",
        hint: "零售商品码",
        value: "6901234567892",
        zint_type: 15,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "ean8",
        name: "EAN-8",
        hint: "小包装零售码",
        value: "96385074",
        zint_type: 10,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "upca",
        name: "UPC-A",
        hint: "北美零售码",
        value: "123456789012",
        zint_type: 34,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "upce",
        name: "UPC-E",
        hint: "压缩 UPC",
        value: "01234565",
        zint_type: 37,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "itf",
        name: "ITF",
        hint: "交叉二五码 · 物流",
        value: "1234567890",
        zint_type: 3,
        args: BARCODE_ARGS,
        qr: false,
    },
    Symbol {
        file: "codabar",
        name: "Codabar",
        hint: "血库 · 图书馆",
        value: "A123456789A",
        zint_type: 18,
        args: BARCODE_ARGS,
        qr: false,
    },
];

/// Zint 类型：58=QR Code, 97=Micro QR, 145=rMQR。
/// Micro QR 容量只有约 15 字节，放不下完整 URL，所以编码仓库路径。
const QRS: &[Symbol] = &[
    Symbol {
        file: "qr",
        name: "QR Code",
        hint: "标准二维码 · 仓库地址",
        value: REPO_URL,
        zint_type: 58,
        args: QR_ARGS,
        qr: true,
    },
    Symbol {
        file: "microqr",
        name: "Micro QR",
        hint: "微型二维码 · 容量有限，编码仓库路径",
        value: "bookshiyi/cam4u",
        zint_type: 97,
        args: MICRO_QR_ARGS,
        qr: true,
    },
    Symbol {
        file: "rmqr",
        name: "rMQR",
        hint: "矩形二维码 · 仓库地址",
        value: REPO_URL,
        zint_type: 145,
        args: RMQR_ARGS,
        qr: true,
    },
];

fn main() -> Result<()> {
    let mut output = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/index.html");
    let mut zint = String::from("zint");

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--output" => {
                output = PathBuf::from(args.next().context("--output 缺少路径")?);
            }
            "--zint" => {
                zint = args.next().context("--zint 缺少路径")?;
            }
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            other => bail!("未知参数：{other}\n\n{}", help_text()),
        }
    }

    // 用独立临时目录存放 Zint 的中间 SVG，结束后清理。
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let workdir =
        env::temp_dir().join(format!("cam4u-barcode-page-{}-{nonce}", std::process::id()));
    fs::create_dir(&workdir).with_context(|| format!("创建临时目录 {}", workdir.display()))?;

    let generated = generate(&zint, &workdir);
    let _ = fs::remove_dir_all(&workdir);
    let html = generated?;

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).with_context(|| format!("创建输出目录 {}", parent.display()))?;
    }
    fs::write(&output, &html).with_context(|| format!("写入 {}", output.display()))?;

    println!(
        "已生成 {}（{} 个样本，{} 字节）",
        output.display(),
        QRS.len() + BARCODES.len(),
        html.len()
    );
    Ok(())
}

fn generate(zint: &str, workdir: &Path) -> Result<String> {
    let mut qr_cards = Vec::with_capacity(QRS.len());
    for symbol in QRS {
        qr_cards.push(card(
            &render_symbol(zint, symbol, workdir)?,
            symbol,
            " card-qr",
        ));
    }

    let mut barcode_cards = Vec::with_capacity(BARCODES.len());
    for symbol in BARCODES {
        barcode_cards.push(card(&render_symbol(zint, symbol, workdir)?, symbol, ""));
    }

    if !TEMPLATE.contains("<!--QR_CARDS-->") || !TEMPLATE.contains("<!--BARCODE_CARDS-->") {
        bail!("模板 template.html 缺少 QR_CARDS / BARCODE_CARDS 占位符");
    }

    Ok(TEMPLATE
        .replace("<!--QR_CARDS-->", &qr_cards.join("\n"))
        .replace("<!--BARCODE_CARDS-->", &barcode_cards.join("\n")))
}

fn render_symbol(zint: &str, symbol: &Symbol, workdir: &Path) -> Result<String> {
    let svg_path = workdir.join(format!("{}.svg", symbol.file));
    let output = Command::new(zint)
        .arg("-b")
        .arg(symbol.zint_type.to_string())
        .arg("-d")
        .arg(symbol.value)
        .args(["--notext", "--filetype=svg"])
        .args(symbol.args)
        .arg("-o")
        .arg(&svg_path)
        .output()
        .with_context(|| {
            format!(
                "无法运行 zint（命令：{zint}）。请先安装 Zint 2.16+：macOS 用 `brew install zint`，Debian/Ubuntu 用 `sudo apt install zint`。"
            )
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        bail!("Zint 生成 {} 失败：{detail}", symbol.name);
    }

    let raw =
        fs::read_to_string(&svg_path).with_context(|| format!("读取 {}", svg_path.display()))?;
    normalize_svg(&raw, symbol)
}

/// 去掉 XML 声明，补齐 viewBox 和可访问性属性，便于内联缩放。
fn normalize_svg(raw: &str, symbol: &Symbol) -> Result<String> {
    let start = raw
        .find("<svg ")
        .with_context(|| format!("{}：Zint 输出缺少 <svg>", symbol.name))?;
    let mut svg = raw[start..].to_string();

    if let Some(desc_start) = svg.find("<desc>")
        && let Some(relative_end) = svg[desc_start..].find("</desc>")
    {
        let desc_end = desc_start + relative_end + "</desc>".len();
        svg.replace_range(desc_start..desc_end, "");
    }

    let open_end = svg
        .find('>')
        .with_context(|| format!("{}：Zint 输出根标签未闭合", symbol.name))?;
    let open_tag = svg[..open_end].to_string();
    let width = attribute(&open_tag, "width")
        .with_context(|| format!("{}：Zint 输出缺少 width", symbol.name))?;
    let height = attribute(&open_tag, "height")
        .with_context(|| format!("{}：Zint 输出缺少 height", symbol.name))?;

    let label = format!(
        "{} {}，内容 {}",
        symbol.name,
        if symbol.qr { "二维码" } else { "条形码" },
        symbol.value
    );
    // Zint 固定输出 `width="..." height="..." version=...`；去掉尺寸，
    // 改用 viewBox 让页面按卡片可用空间等比缩放。
    let cleaned = open_tag
        .replace(&format!("width=\"{width}\""), "")
        .replace(&format!("height=\"{height}\""), "");
    let new_open = cleaned.replacen(
        "<svg",
        &format!(
            "<svg role=\"img\" aria-label=\"{}\" shape-rendering=\"crispEdges\" viewBox=\"0 0 {width} {height}\"",
            escape_html(&label)
        ),
        1,
    );

    let mut result = format!("{new_open}{}", &svg[open_end..]);
    // Zint 给每个文件都写 id="barcode"，内联后会产生重复 id。
    result = result.replace("<g id=\"barcode\"", "<g");
    Ok(result)
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=\"");
    let start = tag.find(&prefix)? + prefix.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

fn card(svg: &str, symbol: &Symbol, extra_class: &str) -> String {
    let tag = if symbol.qr { "2D" } else { "1D" };
    let kind = if symbol.qr { "two" } else { "one" };
    format!(
        r#"    <article class="card{extra_class}">
      <header class="card-head">
        <div>
          <h2>{name}</h2>
          <p>{hint}</p>
        </div>
        <span class="tag {kind}">{tag}</span>
      </header>
      <div class="code">{svg}</div>
      <footer class="payload">
        <span class="payload-label">内容</span>
        <code>{value}</code>
      </footer>
    </article>"#,
        extra_class = extra_class,
        kind = kind,
        tag = tag,
        name = escape_html(symbol.name),
        hint = escape_html(symbol.hint),
        value = escape_html(symbol.value),
        svg = svg,
    )
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn help_text() -> &'static str {
    "用法：cargo run --example barcode-page -- [--output PATH] [--zint PATH]\n\
     默认输出 docs/index.html。需要 zint 2.16+。"
}

fn print_help() {
    println!("{}", help_text());
}

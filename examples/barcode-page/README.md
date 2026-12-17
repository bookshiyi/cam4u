# 扫码样本页生成器

用 Rust 生成 `docs/index.html`，覆盖 cam4u 支持的全部码制：

- 一维码：Code 128、Code 39、Code 93、EAN-13、EAN-8、UPC-A、UPC-E、ITF、Codabar
- 二维码：QR Code、Micro QR、rMQR

页面是单文件 HTML，条码以 [Zint](https://www.zint.org.uk/) 生成的内联 SVG 呈现，不依赖 JavaScript、CDN 或网络。

## 生成

需要 **Zint 2.16+**（本工具只调用其 CLI，不额外引入 Rust 依赖）：

```bash
# macOS
brew install zint
# Debian / Ubuntu
sudo apt install zint

cargo run --example barcode-page
```

默认写入 `docs/index.html`。也可以指定输出或 zint 路径：

```bash
cargo run --example barcode-page -- --output /tmp/cam4u-scan.html
cargo run --example barcode-page -- --zint /usr/local/bin/zint
```

修改样本内容、说明文字或增删码制时，编辑 `main.rs` 顶部的 `BARCODES` / `QRS` 列表；页面样式在 `template.html`。

## GitHub Pages

仓库 Settings → Pages：

- Source 选择 `Deploy from a branch`
- 分支选择 `main`
- 目录选择 `/docs`

之后访问 <https://bookshiyi.github.io/cam4u/>。

## 说明

- Micro QR 容量只有约 15 字节，放不下完整仓库 URL，因此编码的是 `bookshiyi/cam4u`；标准 QR 和 rMQR 编码完整地址。
- 生成后的 `docs/index.html` 需要一并提交，GitHub Pages 直接使用该静态文件。

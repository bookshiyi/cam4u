# .github/packaging

CI 和发布相关的脚本、静态资源。运行时业务代码不依赖这里。

| 路径 | 用途 |
| --- | --- |
| `release/package.sh` | 把 `binaries/` 打成发布归档 |
| `release/check-version.sh` | 校验 tag 与 `Cargo.toml` 版本一致 |
| `release/verify-published.sh` | 发布后重试校验线上 `latest.json` |
| `release/gen_manifest.py` | 从 `dist/` 的最终归档生成 `latest.json` 和 Release 下载表格 |
| `release/verify_manifest.py` | 校验 `latest.json` 的版本、`notes_url` 和资产可达性 |
| `release/footer.md` | Release 页面公共说明 |
| `macos/Info.plist` | macOS `.app` 的 Info.plist 模板 |
| `winget/` | WinGet manifest 的首次生成脚本和说明 |

命名约定：

- `build.yml` 的 artifact 名直接使用 target triple，例如
  `cam4u-x86_64-unknown-linux-gnu`，不再使用 `cam4u-linux-x86_64` 这类旧名字。
- `release.yml` 只调用脚本，不内联打包逻辑。
- `gen_manifest.py` 扫描 `dist/` 里的最终归档，生成清单和下载表格。

使用这些文件的 workflow：

- `.github/workflows/release.yml`：调用 `check-version.sh`、`package.sh`、`verify-published.sh`
- `.github/workflows/winget.yml`：从 Release 里匹配 Windows zip

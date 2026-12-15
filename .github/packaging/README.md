# .github/packaging

CI 和发布相关的脚本、静态资源。运行时业务代码不依赖这里。

| 路径 | 用途 |
| --- | --- |
| `release/package.sh` | 把 `binaries/` 打成发布归档，并校验 `dist/` 的资产集合 |
| `release/check-version.sh` | 校验 tag 与 `Cargo.toml` 版本一致 |
| `release/verify-published.sh` | 发布后重试校验线上 `latest.json` |
| `release/gen_manifest.py` | 从 `dist/` 的最终归档生成 `latest.json` |
| `release/verify_manifest.py` | 校验 `latest.json` 的版本、`notes_url` 和资产可达性 |
| `linux/build-packages.sh` | 用 nfpm 生成 `.deb` / `.rpm`（含架构与 glibc 下限校验） |
| `linux/build-appimage.sh` | 用 appimagetool 生成 AppImage |
| `linux/nfpm.yaml` | deb / rpm 的元数据与依赖 |
| `linux/cam4u.desktop` | freedesktop 桌面入口 |
| `aur/PKGBUILD` | AUR `cam4u-bin` 的模板，发布时由 workflow 渲染 |
| `macos/Info.plist` | macOS `.app` 的 Info.plist 模板 |
| `winget/` | WinGet manifest 的首次生成脚本和说明 |

图标不在这个目录：品牌资源统一放在仓库根目录的 `assets/`（见 `assets/README.md`）。

命名约定：

- `build.yml` 的 artifact 名直接使用 target triple，例如
  `cam4u-x86_64-unknown-linux-gnu`，不再使用 `cam4u-linux-x86_64` 这类旧名字。
- `release.yml` 只调用脚本，不内联打包逻辑。
- `gen_manifest.py` 扫描 `dist/` 里的最终归档，生成 `latest.json`。
- Release 说明完全由 GitHub 自动生成。

使用这些文件的 workflow：

- `.github/workflows/release.yml`：依次调用 `check-version.sh`、`linux/build-packages.sh`、
  `linux/build-appimage.sh`、`package.sh`、`verify-published.sh`
- `.github/workflows/aur.yml`：渲染 `aur/PKGBUILD` 并推送到 AUR
- `.github/workflows/winget.yml`：从 Release 里匹配 Windows zip

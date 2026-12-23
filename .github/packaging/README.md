# .github/packaging

CI 和发布相关的脚本、模板。运行时业务代码不依赖这里。

目录就是**环节名**：每个目录对应发布流水线里的一个阶段，平台差异是文件名后缀，
不是目录层级。这样"这个脚本归谁管"和"哪一步炸了"都能从路径直接读出来。

| 目录 | 对应 workflow | 职责 |
| --- | --- | --- |
| `verify/` | `verify.yml` | 只读校验：tag、版本、静态输入、发布状态、分发凭据 |
| `nightly/` | `nightly.yml` | 判定 main 是否有新提交、计算 Nightly 版本、回验后记录已构建的提交 |
| `archive/` | `package.yml` | 把二进制打成交付归档（tar.gz / zip / .app） |
| `package/` | `package.yml` | 把二进制打成安装包（deb / rpm / AppImage / MSIX） |
| `publish/` | `publish.yml`、`publish-nightly.yml`、`publish-aur.yml`、`publish-winget.yml`、`publish-msstore.yml` | 生成更新清单、创建 Release、渲染 PKGBUILD 等对外动作 |
| `templates/` | 上面多个环节 | 静态输入：nfpm.yaml、desktop 文件、Info.plist、PKGBUILD（正式版 / Nightly）、winget 清单模板、MSIX 清单模板 |

## targets.json 是唯一真源

`targets.json` 描述"这次发布要支持哪些目标"。下面三处都从它推导，不再各写一份：

- `build.yml` 的编译矩阵
- `package.yml` 的 AppImage 矩阵
- `verify/expected-assets.py` 的期望资产集合（publish 环节据此断言 `dist/`）

新增架构主要改这一个文件。但打包器自身还有假设：`package-deb-rpm.sh` 对每个 linux
二进制无条件产出 deb + rpm，AppImage 必须在对应架构的 runner 上打，所以改 `installers`
时要连打包器一起看。如果实际产出和它推导出的集合不一致，publish 环节会在上传前失败，
而不是让用户装不上。

## 脚本约定

- **参数显式传入**，不读 `GITHUB_REF_NAME` 这类环境变量。`verify/`、`archive/`、
  `package/`、`publish/` 的脚本都能从仓库任意位置直接跑；只有 `install-nfpm.sh` 和
  `install-appimagetool.sh` 是 CI 专用（需要 sudo 和 `GITHUB_ENV`）。
- MSIX 清单里的商店标识只来自环境变量，仓库里不存任何 Partner Center 的值。
- **stdout 是数据，stderr 是日志**。需要给 workflow 传值的脚本（`verify-tag.sh`、
  `verify-release-state.sh`、`is-latest.sh`、`resolve-publishers.sh`、
  `render-pkgbuild.sh`）只在 stdout 输出结果；`render-pkgbuild.sh` 输出
  `pkgname` / `version` / `sha256` / `commit_message` 供 workflow 写入 `$GITHUB_OUTPUT`。
- `archive/` / `package/` 脚本只断言"至少拿到一个输入"；**确切的架构集合由
  `expected-assets.py` 按 `targets.json` 校验**，避免数量写在两处。`verify/`
  脚本会额外校验 tag、版本和发布状态等完整契约。
- 所有脚本都会被 `verify/verify-inputs.sh` 做 `bash -n`，Python 会被 `compile()` 检查，
  workflow 内联的 PowerShell 和 `.ps1` 交给 PowerShell 自己的 parser 检查。
  缺 `pwsh` 或 PyYAML 时这两项会跳过——结论行会明确写出 `SKIPPED`，不会伪装成通过。

## 各环节内容

`verify/`

| 文件 | 用途 |
| --- | --- |
| `verify-inputs.sh` | PR 阶段就跑：脚本语法（含 PowerShell 与 AUR PKGBUILD 模板）、YAML 重复 key、plist 与图标资产、MSIX 清单渲染、targets.json 与其 MSIX 架构映射、AUR PKGBUILD 模板契约（包名、互斥 conflicts、占位符、source 与校验和）、workflow 与脚本引用、静态输入是否存在 |
| `verify-tag.sh` | tag 形态、与 `Cargo.toml` 版本一致、必须来自 `main` 或 `release/*` |
| `verify-release-state.sh` | 判定 `new` / `repair` / `complete`（含 draft、latest.json 内容），支持同一 tag 安全重跑 |
| `is-latest.sh` | 判断某个 tag 是否仍是最新正式版；自动分发渠道用它防止回退旧版本 |
| `verify-yaml.py` | 检测重复 key（`safe_load` 是 last-wins，而 Actions 会拒绝加载） |
| `verify-pwsh.py` | 用 PowerShell 自己的 parser 检查 workflow 内联的 `shell: pwsh`（含 `defaults` 继承）和工作区里的 `.ps1` |
| `resolve-publishers.sh` | 用 `vars.PUBLISH_AUR` / `vars.PUBLISH_AUR_NIGHTLY` / `PUBLISH_WINGET` / `PUBLISH_MSSTORE` 决定分发渠道是否启用（AUR/WinGet 未设置时按凭据自动判定，Store 必须显式设为 `true`）；可选参数 `nightly` 跳过“非最新正式版”提示并支持 `PUBLISH_AUR_NIGHTLY` 覆盖，第二个参数 `aur` 只评估 AUR |
| `expected-assets.py` | 从 `targets.json` 推导期望资产集合，`list` 或 `check`；`--archives-only` 用于只发自更新归档的 Nightly |
| `verify-release.sh` / `verify-manifest.py` | 发布后用线上地址回验 `latest.json` 和每个资产 |

`archive/`

| 文件 | 用途 |
| --- | --- |
| `archive-linux.sh` | 两个 linux 二进制 → `cam4u-<triple>.tar.gz`（内含 `./cam4u`、`./share/…`，AUR 依赖这个布局） |
| `archive-macos.sh` | 组装 `cam4u.app`、写版本号、ad-hoc 签名 → `.tar.gz`（需要 macOS） |
| `archive-windows.sh` | 两个 exe → `.zip`（在 ubuntu 上打，Windows 的 Git Bash 没有 zip） |

`package/`

| 文件 | 用途 |
| --- | --- |
| `package-deb-rpm.sh` | nfpm 出 deb/rpm，架构与 glibc 下限从二进制本身推导 |
| `package-appimage.sh` | appimagetool 出 AppImage，必须在目标架构上跑 |
| `install-nfpm.sh` / `install-appimagetool.sh` | 装打包工具（含 nfpm 的 checksums 校验） |
| `gen-msix-staging.py` | 把商店标识渲染进 MSIX 清单并铺好暂存目录，Linux 上也能跑（target triple → MSIX 架构的映射只在这里） |
| `package-msix.ps1` | MSIX 打包编排：期望架构取自 targets.json，调 winapp 生成图标/打包/bundle，断言产物 |

`nightly/`

| 文件 | 用途 |
| --- | --- |
| `resolve-nightly.sh` | gate：main HEAD 是否不同于上次成功 Nightly，并计算 `X.Y.Z-nightly.YYYYMMDD.RUN` |
| `mark-nightly.sh` | 线上回验成功后才把 `nightly-commit` 标记写进 Release body，供下次 gate 判定 |

`publish/`

| 文件 | 用途 |
| --- | --- |
| `create-release.sh` | 幂等地创建或修补 GitHub Release（重跑走 `upload --clobber`） |
| `publish-nightly.sh` | 创建/更新滚动 `nightly` 预发布，资产和清单以 `--clobber` 覆盖 |
| `gen-update-manifest.py` | 从 `dist/` 的最终归档生成 `latest.json` |
| `render-pkgbuild.sh` | 按 channel 渲染正式版 `cam4u-bin` 或 Nightly `cam4u-nightly-bin` 的 PKGBUILD：下载归档、校验布局、算 SHA-256；Nightly 额外核对 `nightly/latest.json` 的版本与资产摘要并对 CDN 陈旧做有限重试；模板字段契约由 `verify-inputs.sh` 检查，渲染后断言占位符替换、`pkgname` / `pkgver` / `sha256sums` / `source`；stdout 输出 `pkgname` / `version` / `sha256` / `commit_message` |

`publish-aur.yml` 的并发按 channel 分组（稳定版与 Nightly 分开），同一包的推送串行，
两个包互不阻塞。Nightly 推送前还会通过 GitHub Release API 确认发布已完成并带成功构建
标记，再复核 CDN 清单的版本与归档摘要。

## 命名约定

- workflow artifact 名直接使用 target triple，例如 `cam4u-x86_64-unknown-linux-gnu`。
- 发布资产名由 `targets.json` 推导，不再手写清单。
- Release 说明完全由 GitHub 自动生成。
- 图标不在这个目录：品牌资源统一放在仓库根目录的 `assets/`。

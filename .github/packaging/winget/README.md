# WinGet 发布

WinGet 的自动更新由 `.github/workflows/winget.yml` 完成，但它**只能更新已经存在于
winget-pkgs 的包**。因此首次发布需要手动提交一版 manifest，之后每个 `v*` Release
都会自动提 PR。

## 一次性准备

1. Fork [`microsoft/winget-pkgs`](https://github.com/microsoft/winget-pkgs) 到
   `bookshiyi` 账号下（`winget.yml` 里的 `fork-user` 默认就是 `bookshiyi`）。
2. 创建一个 **classic** GitHub Personal Access Token，勾选：
   - `public_repo`
   - `workflow`

   然后在仓库 Settings → Secrets and variables → Actions 中添加 secret
   `WINGET_TOKEN`。fine-grained PAT 目前不被 `winget-releaser` 支持。
3. 在仓库设置里确认 Actions 允许创建 PR（默认允许）。

> 建议先完成下面的“首次提交”，再配置 `WINGET_TOKEN` 并打下一个 tag。
> 在包还不存在时配置 token，第一次 release 的 WinGet job 会失败。

## 首次提交

先发布一个正常版本（例如 `v0.1.0`），然后生成 manifest：

```bash
# 需要 gh CLI 已登录，并且 release 已经发布
./.github/packaging/winget/generate-manifests.sh v0.1.0
```

脚本会下载两个 Windows zip、计算 SHA256，并在
`.github/packaging/winget/Bookshiyi.Cam4u/0.1.0/` 生成三个 YAML。

提交到 winget-pkgs：

```bash
wingetcreate submit .github/packaging/winget/Bookshiyi.Cam4u/0.1.0 --token <你的 PAT>
```

或者手动把这三个文件按 winget-pkgs 的目录结构提交 PR：

```
manifests/b/Bookshiyi/Cam4u/0.1.0/
```

首次 PR 会经过 winget-pkgs 的自动校验和人工审核，通过后即可用：

```powershell
winget install Bookshiyi.Cam4u
```

## 后续自动更新

首次版本合并后，配置好 `WINGET_TOKEN`，之后推送 `v*` tag 时
`.github/workflows/release.yml` 会在创建 Release 后自动调用 `winget.yml`，
把新的 Windows x64 / arm64 产物更新到 winget-pkgs。

也可以手动触发：

```bash
gh workflow run winget.yml -f tag=v0.1.1
```

## 注意事项

- WinGet 不收费，也不需要微软开发者账号；只需要 GitHub 账号和上面的一次性配置。
- 包标识符当前为 `Bookshiyi.Cam4u`，如果之后要改，需要同时修改
  `winget.yml`、生成脚本和已提交的 manifest。
- Windows 二进制未做代码签名时，用户可能看到 SmartScreen 提示；这不影响
  WinGet 收录，但会影响首次运行体验。

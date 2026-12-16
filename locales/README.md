# 界面文案

`rust_i18n::i18n!("locales", fallback = "en")` 在编译期递归合并这里的文件，
所以运行时不读取磁盘，也不需要把 YAML 一起打包。

## 目录结构

文案按 **语言 → 领域** 组织：

```text
locales/
  en/
    ui.en.yml          # 通用界面：侧栏、设置、磁贴、通知、截图/录像
    control.en.yml     # 相机控制项名称、tooltip 说明、枚举模式值
    update.en.yml      # 软件更新流程和错误
  zh-CN/
    ui.zh-CN.yml
    control.zh-CN.yml
    update.zh-CN.yml
```

文件名必须是 `<领域>.<locale>.yml`。rust-i18n 用文件名的最后一段识别 locale，
例如 `control.zh-CN.yml` 属于 `zh-CN`。新增领域时创建 `foo.<locale>.yml` 即可；
两种语言的 key 结构必须一致，`cargo test --test consistency` 会检查。

## 新增文案

1. 在 `locales/en/<领域>.en.yml` 和 `locales/zh-CN/<领域>.zh-CN.yml` 添加同一个 key。
2. 代码里用 `t!("<领域>.<key>")` 或 `t!("<领域>.<key>", name = value)`。
3. 含 `%{name}` 的文案在调用时传同名参数；专有名词（`ffmpeg`、`Release`、
   码制名称等）保持原文。
4. 修改后在增量构建中没生效时，`touch src/lib.rs` 或 `cargo clean -p cam4u`。

## 相机控制项

`control.<id>` 是显示名称，`control.<id>_desc` 是设置面板信息按钮的 tooltip。
同一个 `ControlId` 在不同后端可能含义不同，因此 `src/domain/control.rs` 的
`DRIVER_KEYS` 会先把驱动名称（如 macOS 的 `TorchMode`、Linux 的
`White Balance, Automatic`、`Zoom, Absolute`）归一化，再映射到更具体的 key。
新增驱动名称时同时补充两种语言的 `_desc`，并运行 `cargo test -p cam4u domain::control`。

新增语言：复制 `locales/en/` 为 `locales/<locale>/`，重命名文件后缀，然后在
`src/i18n.rs` 的 `Language` 中加入映射。

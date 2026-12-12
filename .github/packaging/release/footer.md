- Linux：需要 Vulkan、X11 或 Wayland；录像功能需要 `ffmpeg` 在 `PATH` 中。
- macOS：解压后打开 `cam4u.app`；首次运行需允许相机权限（已包含 `NSCameraUsageDescription`）。如果系统阻止，请到“系统设置 → 隐私与安全性 → 相机”手动允许；录像功能需要 `ffmpeg`。
- Windows：使用系统相机驱动；录像功能需要 `ffmpeg` 在 `PATH` 中。

Linux / Windows 解压后直接运行 `cam4u`（Windows 为 `cam4u.exe`）；macOS 打开 `cam4u.app`。

校验构建来源：`gh attestation verify <下载的文件> --repo bookshiyi/cam4u`。

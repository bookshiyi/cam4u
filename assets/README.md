# 品牌资源

- `icon.svg` 是唯一母版；`icon.png`（256×256）由它导出，供只能吃位图的地方使用
  （AppImage 的 `.DirIcon`、hicolor 的 `256x256`）。改图标时先改 SVG，再重新导出：

  ```bash
  rsvg-convert -w 256 -h 256 -o assets/icon.png assets/icon.svg
  ```

- 打包脚本按目录约定取用：Linux 用 SVG 进 `hicolor/scalable`，PNG 进
  `hicolor/256x256`；以后 macOS 的 `.icns`、Windows 的 `.ico` 也从同一份 SVG 派生。

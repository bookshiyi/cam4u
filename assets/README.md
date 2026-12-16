# 品牌资源

- `icon.svg` 是唯一母版；`icon.png`（256×256）由它导出，供只能吃位图的地方使用
  （AppImage 的 `.DirIcon`、hicolor 的 `256x256`）。改图标时先改 SVG，再重新导出：

  ```bash
  rsvg-convert -w 256 -h 256 -o assets/icon.png assets/icon.svg
  ```

- `icon.icns`（macOS）由同一份 SVG 派生，打包时以 `cam4u.icns` 的名字放进
  `cam4u.app/Contents/Resources/`，并由 `Info.plist` 的 `CFBundleIconFile` 指过去。
  重新生成（任选一台有 ImageMagick 的机器，ICNS 容器是纯 PNG 条目）：

  ```bash
  magick -background none -density 1024 assets/icon.svg -resize 1024x1024 -depth 8 -strip /tmp/icon1024.png
  # 再把 /tmp/icon1024.png 缩放成 16/32/64/128/256/512/1024，
  # 以 icp4/icp5/icp6/ic07/ic08/ic09/ic10 类型写进 ICNS 容器。
  ```

  在 macOS 上也可以直接 `iconutil -c icns` 生成，效果相同。

- 打包脚本按目录约定取用：Linux 用 SVG 进 `hicolor/scalable`，PNG 进
  `hicolor/256x256`；Windows 的 MSIX 图标由 `winapp manifest update-assets`
  在打包时从 `icon.svg` 矢量派生全套尺寸变体，仓库里不再保存那些变体。

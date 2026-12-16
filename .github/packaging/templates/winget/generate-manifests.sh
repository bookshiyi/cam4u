#!/usr/bin/env bash
# 为已经发布的 tag 生成 WinGet 三件套 manifest。
#
# 用法：.github/packaging/templates/winget/generate-manifests.sh vX.Y.Z
# 输出到仓库根目录下被 gitignore 的 winget-manifests/，不污染 templates/。
# 依赖：gh（已登录）、sha256sum 或 shasum
set -euo pipefail

tag="${1:?usage: .github/packaging/templates/winget/generate-manifests.sh <tag, e.g. vX.Y.Z>}"
if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "invalid tag '$tag' (expected vX.Y.Z)" >&2
    exit 1
fi
version="${tag#v}"
repo="${GITHUB_REPOSITORY:-bookshiyi/cam4u}"
identifier="Bookshiyi.Cam4u"
publisher="bookshiyi"
manifest_version="1.28.0"
schema_base="https://aka.ms/winget-manifest"
out_dir="winget-manifests/${identifier}/${version}"
tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

x64_asset="cam4u-x86_64-pc-windows-msvc.zip"
arm64_asset="cam4u-aarch64-pc-windows-msvc.zip"

if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | awk '{print toupper($1)}'; }
else
    sha256() { shasum -a 256 "$1" | awk '{print toupper($1)}'; }
fi

echo "Downloading Windows assets for ${tag} from ${repo}..."
gh release download "$tag" --repo "$repo" \
    --pattern "$x64_asset" \
    --pattern "$arm64_asset" \
    --dir "$tmp_dir"

sha_x64="$(sha256 "$tmp_dir/$x64_asset")"
sha_arm64="$(sha256 "$tmp_dir/$arm64_asset")"
base_url="https://github.com/${repo}/releases/download/${tag}"
mkdir -p "$out_dir"

cat > "$out_dir/${identifier}.yaml" <<EOF
# yaml-language-server: \$schema=${schema_base}.version.${manifest_version}.schema.json
PackageIdentifier: ${identifier}
PackageVersion: ${version}
DefaultLocale: en-US
ManifestType: version
ManifestVersion: ${manifest_version}
EOF

cat > "$out_dir/${identifier}.installer.yaml" <<EOF
# yaml-language-server: \$schema=${schema_base}.installer.${manifest_version}.schema.json
PackageIdentifier: ${identifier}
PackageVersion: ${version}
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
  - RelativeFilePath: cam4u.exe
    PortableCommandAlias: cam4u
Installers:
  - Architecture: x64
    InstallerUrl: ${base_url}/${x64_asset}
    InstallerSha256: ${sha_x64}
  - Architecture: arm64
    InstallerUrl: ${base_url}/${arm64_asset}
    InstallerSha256: ${sha_arm64}
ManifestType: installer
ManifestVersion: ${manifest_version}
EOF

cat > "$out_dir/${identifier}.locale.en-US.yaml" <<EOF
# yaml-language-server: \$schema=${schema_base}.defaultLocale.${manifest_version}.schema.json
PackageIdentifier: ${identifier}
PackageVersion: ${version}
PackageLocale: en-US
Publisher: ${publisher}
PublisherUrl: https://github.com/${publisher}
PublisherSupportUrl: https://github.com/${repo}/issues
PackageName: cam4u
PackageUrl: https://github.com/${repo}
License: Apache-2.0
LicenseUrl: https://github.com/${repo}/blob/main/LICENSE
ShortDescription: Multi-camera USB preview app built with Rust and GPUI
Description: Multi-camera preview app for USB/UVC cameras with live metrics, screenshots and recording.
Tags:
  - camera
  - webcam
  - preview
  - usb
  - rust
  - gpui
ReleaseNotesUrl: https://github.com/${repo}/releases/tag/${tag}
ManifestType: defaultLocale
ManifestVersion: ${manifest_version}
EOF

echo "Generated manifests in ${out_dir}"
echo
echo "Submit with:"
echo "  wingetcreate submit ${out_dir} --token <YOUR_PAT>"

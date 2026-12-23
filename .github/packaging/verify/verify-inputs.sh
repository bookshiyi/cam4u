#!/usr/bin/env bash
# 校验仓库里会被发布链路消费的静态输入。全部都不需要编译，目的是让
# "引号打错"、"清单格式写坏"、"workflow 引用了不存在的路径"在 PR 阶段就失败，
# 而不是等 60 分钟的构建跑完才在打包步骤炸掉。
#
# 用法：verify-inputs.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
fail=0
section_fail=0
skipped=""
err() { echo "::error::$*" >&2; fail=1; section_fail=1; }
# 每段检查开始前调用 begin，note 只反映这一段有没有出错，
# 避免前面失败把后面本来通过的检查也标成 FAILED。
begin() { section_fail=0; }
note() {
    if [ "$section_fail" -eq 0 ]; then
        echo "  ok: $*" >&2
    else
        echo "  FAILED: $*" >&2
    fi
}

# YAML 解析器：python3-pyyaml 优先，退回 ruby（两个都在 ubuntu runner 上）。
# 都不可用时直接失败，绝不静默跳过。
yaml_parse() {
    local file="$1"
    if [ "$yaml_parser" = python ]; then
        python3 -c 'import sys, yaml; yaml.safe_load(open(sys.argv[1], encoding="utf-8"))' "$file"
    else
        ruby -ryaml -e 'YAML.load_file(ARGV[0], aliases: true)' "$file"
    fi
}

if python3 -c 'import yaml' >/dev/null 2>&1; then
    yaml_parser=python
elif command -v ruby >/dev/null 2>&1; then
    yaml_parser=ruby
else
    echo "::error::no YAML parser available (need python3-pyyaml or ruby)" >&2
    exit 1
fi

# 0. 必需的目录必须先存在：下面的 find 在目录缺失时只会往 stderr 报错，
#    循环空跑然后打印 ok，那是最糟的失败方式。
for dir in "$root/.github/workflows" "$root/.github/actions" "$root/.github/packaging"; do
    if [ ! -d "$dir" ]; then
        err "missing directory: ${dir#"$root"/}"
    fi
done

# 1. shell 语法。发布链路的每一步都是脚本，一个引号错误就能让整条流水线
#    停在最后。AUR 的 PKGBUILD 模板（含 Nightly 模板）本身也是 shell 脚本，一起检查。
begin
shell_count=0
while IFS= read -r -d '' script; do
    bash -n "$script" || err "bash -n failed: ${script#"$root"/}"
    shell_count=$((shell_count + 1))
done < <(find "$root/.github" \( -name '*.sh' -o -name 'PKGBUILD*' \) -print0)
if [ "$shell_count" -eq 0 ]; then
    err "no shell scripts found under .github"
fi
note "all shell scripts parse ($shell_count files)"

# 2. Python 脚本可编译。用 compile() 而不是 py_compile，避免在仓库里留下 __pycache__。
begin
py_count=0
while IFS= read -r -d '' py; do
    python3 -c 'import sys; compile(open(sys.argv[1], encoding="utf-8").read(), sys.argv[1], "exec")' \
        "$py" || err "python compile failed: ${py#"$root"/}"
    py_count=$((py_count + 1))
done < <(find "$root/.github" -name '*.py' -print0)
if [ "$py_count" -eq 0 ]; then
    err "no python scripts found under .github"
fi
note "all python scripts compile ($py_count files)"

# 3. 所有 workflow / composite action 都是合法 YAML。
# 写坏一个 workflow 的后果不是"某一步失败"，而是"整个 workflow 不触发"，
# 于是 required check 永远 pending——所以在别的 workflow 里把它挡下来。
begin
yml_count=0
while IFS= read -r -d '' file; do
    yaml_parse "$file" || err "invalid YAML: ${file#"$root"/}"
    yml_count=$((yml_count + 1))
done < <(find "$root/.github/workflows" "$root/.github/actions" \
    \( -name '*.yml' -o -name '*.yaml' \) -print0)
if [ "$yml_count" -eq 0 ]; then
    err "no workflow or action files found"
fi
note "all workflows and actions parse ($yml_count files)"

begin
# 3b. 重复 key。safe_load 是 last-wins，而 Actions 遇到重复 job id 会直接
#     拒绝加载整条 workflow——这类错误在别的检查里全是绿的。
yaml_dup_rc=0
python3 "$root/.github/packaging/verify/verify-yaml.py" || yaml_dup_rc=$?
if [ "$yaml_dup_rc" -eq 0 ]; then
    note "no duplicate YAML keys"
elif [ "$yaml_dup_rc" -eq 2 ]; then
    skipped="$skipped duplicate-keys"
else
    err "duplicate or invalid YAML keys found"
    note "no duplicate YAML keys"
fi

# 4. workflow 里引用到的脚本文件必须存在（不论用什么方式调用：bash、python3、
#    变量里的解释器，或者直接 ./xxx.ps1）。重构时最容易错的就是这类路径：
#    写错一个，PR 门禁照绿，直到发布才炸。
begin
script_ref_count=0
while IFS= read -r ref; do
    script_ref_count=$((script_ref_count + 1))
    if [ ! -f "$root/$ref" ]; then
        err "script called by a workflow does not exist: $ref"
    fi
done < <(grep -rhoE '\.github/[A-Za-z0-9_./-]+\.(sh|py|ps1)' "$root/.github/workflows" \
    | sort -u)
if [ "$script_ref_count" -eq 0 ]; then
    err "no script references found in workflows; the grep may be out of date"
fi
note "all scripts called from workflows exist ($script_ref_count files)"

# 5. workflow 里通过相对路径引用的 workflow / composite action 必须存在。
begin
uses_ref_count=0
while IFS= read -r ref; do
    uses_ref_count=$((uses_ref_count + 1))
    path="${ref#./}"
    if [ ! -e "$root/$path" ]; then
        err "referenced workflow/action does not exist: $path"
    fi
done < <(grep -rhoE 'uses: \./[^[:space:]]+' "$root/.github/workflows" \
    | sed 's/^uses: //' | sort -u)
if [ "$uses_ref_count" -eq 0 ]; then
    err "no local workflow references found; workflows/ may have been emptied"
fi
note "all local workflow references resolve ($uses_ref_count files)"

begin
# 6. Info.plist 可解析，且声明的图标真实存在。
#    CFBundleIconFile 指向的 .icns 缺失时，装出来的 .app 就是一个空白通用图标，
#    而构建、签名、归档全都不会报错——必须在这里挡住。
python3 - "$root" <<'PY' || err "Info.plist is invalid or its icon asset is missing"
import pathlib
import plistlib
import sys

root = pathlib.Path(sys.argv[1])
plist = plistlib.loads(
    (root / ".github/packaging/templates/Info.plist").read_bytes()
)

icon = plist.get("CFBundleIconFile")
if not icon:
    sys.exit("Info.plist has no CFBundleIconFile; the .app would ship without an icon")
if not icon.endswith(".icns"):
    sys.exit(f"CFBundleIconFile must name an .icns file, got {icon!r}")

source = root / "assets" / "icon.icns"
if not source.is_file():
    sys.exit(f"missing icon master: {source.relative_to(root)}")

# bundle 内的文件名必须和 Info.plist 声明的一致，否则 Finder 找不到图标。
script = (root / ".github" / "packaging" / "archive" / "archive-macos.sh").read_text()
if f"Resources/{icon}" not in script:
    sys.exit(
        f"archive-macos.sh must install the icon as Resources/{icon} "
        "(that is what CFBundleIconFile points at)"
    )

PY
note "Info.plist and its icon asset"

begin
# 7. nfpm 的打包配置能被解析。
yaml_parse "$root/.github/packaging/templates/nfpm.yaml" \
    || err "nfpm.yaml is not valid YAML"
note "nfpm.yaml parses"

begin
# 8. MSIX 清单：对**每个** Windows 目标各渲染一次，并校验语义字段。
#    只验 XML well-formed 不够——Identity 缺失、架构值写错、Executable 不匹配
#    都能带着全绿门禁进构建，最后被商店拒绝。
tmp_msix="$(mktemp -d)"
trap 'rm -rf "$tmp_msix"' EXIT
# 先拿到目标列表：jq 缺失或 targets.json 不可读时显式报错，不让 while 空跑成“通过”。
windows_targets="$(jq -r '.[] | select(.platform == "windows") | .target' \
    "$root/.github/packaging/targets.json" 2>/dev/null)" || windows_targets=""
if [ -z "$windows_targets" ]; then
    err "cannot read Windows targets from targets.json (jq is required)"
fi
msix_failed=0
msix_targets=0
while IFS= read -r target; do
    [ -n "$target" ] || continue
    msix_targets=$((msix_targets + 1))
    : > "$tmp_msix/cam4u.exe"
    if ! MSSTORE_IDENTITY_NAME=Cam4u \
         MSSTORE_PUBLISHER='CN=00000000-0000-0000-0000-000000000000' \
         MSSTORE_PUBLISHER_DISPLAY_NAME=cam4u \
         python3 "$root/.github/packaging/package/gen-msix-staging.py" \
             1.2.3 "$target" "$tmp_msix/cam4u.exe" "$tmp_msix/$target"; then
        err "gen-msix-staging.py failed for $target"
        msix_failed=1
        continue
    fi

    python3 -B - "$tmp_msix/$target/Package.appxmanifest" "$target" "$root" <<'PY' \
        || { err "MSIX manifest for $target is invalid"; msix_failed=1; }
import importlib.util
import sys
import xml.etree.ElementTree as ET

manifest, target, root = sys.argv[1], sys.argv[2], sys.argv[3]

spec = importlib.util.spec_from_file_location(
    "gen_msix", f"{root}/.github/packaging/package/gen-msix-staging.py"
)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

ns = {
    "f": "http://schemas.microsoft.com/appx/manifest/foundation/windows10",
}
tree = ET.parse(manifest)
root_el = tree.getroot()

identity = root_el.find("f:Identity", ns)
if identity is None:
    sys.exit("missing <Identity>")
for attr in ("Name", "Publisher", "Version", "ProcessorArchitecture"):
    if not identity.get(attr):
        sys.exit(f"Identity missing {attr}")

# 期望架构必须从 target 字符串**独立推导**，不能复用 gen-msix-staging 的映射表
# ——否则映射表本身写错时，两边会一致地错，检查形同虚设。
if target.startswith("x86_64-"):
    expected_arch = "x64"
elif target.startswith("aarch64-"):
    expected_arch = "arm64"
else:
    sys.exit(f"cannot derive the MSIX architecture from {target}")

if module.ARCH_BY_TARGET.get(target) != expected_arch:
    sys.exit(
        f"ARCH_BY_TARGET[{target!r}] = {module.ARCH_BY_TARGET.get(target)!r}, "
        f"expected {expected_arch!r}"
    )
if identity.get("ProcessorArchitecture") != expected_arch:
    sys.exit(
        f"ProcessorArchitecture {identity.get('ProcessorArchitecture')!r} "
        f"!= {expected_arch!r} for {target}"
    )
if identity.get("Version") != "1.2.3.0":
    sys.exit(f"unexpected Version {identity.get('Version')!r}")

app = root_el.find("f:Applications/f:Application", ns)
if app is None:
    sys.exit("missing <Application>")
if app.get("Executable") != "cam4u.exe":
    sys.exit(f"Executable must be cam4u.exe, got {app.get('Executable')!r}")
if app.get("EntryPoint") != "Windows.FullTrustApplication":
    sys.exit(f"unexpected EntryPoint {app.get('EntryPoint')!r}")

if not any(
    cap.get("Name") == "runFullTrust"
    for cap in root_el.findall("f:Capabilities/*", ns)
):
    sys.exit("missing runFullTrust capability")
PY

    if [ ! -f "$tmp_msix/$target/cam4u.exe" ]; then
        err "MSIX staging for $target did not contain cam4u.exe"
        msix_failed=1
    fi
done <<< "$windows_targets"

if [ "$msix_targets" -eq 0 ]; then
    err "targets.json has no Windows target; the MSIX check would be a no-op"
fi
if [ "$msix_failed" -ne 0 ]; then
    err "one or more MSIX manifests are invalid"
fi
note "MSIX manifests render and are semantically valid ($msix_targets targets)"

begin
# 9. MSIX 图标母版。winapp 的 update-assets 按 SVG 的 viewBox / width 渲染，
#    缺少尺寸声明时它会拒绝；PNG 母版则要足够大，避免被放大。
python3 - "$root" <<'PY' || err "assets/icon.svg has no usable dimensions"
import pathlib
import re
import sys

svg = (pathlib.Path(sys.argv[1]) / "assets" / "icon.svg").read_text(encoding="utf-8")
if not re.search(r"viewBox\s*=|width\s*=", svg):
    sys.exit("icon.svg declares no viewBox or width/height")
PY
if [ ! -f "$root/assets/icon.png" ]; then
    err "missing assets/icon.png (Linux hicolor and AppImage .DirIcon need it)"
fi
note "icon masters are usable"

begin
# 10. PowerShell（workflow 内联 + 工作区里的 .ps1）和 shell 脚本一样要过语法检查。
pwsh_rc=0
python3 "$root/.github/packaging/verify/verify-pwsh.py" || pwsh_rc=$?
if [ "$pwsh_rc" -eq 0 ]; then
    note "PowerShell parses"
elif [ "$pwsh_rc" -eq 2 ]; then
    skipped="$skipped PowerShell"
else
    err "PowerShell does not parse"
    note "PowerShell parses"
fi

begin
# 11. targets.json 结构合法，且能推导出资产名。
python3 "$root/.github/packaging/verify/expected-assets.py" list 0.0.0 >/dev/null \
    || err "targets.json cannot be turned into an asset list"
# Nightly 的 --archives-only 必须正好是全量资产里的归档子集。
full_archives="$(python3 "$root/.github/packaging/verify/expected-assets.py" \
    list 0.0.0 | grep -E '\.(tar\.gz|zip)$' | sort)"
only_archives="$(python3 "$root/.github/packaging/verify/expected-assets.py" \
    --archives-only list 0.0.0 | sort)"
if [ "$full_archives" != "$only_archives" ]; then
    err "expected-assets.py --archives-only diverges from the archive subset of list"
fi
note "targets.json is usable"

begin
# 12. targets.json 的 Windows 目标必须都有 MSIX 架构映射：否则要等六平台
#     构建跑完，才在 package 阶段因为"未知 target"失败。
python3 - "$root" <<'PY' || err "targets.json has Windows targets without an MSIX architecture"
import importlib.util
import json
import pathlib
import sys

# importlib 会为被加载的模块写 .pyc；仓库里不该出现它。
sys.dont_write_bytecode = True

root = pathlib.Path(sys.argv[1])
spec = importlib.util.spec_from_file_location(
    "gen_msix", root / ".github/packaging/package/gen-msix-staging.py"
)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

targets = json.loads((root / ".github/packaging/targets.json").read_text())
windows = {t["target"] for t in targets if t["platform"] == "windows"}
missing = windows - set(module.ARCH_BY_TARGET)
if missing:
    sys.exit(f"no MSIX architecture for: {sorted(missing)}")
PY
note "MSIX architecture map covers targets.json"

begin
# 13. 脚本按字面路径消费的静态输入。它们不在 workflow 的 `uses:` 里，
#     重命名后第 4/5 项都看不到，PR 全绿，直到发布时才炸。
for static in \
    .github/packaging/templates/cam4u.desktop \
    .github/packaging/templates/aur/PKGBUILD \
    .github/packaging/templates/aur/PKGBUILD-nightly \
    .github/packaging/templates/Info.plist \
    .github/packaging/templates/nfpm.yaml \
    .github/packaging/templates/msix/Package.appxmanifest \
    .github/packaging/nightly/marker.sh \
    assets/icon.svg assets/icon.png assets/icon.icns \
    LICENSE README.md; do
    [ -f "$root/$static" ] || err "missing static input: $static"
done
note "static inputs exist"

begin
# 14. AUR 模板契约。render-pkgbuild.sh 按 channel 选模板、替换占位符并显式断言
#     pkgname/pkgver/sha256sums/source；这里提前保证模板里的包名、互斥声明和
#     稳定版/滚动版语义不会写反。整行精确匹配是有意严格：这些字段是 AUR 包的发布
#     契约，改动时应同步更新模板、门禁和渲染断言，而不是让 CI 静默放过。
stable_template=.github/packaging/templates/aur/PKGBUILD
nightly_template=.github/packaging/templates/aur/PKGBUILD-nightly
grep -qxF 'pkgname=cam4u-bin' "$root/$stable_template" \
    || err "stable AUR template must declare pkgname=cam4u-bin"
grep -qxF 'pkgname=cam4u-nightly-bin' "$root/$nightly_template" \
    || err "nightly AUR template must declare pkgname=cam4u-nightly-bin"
for template in "$stable_template" "$nightly_template"; do
    grep -qxF 'pkgver=@PKGVER@' "$root/$template" \
        || err "$template is missing the pkgver placeholder"
    grep -qxF 'url="https://github.com/@REPO@"' "$root/$template" \
        || err "$template must declare url=\"https://github.com/@REPO@\""
    grep -qE '^source=.*\$url/releases/download/' "$root/$template" \
        || err "$template source line must depend on \$url"
done
grep -qxF "conflicts=('cam4u' 'cam4u-nightly-bin')" "$root/$stable_template" \
    || err "stable AUR template must conflict with cam4u-nightly-bin"
grep -qxF "conflicts=('cam4u' 'cam4u-bin')" "$root/$nightly_template" \
    || err "nightly AUR template must conflict with cam4u-bin"
grep -qxF "sha256sums=('@SHA256@')" "$root/$stable_template" \
    || err "stable AUR template must use the sha256sums placeholder"
grep -qxF "sha256sums=('SKIP')" "$root/$nightly_template" \
    || err "nightly AUR template must use SKIP checksums for the rolling source"
grep -qxF 'source=("$_pkgname-$pkgver-x86_64.tar.gz::$url/releases/download/v$pkgver/cam4u-x86_64-unknown-linux-gnu.tar.gz")' \
    "$root/$stable_template" \
    || err "stable AUR template source must point at /releases/download/v\$pkgver/cam4u-x86_64-unknown-linux-gnu.tar.gz"
grep -qxF 'source=("$_pkgname-$pkgver-x86_64.tar.gz::$url/releases/download/nightly/cam4u-x86_64-unknown-linux-gnu.tar.gz")' \
    "$root/$nightly_template" \
    || err "nightly AUR template source must point at /releases/download/nightly/cam4u-x86_64-unknown-linux-gnu.tar.gz"
note "AUR PKGBUILD templates match their channel contracts"

if [ "$fail" -ne 0 ]; then
    echo "::error::repository inputs are not publishable" >&2
    exit 1
fi
if [ -n "$skipped" ]; then
    # 跳过不等于通过：把没检查的部分明确写进结论行；CI 里不允许任何跳过。
    echo "repository inputs are valid, but these checks were SKIPPED:$skipped" >&2
    if [ "${CI:-}" = "true" ]; then
        echo "::error::checks may not be skipped in CI:$skipped" >&2
        exit 1
    fi
else
    echo "all repository inputs are valid" >&2
fi

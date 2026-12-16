<#
.SYNOPSIS
    把一个发布版本的 Windows 二进制打成一个多架构 MSIX bundle。

.DESCRIPTION
    只做编排，机械部分全部交给上游：
      - 清单渲染与商店标识校验 → package/gen-msix-staging.py
      - 图标变体                  → winapp manifest update-assets
      - 打包、按 PE 头识别架构、组合 bundle、签名 → winapp pack

    这里保留的都是"我们的契约"：期望架构来自 targets.json、每个 slice 的资产
    必须真的生成、产物文件名必须是下游 publish-msstore 依赖的名字。

    环境变量：
      MSSTORE_IDENTITY_NAME / MSSTORE_PUBLISHER / MSSTORE_PUBLISHER_DISPLAY_NAME
      MSSTORE_PFX_BASE64 / MSSTORE_PFX_PASSWORD  可选，配置了才签名

.EXAMPLE
    ./package-msix.ps1 -Version 0.2.4 -Binaries binaries -Output dist
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Binaries,
    [Parameter(Mandatory = $true)][string]$Output
)

$ErrorActionPreference = 'Stop'
# 明确假设：原生命令的非零退出码由下面的 $LASTEXITCODE 检查处理，
# 而不是由 PowerShell 自动抛错（7.4+ 的这个开关默认关闭，这里固化它）。
$PSNativeCommandUseErrorActionPreference = $false

# 从脚本位置定位仓库根，和 bash 侧脚本的 ../../.. 约定一致。
$root = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
Set-Location $root

# windows-latest 的 python3 可能是 Microsoft Store 的占位存根（退出码 9009）。
# 占位存根同样是 Application，所以只能真的跑一次来确认。
$python = $null
foreach ($candidate in 'python', 'python3') {
    if (-not (Get-Command $candidate -CommandType Application -ErrorAction SilentlyContinue)) {
        continue
    }
    & $candidate -c 'import sys' 2>$null
    if ($LASTEXITCODE -eq 0) { $python = $candidate; break }
}
if (-not $python) { throw 'no working python interpreter found' }

$targetsPath = '.github/packaging/targets.json'
$targets = Get-Content $targetsPath -Raw | ConvertFrom-Json
$windowsTargets = @($targets | Where-Object { $_.platform -eq 'windows' })
if ($windowsTargets.Count -eq 0) { throw "$targetsPath declares no Windows targets" }

# PFX 只配一半会拿错密码去解证书，且报错点在 signtool 里。放到最前面检查，
# 免得白跑两个架构的 staging。
if ([bool]$env:MSSTORE_PFX_BASE64 -ne [bool]$env:MSSTORE_PFX_PASSWORD) {
    throw 'MSSTORE_PFX_BASE64 and MSSTORE_PFX_PASSWORD must be set together'
}

# 每次从干净的目录开始：本地/自托管 runner 上的残留会让资产断言和 artifact 上传失真。
Remove-Item staging -Recurse -Force -ErrorAction SilentlyContinue
if (Test-Path $Output) {
    Get-ChildItem $Output -Force | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
}
New-Item -ItemType Directory -Force -Path $Output, staging | Out-Null

$stages = @()
foreach ($target in $windowsTargets.target) {
    $binary = Get-ChildItem $Binaries -Filter "cam4u-$target.exe" -ErrorAction SilentlyContinue
    if (-not $binary) { throw "missing Windows binary cam4u-$target.exe in $Binaries" }

    $stage = Join-Path staging $target
    $manifest = Join-Path $stage 'Package.appxmanifest'

    & $python .github/packaging/package/gen-msix-staging.py `
        $Version $target $binary.FullName $stage
    if ($LASTEXITCODE -ne 0) { throw "MSIX staging failed for $target" }

    # 用 SVG 母版：CLI 会矢量渲染，所有 scale / targetsize 都清晰，
    # 也避免 256px PNG 被放大插值。
    & winapp manifest update-assets assets/icon.svg --manifest $manifest --verbose
    if ($LASTEXITCODE -ne 0) { throw "asset generation failed for $target" }

    # update-assets 在"清单里没有资源引用"时会打印提示、返回 0、什么都不生成，
    # 之后 pack 依然会成功，问题要等到商店认证才暴露。
    foreach ($asset in 'StoreLogo.png', 'Square44x44Logo.png', 'Square150x150Logo.png') {
        if (-not (Test-Path (Join-Path $stage "Assets/$asset"))) {
            throw "update-assets did not produce Assets/$asset in $stage"
        }
    }

    $stages += $stage
}

# 多余的二进制说明构建矩阵和 targets.json 不一致，宁可失败。
$expectedNames = @($windowsTargets.target | ForEach-Object { "cam4u-$_.exe" })
$stray = @(Get-ChildItem $Binaries -File |
    Where-Object { $_.Name -like 'cam4u-*.exe' -and $_.Name -notin $expectedNames })
if ($stray.Count -gt 0) {
    throw "unexpected Windows binaries: $($stray.Name -join ', ')"
}

$bundle = Join-Path $Output "cam4u_$Version.msixbundle"

$packArgs = @('pack') + $stages + @('--output', $bundle)

$pfx = $null
if ($env:MSSTORE_PFX_BASE64) {
    $tempRoot = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
    $pfx = Join-Path $tempRoot 'msstore-signing.pfx'
    [System.IO.File]::WriteAllBytes(
        $pfx, [Convert]::FromBase64String($env:MSSTORE_PFX_BASE64))
    $packArgs += @('--cert', $pfx, '--cert-password', $env:MSSTORE_PFX_PASSWORD)
}
else {
    $packArgs += '--no-sign'
}

try {
    & winapp @packArgs
    if ($LASTEXITCODE -ne 0) { throw "winapp pack failed with exit code $LASTEXITCODE" }
}
finally {
    if ($pfx) { Remove-Item $pfx -Force -ErrorAction SilentlyContinue }
}

# 文件名是 publish-msstore 的硬契约，在这里断言比在下一个环节才发现好。
# -PathType Leaf：winapp 的 --output 也可能被当成目录名，Test-Path 对目录同样为真。
if (-not (Test-Path $bundle -PathType Leaf)) {
    throw "expected bundle was not produced as a file: $bundle"
}

# .msixbundle 就是个 zip，里面每个 slice 是一个 .msix。少了 slice 时文件名和
# 大小都"看起来对"，直到商店认证才发现缺架构，所以这里直接数一遍。
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path $bundle).Path)
try {
    $slices = @($archive.Entries | Where-Object { $_.Name -like '*.msix' }).Count
}
finally {
    $archive.Dispose()
}
if ($slices -ne $stages.Count) {
    throw "bundle contains $slices slice(s), expected $($stages.Count)"
}

Write-Host "bundle ok: $bundle ($slices slices, $((Get-Item $bundle).Length) bytes)"

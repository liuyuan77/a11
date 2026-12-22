$ErrorActionPreference = 'Stop'

# Build release binaries in the source tree, then sync only the final artifacts
# into the pangu release subfolder (<install>\pangu). Build intermediates stay in <project>\target.
# pangu.exe and its companion runtime exes live together in that subfolder; running
# pangu.exe releases them into the parent install dir (release_runtime).
# Clients (pangu/nvwa/collector) are also copied into frontend/dl so the launch page
# always serves download packages built from the same source as the server.
$project = Split-Path -Parent $PSScriptRoot
$install = 'D:\Program Files\a11'
$dlSrc = Join-Path $project 'frontend\dl'

if (-not (Test-Path -LiteralPath $install)) {
    New-Item -ItemType Directory -Path $install -Force | Out-Null
}
if (-not (Test-Path -LiteralPath $dlSrc)) {
    New-Item -ItemType Directory -Path $dlSrc -Force | Out-Null
}

$assetsSrc = Join-Path $project 'crates\pangu\assets'

Push-Location $project
try {
    # 两阶段构建：先编运行时三件套（server/collector/nvwa），再填进盘古资源目录，
    # 最后编 pangu——这样开天释放出的 exe 与本次发布同源，安装包自洽。
    cargo build --release --bin server --bin collector --bin nvwa --bin it_owner --bin it_owner-gui
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build (runtime) failed with exit code $LASTEXITCODE"
    }
    New-Item -ItemType Directory -Path $assetsSrc -Force | Out-Null
    foreach ($name in @('server.exe', 'collector.exe', 'nvwa.exe', 'it_owner.exe', 'it_owner-gui.exe')) {
        Copy-Item -LiteralPath (Join-Path $project "target\release\$name") `
                  -Destination (Join-Path $assetsSrc $name) -Force
    }
    # 资源变更会触发 build.rs 重跑，pangu 重新嵌入最新 exe。
    cargo build --release --bin pangu
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build (pangu) failed with exit code $LASTEXITCODE"
    }
}
finally {
    Pop-Location
}

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'

# 发布包目录 = <install>\pangu：pangu.exe 与配套运行时 exe（server/collector/nvwa/it_owner×2）
# 散装同放于此（12-21 定调，不 include_bytes 内嵌）。点 pangu.exe 开天时，release_runtime
# 从本子目录把程序释放到上级安装目录（服务/终端）与 IT 资源区——发版只更新发布包源。
$panguDir = Join-Path $install 'pangu'
New-Item -ItemType Directory -Path $panguDir -Force | Out-Null
foreach ($name in @('pangu.exe', 'server.exe', 'collector.exe', 'nvwa.exe', 'it_owner.exe', 'it_owner-gui.exe')) {
    $target = Join-Path $panguDir $name
    if (Test-Path -LiteralPath $target) {
        Copy-Item -LiteralPath $target -Destination (Join-Path $panguDir "$name.old-$stamp") -Force
    }
    Copy-Item -LiteralPath (Join-Path $project "target\release\$name") -Destination $target -Force
}

# Download packages served by the launch page. Keep source frontend/dl in sync
# so download packages are versioned with the frontend; no .old backups here —
# anything under dl/ is publicly downloadable. The frontend copy below carries
# these into the runtime folder.
foreach ($name in @('pangu.exe', 'nvwa.exe', 'collector.exe')) {
    Copy-Item -LiteralPath (Join-Path $project "target\release\$name") -Destination (Join-Path $dlSrc $name) -Force
}

# 前端网页核心放进发布包 pangu\frontend\（开天时 release_runtime 释放到安装目录）。
# dl/ 是约 1GB 的下载包，靠上面的 dlSrc 同步，不进发布包、不随开天复制。
$frontendDst = Join-Path $panguDir 'frontend'
New-Item -ItemType Directory -Path $frontendDst -Force | Out-Null
Get-ChildItem -LiteralPath (Join-Path $project 'frontend') -Force | Where-Object { $_.Name -ne 'dl' } | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination $frontendDst -Recurse -Force
}

Write-Host "[a11] Release synced to: $panguDir (pangu.exe + runtime exes + frontend web core)"
Write-Host "[a11] Download packages refreshed: frontend/dl (pangu, nvwa, collector)"
Write-Host "[a11] Databases and install-root runtime are untouched; run pangu.exe from the pangu subfolder to release runtime + frontend into the parent install dir."

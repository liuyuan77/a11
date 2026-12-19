$ErrorActionPreference = 'Stop'

# Build release binaries in the source tree, then sync only the final artifacts
# into the runtime folder. Build intermediates stay in <project>\target.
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

# Runtime root: server + three clients (clients can also be run directly here).
foreach ($name in @('server.exe', 'pangu.exe', 'collector.exe', 'nvwa.exe')) {
    $target = Join-Path $install $name
    if (Test-Path -LiteralPath $target) {
        Copy-Item -LiteralPath $target -Destination (Join-Path $install "$name.old-$stamp") -Force
    }
    Copy-Item -LiteralPath (Join-Path $project "target\release\$name") -Destination $target -Force
}

# IT editing plugin lives in the independent IT resource area, not the program root.
$itDir = Join-Path (Split-Path -Parent $install) ((Split-Path -Leaf $install) + '-resources\it')
New-Item -ItemType Directory -Path $itDir -Force | Out-Null
foreach ($name in @('it_owner.exe', 'it_owner-gui.exe')) {
    $target = Join-Path $itDir $name
    if (Test-Path -LiteralPath $target) {
        Copy-Item -LiteralPath $target -Destination (Join-Path $itDir "$name.old-$stamp") -Force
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

$frontendDst = Join-Path $install 'frontend'
New-Item -ItemType Directory -Path $frontendDst -Force | Out-Null
Copy-Item -Path (Join-Path $project 'frontend\*') -Destination $frontendDst -Recurse -Force

Write-Host "[a11] Release synced to: $install"
Write-Host "[a11] Download packages refreshed: frontend/dl (pangu, nvwa, collector)"
Write-Host "[a11] Database files are untouched; start.bat fixes A11_DB in this folder."

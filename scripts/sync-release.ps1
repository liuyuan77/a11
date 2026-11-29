$ErrorActionPreference = 'Stop'

# Build release binaries in the source tree, then sync only the final artifacts
# into the runtime folder. Build intermediates stay in <project>\target.
$project = Split-Path -Parent $PSScriptRoot
$install = 'D:\Program Files\a11'

if (-not (Test-Path -LiteralPath $install)) {
    New-Item -ItemType Directory -Path $install -Force | Out-Null
}

Push-Location $project
try {
    cargo build --release --bin server --bin pangu --bin asset
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
}
finally {
    Pop-Location
}

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'

foreach ($name in @('server.exe', 'pangu.exe', 'asset.exe')) {
    $target = Join-Path $install $name
    if (Test-Path -LiteralPath $target) {
        Copy-Item -LiteralPath $target -Destination (Join-Path $install "$name.old-$stamp") -Force
    }
    Copy-Item -LiteralPath (Join-Path $project "target\release\$name") -Destination $target -Force
}

$frontendDst = Join-Path $install 'frontend'
New-Item -ItemType Directory -Path $frontendDst -Force | Out-Null
Copy-Item -Path (Join-Path $project 'frontend\*') -Destination $frontendDst -Recurse -Force

Write-Host "[a11] Release synced to: $install"
Write-Host "[a11] Database files are untouched; start.bat fixes A11_DB in this folder."

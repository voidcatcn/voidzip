param(
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

Push-Location $root
try {
    if (-not $Uninstall) {
        cargo build --release -p voidzip
        if ($LASTEXITCODE -ne 0) { throw "构建 VoidZip 失败" }
        cargo build --release --manifest-path "windows/shell/Cargo.toml" --target-dir "target"
        if ($LASTEXITCODE -ne 0) { throw "构建 Shell 扩展失败" }
    }

    $exe = Join-Path $root "target/release/voidzip.exe"
    if (-not (Test-Path -LiteralPath $exe)) {
        throw "未找到 $exe"
    }

    $argument = if ($Uninstall) { "--uninstall-shell-menu" } else { "--install-shell-menu" }
    & $exe $argument
    if ($LASTEXITCODE -ne 0) {
        throw "VoidZip 右键菜单操作失败"
    }

    if ($Uninstall) {
        Write-Host "VoidZip 右键菜单已移除。"
    } else {
        Write-Host "VoidZip 右键菜单已启用。若资源管理器尚未刷新，请重新打开资源管理器窗口。"
    }
}
finally {
    Pop-Location
}

# ============================================================
# ImgBB Manager - Release 构建脚本（可选 UPX 压缩）
#
# 用法:
#   .\build-release.ps1        # 构建 release 并尝试 UPX 压缩
#   .\build-release.ps1 -SkipUpx   # 跳过 UPX 压缩
#
# 若未安装 UPX，可通过以下方式安装:
#   winget install upx  或  choco install upx
# ============================================================
param(
    [switch]$SkipUpx
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $root

Write-Host "==> 构建 release 版本..." -ForegroundColor Cyan
cargo +stable-x86_64-pc-windows-msvc build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build 失败" }

$exe = Join-Path $root "target\release\imgbb-manager.exe"
if (-not (Test-Path $exe)) { throw "找不到构建产物: $exe" }

$before = (Get-Item $exe).Length
Write-Host ("==> 构建完成: {0:N2} MB" -f ($before / 1MB)) -ForegroundColor Green

if ($SkipUpx) {
    Write-Host "已跳过 UPX 压缩。"
    exit 0
}

$upx = Get-Command upx -ErrorAction SilentlyContinue
if (-not $upx) {
    Write-Host "WARN: 未找到 UPX，跳过压缩。" -ForegroundColor Yellow
    Write-Host "      安装 UPX 后可获得更小的体积: winget install upx 或 choco install upx"
    exit 0
}

Write-Host "==> 使用 UPX 压缩..." -ForegroundColor Cyan
& upx --best --lzma $exe
if ($LASTEXITCODE -ne 0) { throw "UPX 压缩失败" }

$after = (Get-Item $exe).Length
Write-Host ("==> 压缩完成: {0:N2} MB -> {1:N2} MB (省 {2:N1}%)" -f ($before / 1MB), ($after / 1MB), ((1 - $after / $before) * 100)) -ForegroundColor Green

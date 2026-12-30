#requires -Version 7.0
# 兼容旧调用；构建与发布逻辑只在 shenctl 维护。
[CmdletBinding()]
param(
    [string]$Only,
    [string]$OutputDir = (Join-Path $PSScriptRoot "target/dist"),
    [string]$MonitorSource = $env:DS_MONITOR_SOURCE,
    [switch]$Offline
)
$ErrorActionPreference = "Stop"
$options = @("run", "--locked", "-p", "shenctl")
if ($Offline) { $options += "--offline" }
$options += @("--", "build", "--output-dir", [IO.Path]::GetFullPath($OutputDir))
if ($Only) { $options += $Only.ToLowerInvariant() }
if ($MonitorSource) { $options += @("--monitor-source", (Resolve-Path -LiteralPath $MonitorSource).Path) }
if ($Offline) { $options += "--offline" }
Push-Location $PSScriptRoot
try {
    & cargo @options
    if ($LASTEXITCODE) { throw "shenctl 构建失败 ($LASTEXITCODE)" }
} finally {
    Pop-Location
}

#requires -Version 7.0
# 构建目录和发布目录分离，热更新时绝不覆盖正在使用的公共引擎。
[CmdletBinding()]
param(
    [ValidateSet("admin","query","codex","image","noticer","namer","ds_monitor")][string]$Only,
    [string]$OutputDir = (Join-Path $PSScriptRoot "target/dist"),
    [string]$MonitorSource = $env:DS_MONITOR_SOURCE,
    [switch]$Offline
)
$ErrorActionPreference = "Stop"
if (-not $IsWindows) { throw "共享宿主要求 Windows 10 或更高版本" }
$output = [IO.Path]::GetFullPath($OutputDir)
$versions = @("admin","query","codex","image","noticer","namer")
if ($MonitorSource) { $versions += "ds_monitor"; $MonitorSource = (Resolve-Path -LiteralPath $MonitorSource).Path }
if ($Only -eq "ds_monitor" -and !$MonitorSource) {throw "请指定 -MonitorSource"}
$previous = @{}
foreach ($key in "RUSTFLAGS","CARGO_ENCODED_RUSTFLAGS","DS_MONITOR_SOURCE","CARGO_TARGET_DIR") { $previous[$key]=[Environment]::GetEnvironmentVariable($key) }
function Build([string[]]$Packages) {
    $options = @("build","--locked","--release","-j","4")
    if ($Offline) { $options += "--offline" }
    foreach ($pkg in $Packages) { $options += @("-p",$pkg) }
    & cargo @options
    if ($LASTEXITCODE) {throw "构建失败，未发布"}
}
function Digest([string]$File) { (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash.ToLowerInvariant() }
function Publish([string]$Source,[string]$Name) {
    $dest=Join-Path $output $Name
    $temp="$dest.$PID.tmp"
    [IO.File]::Copy($Source,$temp,$true)
    [IO.File]::Move($temp,$dest,$true)
}
Push-Location $PSScriptRoot
try {
    $env:CARGO_ENCODED_RUSTFLAGS=$null
    $env:RUSTFLAGS=$null
    $env:DS_MONITOR_SOURCE=if ($MonitorSource) { $MonitorSource } else { $null }
    $env:CARGO_TARGET_DIR=Join-Path $PSScriptRoot "target/launcher"
    if (!$Only) { Build @("shen-launcher") }
    $env:CARGO_TARGET_DIR=Join-Path $PSScriptRoot "target/shared"
    $env:RUSTFLAGS="-C prefer-dynamic"
    # 即使只发布一个子插件，也用同一依赖闭包构建，避免 Cargo 特性统一导致 ABI 漂移。
    $packages=@("plugin-host") + @(@("admin","query","codex","image","noticer","namer","ds_monitor") | ForEach-Object { $_.Replace("_","-")+"-plugin" })
    Build $packages
    $bin=Join-Path $env:CARGO_TARGET_DIR "release"
    $libdir=(& rustc --print target-libdir).Trim()
    if ($LASTEXITCODE) {throw "无法解析动态标准库"}
    $std=@(Get-ChildItem -LiteralPath $libdir -Filter "std-*.dll" -File)
    if ($std.Count -ne 1) {throw "当前工具链动态标准库不唯一"}
    $engine=Digest "$bin/shen_engine.dll"
    $runtime=Digest "$bin/shen_host.dll"
    $null=[IO.Directory]::CreateDirectory($output)
    if ($Only) {
        if ((Digest "$output/shen_engine.dll") -ne $engine -or (Digest "$output/shen_host.dll") -ne $runtime -or (Digest "$output/$($std[0].Name)") -ne (Digest $std[0].FullName)) { throw "公共构建族发生变化；请停机整组发布" }
    } else {
        Publish "$bin/shen_host.dll" "shen_host.dll"
        Publish "$bin/shen_engine.dll" "shen_engine.dll"
        Publish $std[0].FullName $std[0].Name
        Publish "$PSScriptRoot/target/launcher/release/plugin-host.exe" "plugin-host.exe"
        # 在首次构建放入默认清单；绝不覆盖部署者的启停与配置。
        if (!(Test-Path -LiteralPath "$output/shared.toml")) {
            [IO.File]::Copy("$PSScriptRoot/../docs/examples/shared.toml", "$output/shared.toml", $false)
        }
    }
    foreach ($id in $versions) {
        if ($Only -and $Only -ne $id) {continue}
        $file="$bin/shen_$id.dll"
        $manifest=@{abi=1;id=$id;engine=$engine;runtime=$runtime;sha256=(Digest $file)}
        $sidecar="$output/$id.dll.json"
        [IO.File]::WriteAllText("$sidecar.$PID.tmp",($manifest | ConvertTo-Json -Compress))
        Publish $file "$id.dll"
        [IO.File]::Move("$sidecar.$PID.tmp",$sidecar,$true)
        Write-Output "已发布 $id"
    }
} finally {
    Pop-Location
    foreach ($key in $previous.Keys) { [Environment]::SetEnvironmentVariable($key,$previous[$key]) }
}

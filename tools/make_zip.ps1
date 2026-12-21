<#
.SYNOPSIS
    把 release 可执行文件、数据包、一页说明和图标署名打包成一个 zip。

.DESCRIPTION
    zip 里只有一个文件夹 ArcRadar\，其中有 arcradar-app.exe、data\、README.txt 和
    CREDITS-icons.txt，这正是应用启动时寻找的布局（数据在可执行文件旁边）。
    署名文件是 game-icons.net 字形的 CC BY 3.0 署名，必须随 zip 一起分发。

    可执行文件需事先用 `cargo build --release -p arcradar-app` 构建。脚本会拒绝
    带 `fixture` 特性构建出来的文件，因为那个版本显示的是测试画面。

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\make_zip.ps1
    powershell -ExecutionPolicy Bypass -File tools\make_zip.ps1 -Out dist\ArcRadar-0.2.0.zip
#>
[CmdletBinding()]
param(
    [string]$Exe = "src\target\release\arcradar-app.exe",
    [string]$Data = "data",
    [string]$Note = "tools\README.txt",
    [string]$Credits = "tools\CREDITS-icons.txt",
    [string]$Out = "dist\ArcRadar.zip"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
function Resolve-RepoPath([string]$path) {
    if ([System.IO.Path]::IsPathRooted($path)) { return $path }
    return Join-Path $root $path
}

$exe = Resolve-RepoPath $Exe
$data = Resolve-RepoPath $Data
$note = Resolve-RepoPath $Note
$credits = Resolve-RepoPath $Credits
$out = Resolve-RepoPath $Out

foreach ($p in @($exe, $data, $note, $credits)) {
    if (-not (Test-Path -LiteralPath $p)) { throw "not found: $p" }
}
if (-not (Test-Path -LiteralPath (Join-Path $data "manifest.json"))) {
    throw "$data has no manifest.json: it is not a data pack"
}

# 夹具画面是测试工具，不能随包分发。选项名在每个构建的参数表里都有；夹具构建有、
# 普通构建没有的是夹具自己的提示语，它只和夹具的代码一起链接。
$binary = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($exe))
if ($binary.Contains("fixture: {}x{}, fixed strip")) {
    throw "$exe was built with the fixture feature; rebuild with: cargo build --release -p arcradar-app"
}

$stage = Join-Path ([System.IO.Path]::GetTempPath()) ("ArcRadar-zip-" + [Guid]::NewGuid().ToString("N"))
try {
    $folder = Join-Path $stage "ArcRadar"
    New-Item -ItemType Directory -Path $folder | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $folder "arcradar-app.exe")
    Copy-Item -LiteralPath $data -Destination (Join-Path $folder "data") -Recurse
    # cn-raw 是生成工具的中间产物，程序不读它，
    # 随包分发等于把国服点位原样送出去。
    $raw = Join-Path $folder "data\cn-raw"
    if (Test-Path -LiteralPath $raw) { Remove-Item -LiteralPath $raw -Recurse -Force }
    # 说明是中文文本：带上字节序标记，任何记事本都能正确打开。
    $text = Get-Content -LiteralPath $note -Raw -Encoding UTF8
    [System.IO.File]::WriteAllText((Join-Path $folder "README.txt"), $text, (New-Object System.Text.UTF8Encoding $true))
    $text = Get-Content -LiteralPath $credits -Raw -Encoding UTF8
    [System.IO.File]::WriteAllText((Join-Path $folder "CREDITS-icons.txt"), $text, (New-Object System.Text.UTF8Encoding $true))

    $outDir = Split-Path -Parent $out
    if (-not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Path $outDir | Out-Null }
    if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out }
    Compress-Archive -Path $folder -DestinationPath $out -CompressionLevel Optimal

    $files = Get-ChildItem -LiteralPath $folder -Recurse -File
    $zip = Get-Item -LiteralPath $out
    $sha = (Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Output ("zip:    {0}" -f $zip.FullName)
    Write-Output ("size:   {0:N1} MB, {1} files" -f ($zip.Length / 1MB), $files.Count)
    Write-Output ("sha256: {0}" -f $sha)
}
finally {
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
}

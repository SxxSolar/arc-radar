<#
.SYNOPSIS
    把 release 可执行文件、白名单内的数据文件和说明/许可文件打包成一个 zip。

.DESCRIPTION
    zip 里只有一个文件夹 ArcRadar\，其中有 arcradar-app.exe、data\（仅白名单文件）、
    README.txt、CREDITS-icons.txt、LICENSE-game-icons.txt、THIRD_PARTY_NOTICES.txt、LICENSE。
    数据在可执行文件旁边的 data\ 目录，正是应用启动时寻找的布局。

    可执行文件需事先用 `cargo build --release -p arcradar-app` 构建。脚本会拒绝
    带 `fixture` 特性构建出来的文件，因为那个版本显示的是测试画面。

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\make_zip.ps1
    powershell -ExecutionPolicy Bypass -File tools\make_zip.ps1 -Out dist\ArcRadar-0.1.0.zip
#>
[CmdletBinding()]
param(
    [string]$Exe = "src\target\release\arcradar-app.exe",
    [string]$Data = "data",
    [string]$Note = "tools\README.txt",
    [string]$Credits = "tools\CREDITS-icons.txt",
    [string]$ThirdPartyLicense = "THIRD_PARTY_NOTICES.txt",
    [string]$LicenseFile = "LICENSE",
    [string]$IconsLicense = "src\arcradar-app\assets\icons\LICENSE-game-icons.txt",
    [string]$Out = "dist\ArcRadar.zip"
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression.FileSystem
$root = Split-Path -Parent $PSScriptRoot
function Resolve-RepoPath([string]$path) {
    if ([System.IO.Path]::IsPathRooted($path)) { return $path }
    return Join-Path $root $path
}

function Test-AllowedDataRel([string]$rel) {
    if ([string]::IsNullOrEmpty($rel) -or $rel.Contains("\") -or $rel.StartsWith("/")) { return $false }
    $parts = $rel.Split("/")
    foreach ($p in $parts) {
        if ([string]::IsNullOrEmpty($p) -or $p -eq "." -or $p -eq ".." -or $p.StartsWith(".")) { return $false }
    }
    if ($rel -eq "manifest.json" -or $rel -eq "kinds.json") { return $true }
    if ($parts.Count -ne 2) { return $false }
    $name = $parts[1]
    if ($parts[0] -eq "cn") { return $name.EndsWith(".cn") -and $name.Length -gt 3 }
    if ($parts[0] -eq "ref") {
        return $name.EndsWith(".json") -or $name.EndsWith(".jpg") -or $name.EndsWith(".feat") -or $name.EndsWith(".corner")
    }
    return $false
}

$exe = Resolve-RepoPath $Exe
$data = Resolve-RepoPath $Data
$note = Resolve-RepoPath $Note
$credits = Resolve-RepoPath $Credits
$thirdParty = Resolve-RepoPath $ThirdPartyLicense
$licenseFilePath = Resolve-RepoPath $LicenseFile
$iconsLicensePath = Resolve-RepoPath $IconsLicense
$out = Resolve-RepoPath $Out

foreach ($p in @($exe, $data, $note, $credits, $thirdParty, $licenseFilePath, $iconsLicensePath)) {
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

    $filesManifest = New-Object System.Collections.Generic.List[object]
    $allData = Get-ChildItem -LiteralPath $data -Recurse -File | Sort-Object FullName
    foreach ($f in $allData) {
        $rel = $f.FullName.Substring($data.TrimEnd('\').Length + 1).Replace('\', '/')
        if ($rel -eq "manifest.json" -or -not (Test-AllowedDataRel $rel)) { continue }
        $dest = Join-Path (Join-Path $folder "data") ($rel.Replace('/', '\'))
        $destDir = Split-Path -Parent $dest
        if (-not (Test-Path -LiteralPath $destDir)) { New-Item -ItemType Directory -Path $destDir -Force | Out-Null }
        Copy-Item -LiteralPath $f.FullName -Destination $dest
        $bytes = [System.IO.File]::ReadAllBytes($f.FullName)
        $sha = [System.Security.Cryptography.SHA256]::Create()
        try { $hashHex = ([System.BitConverter]::ToString($sha.ComputeHash($bytes))).Replace("-", "").ToLowerInvariant() }
        finally { $sha.Dispose() }
        $filesManifest.Add([ordered]@{ path = $rel; bytes = $bytes.Length; sha256 = $hashHex })
    }

    $manifestObj = Get-Content -LiteralPath (Join-Path $data "manifest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $manifestObj.files = $filesManifest.ToArray()
    $manifestJson = $manifestObj | ConvertTo-Json -Depth 20
    $dataOutDir = Join-Path $folder "data"
    if (-not (Test-Path -LiteralPath $dataOutDir)) { New-Item -ItemType Directory -Path $dataOutDir | Out-Null }
    [System.IO.File]::WriteAllText((Join-Path $dataOutDir "manifest.json"), $manifestJson, (New-Object System.Text.UTF8Encoding $false))

    # 说明是中文文本：带上字节序标记，任何记事本都能正确打开。
    $text = Get-Content -LiteralPath $note -Raw -Encoding UTF8
    [System.IO.File]::WriteAllText((Join-Path $folder "README.txt"), $text, (New-Object System.Text.UTF8Encoding $true))
    $text = Get-Content -LiteralPath $credits -Raw -Encoding UTF8
    [System.IO.File]::WriteAllText((Join-Path $folder "CREDITS-icons.txt"), $text, (New-Object System.Text.UTF8Encoding $true))
    Copy-Item -LiteralPath $thirdParty -Destination (Join-Path $folder "THIRD_PARTY_NOTICES.txt")
    Copy-Item -LiteralPath $licenseFilePath -Destination (Join-Path $folder "LICENSE")
    Copy-Item -LiteralPath $iconsLicensePath -Destination (Join-Path $folder "LICENSE-game-icons.txt")

    $outDir = Split-Path -Parent $out
    if (-not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Path $outDir | Out-Null }
    if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Force }
    Compress-Archive -Path $folder -DestinationPath $out -CompressionLevel Optimal

    # 打包后自检：zip 内不得出现非白名单数据文件，且 manifest.files 与实际条目一致。
    $archive = [System.IO.Compression.ZipFile]::OpenRead($out)
    try {
        $seen = @{}
        $manifestInZip = $null
        foreach ($entry in $archive.Entries) {
            $n = $entry.FullName.Replace('\', '/')
            if ($n.EndsWith("/")) { continue }
            if ($n -match "(?i)(markers|cn-raw|python-prototype|tools-private|\.git)" -or
                $n.EndsWith(".py") -or $n.EndsWith(".tmp") -or $n.EndsWith(".pyc")) {
                throw "zip contains forbidden entry: $n"
            }
            if ($n.StartsWith("ArcRadar/data/")) {
                $rel = $n.Substring("ArcRadar/data/".Length)
                if (-not (Test-AllowedDataRel $rel)) { throw "zip contains non-whitelist data entry: $n" }
                if ($rel -ne "manifest.json") { $seen[$rel] = $entry }
                else {
                    $ms = New-Object System.IO.MemoryStream
                    $es = $entry.Open()
                    try { $es.CopyTo($ms) } finally { $es.Dispose() }
                    $mb = $ms.ToArray()
                    $ms.Dispose()
                    if ($mb.Length -ge 3 -and $mb[0] -eq 0xEF -and $mb[1] -eq 0xBB -and $mb[2] -eq 0xBF) {
                        throw "manifest.json inside zip must not have a UTF-8 BOM"
                    }
                    $manifestInZip = ([System.Text.Encoding]::UTF8.GetString($mb) | ConvertFrom-Json)
                }
            }
        }
        foreach ($required in @("ArcRadar/README.txt", "ArcRadar/CREDITS-icons.txt", "ArcRadar/THIRD_PARTY_NOTICES.txt", "ArcRadar/LICENSE", "ArcRadar/LICENSE-game-icons.txt")) {
            if (-not ($archive.Entries | Where-Object { $_.FullName.Replace('\', '/') -eq $required })) {
                throw "zip missing required file: $required"
            }
        }
        $listedPaths = @($manifestInZip.files | ForEach-Object { $_.path })
        if ($listedPaths.Count -ne $seen.Count) { throw "manifest.files count does not match zip data files" }
        foreach ($e in $manifestInZip.files) {
            $entry = $seen[$e.path]
            if ($null -eq $entry) { throw "manifest entry missing from zip: $($e.path)" }
            if ([int64]$entry.Length -ne [int64]$e.bytes) { throw "size mismatch in zip: $($e.path)" }
            $stream = $entry.Open()
            $sha = [System.Security.Cryptography.SHA256]::Create()
            try { $hashHex = ([System.BitConverter]::ToString($sha.ComputeHash($stream))).Replace("-", "").ToLowerInvariant() }
            finally { $sha.Dispose(); $stream.Dispose() }
            if ($hashHex -ne $e.sha256.ToLowerInvariant()) { throw "sha256 mismatch in zip: $($e.path)" }
        }
    }
    finally {
        $archive.Dispose()
    }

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

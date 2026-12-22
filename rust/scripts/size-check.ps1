# Builds the release exe, writes rust/THIRD-PARTY-NOTICES.txt, packs the release zip
# (exe + 3 manuals + LICENSE.txt + THIRD-PARTY-NOTICES.txt) into a temp folder, and checks it stays within 10 MB.
# Prints "OK <zip bytes>"; exits 1 when the zip is bigger than 10,485,760 bytes.
# Usage: powershell -File rust/scripts/size-check.ps1 [-Keep]   (-Keep leaves the zip and prints its path)
param([switch]$Keep)
$ErrorActionPreference = 'Stop'
$Limit = 10485760
$rust = Split-Path $PSScriptRoot -Parent
$repo = Split-Path $rust -Parent

Push-Location $rust
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }
    $tree = cargo tree -p mb-app -e normal,no-proc-macro --target x86_64-pc-windows-msvc --prefix none --format '{p}|{l}'
    if ($LASTEXITCODE -ne 0) { throw 'cargo tree failed' }
} finally { Pop-Location }

# ---- THIRD-PARTY-NOTICES.txt ----
$crates = $tree | ForEach-Object { $_ -replace ' \(\*\)$', '' } | Where-Object { $_ -notmatch '\(' } | Sort-Object -Unique
$registry = Get-ChildItem (Join-Path $env:USERPROFILE '.cargo\registry\src') -Directory
$sb = New-Object System.Text.StringBuilder
function Add([string]$s) { [void]$sb.Append($s.Replace("`r`n", "`n")).Append("`n") }
function Rule([string]$title) { Add ('=' * 72); Add $title; Add ('=' * 72) }

Add 'THIRD-PARTY NOTICES'
Add ''
Add 'MonitorBridge.exe is written in Rust. The Rust libraries built into it, the Pretendard font and the Slint UI'
Add 'toolkit are listed below, with the license texts their packages ship. It also carries the Stream Deck plugin'
Add 'it installs, whose bundled libraries are listed at the end.'
Add ''
Rule 'Slint (UI toolkit) - Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0'
Add 'Made with Slint - https://slint.dev'
Add 'Monitor Bridge uses Slint under the Royalty-free license (LicenseRef-Slint-Royalty-free-2.0); its text is'
Add 'included below with the i-slint-* and slint packages.'
Add ''
Rule 'Pretendard font (SIL Open Font License 1.1)'
Add ([IO.File]::ReadAllText((Join-Path $rust 'crates\mb-app\fonts\OFL.txt')))
Add ''
Rule 'Rust libraries'
foreach ($c in $crates) { $p = $c.Split('|'); Add ('{0}  ({1})' -f $p[0], $p[1]) }
Add ''

$seen = @{}
$skip = @('GPL-3.0-only.txt', 'LicenseRef-Slint-Software-3.0.md') # Slint is used under its royalty-free license
foreach ($c in $crates) {
    $name, $ver = $c.Split('|')[0].Split(' ')
    $dir = $registry | ForEach-Object { Join-Path $_.FullName ('{0}-{1}' -f $name, $ver.TrimStart('v')) } | Where-Object { Test-Path $_ } | Select-Object -First 1
    $files = @()
    if ($dir) {
        $files = @(Get-ChildItem $dir -File | Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)' })
        if (Test-Path (Join-Path $dir 'LICENSES')) { $files += @(Get-ChildItem (Join-Path $dir 'LICENSES') -File | Where-Object { $skip -notcontains $_.Name }) }
    }
    Rule ('{0} {1}  ({2})' -f $name, $ver, $c.Split('|')[1])
    if ($files.Count -eq 0) { Add 'The package ships no license file; the license named above applies (its standard text appears elsewhere in this file).'; Add ''; continue }
    foreach ($f in $files) {
        $text = [IO.File]::ReadAllText($f.FullName).Trim()
        if ($seen.ContainsKey($text)) { Add ('{0}: same text as in {1}.' -f $f.Name, $seen[$text]) }
        else { $seen[$text] = '{0} {1} ({2})' -f $name, $ver, $f.Name; Add ('--- ' + $f.Name); Add $text }
        Add ''
    }
}

# The plugin section of the C# notices (the same plugin is packed into this exe).
$csharp = [IO.File]::ReadAllText((Join-Path $repo 'THIRD-PARTY-NOTICES.txt')).Replace("`r`n", "`n")
$at = $csharp.IndexOf("================================================================`nStream Deck plugin")
if ($at -lt 0) { throw 'no Stream Deck plugin section in THIRD-PARTY-NOTICES.txt' }
Add $csharp.Substring($at).TrimEnd()
$notices = Join-Path $rust 'THIRD-PARTY-NOTICES.txt'
[IO.File]::WriteAllText($notices, $sb.ToString().Replace("`n", "`r`n"), (New-Object System.Text.UTF8Encoding $false))

# ---- zip ----
$stage = Join-Path ([IO.Path]::GetTempPath()) ('mb-size-check-' + [Guid]::NewGuid().ToString('N'))
$pack = Join-Path $stage 'pack'
New-Item -ItemType Directory -Force $pack | Out-Null
try {
    $exe = Join-Path $rust 'target\release\MonitorBridge.exe'
    Copy-Item $exe $pack
    $pdfs = @(Get-ChildItem (Join-Path $repo 'docs\manual') -Filter '*.pdf')
    if ($pdfs.Count -ne 3) { throw "expected 3 manual PDFs, found $($pdfs.Count)" }
    $pdfs | Copy-Item -Destination $pack
    Copy-Item (Join-Path $repo 'LICENSE') (Join-Path $pack 'LICENSE.txt')
    Copy-Item $notices $pack
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = Join-Path $stage 'Monitor-Bridge.zip'
    [IO.Compression.ZipFile]::CreateFromDirectory($pack, $zip, [IO.Compression.CompressionLevel]::Optimal, $false, [Text.Encoding]::UTF8)
    $size = (Get-Item $zip).Length
    Write-Host ('exe {0} bytes, notices {1} bytes' -f (Get-Item $exe).Length, (Get-Item $notices).Length)
    if ($Keep) { Write-Host "zip $zip" }
    if ($size -gt $Limit) { Write-Host "TOO BIG $size (limit $Limit)"; exit 1 }
    Write-Host "OK $size"
} finally {
    if (-not $Keep) { Remove-Item -Recurse -Force $stage }
}

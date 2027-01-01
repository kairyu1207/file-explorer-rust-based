# Builds the release zip in dist.
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"

# This variable replaces the flags in .cargo/config.toml, so crt-static is repeated. The rest removes local paths from the exe.
# Paths may contain spaces, so use the 0x1F-separated variable instead of RUSTFLAGS.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', 'target-feature=+crt-static'
    "--remap-path-prefix=$env:USERPROFILE\.cargo=cargo"
    "--remap-path-prefix=$PSScriptRoot=src"
    '-C', 'link-arg=/PDBALTPATH:%_PDB%'
) -join [char]0x1F
& $cargo build --release --locked --target-dir target\dist
if ($LASTEXITCODE) { throw 'Build failed' }
$exe = 'target\dist\release\explorer.exe'
$text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("$PSScriptRoot\$exe"))
if ($text -match 'VCRUNTIME140' -or $text.Contains($env:USERPROFILE)) { throw 'The exe still contains a runtime dependency or local paths.' }

$meta = & $cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json
$stage = "$PSScriptRoot\target\dist\zip"
if (Test-Path $stage) { Remove-Item -Recurse $stage }
New-Item -ItemType Directory $stage | Out-Null
Copy-Item $exe "$stage\rust-explorer.exe"
Copy-Item LICENSE, default-explorer.ps1, set-default.cmd, undo-default.cmd, uninstall.cmd $stage

# The library licenses require their notices to ship with the exe.
$notices = foreach ($package in $meta.packages | Where-Object source | Sort-Object name) {
    $files = Get-ChildItem (Split-Path $package.manifest_path) -Recurse -File |
        Where-Object Name -Match '^(LICEN[CS]E|COPYING|NOTICE|OFL|UFL)'
    "==== $($package.name) $($package.version) ($($package.license)) $($package.repository)"
    foreach ($file in $files) { [IO.File]::ReadAllText($file.FullName) }
}
[IO.File]::WriteAllLines("$stage\THIRD-PARTY-LICENSES.txt", [string[]]$notices)

$version = ($meta.packages | Where-Object name -EQ 'rust-desktop-tools').version
$zip = "$PSScriptRoot\dist\rust-file-explorer-v$version-x64.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive "$stage\*" $zip
Get-Item $zip | ForEach-Object { "$($_.FullName) $($_.Length)" }
(Get-FileHash $zip).Hash

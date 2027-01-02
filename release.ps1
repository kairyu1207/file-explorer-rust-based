# Builds the installer and its SHA-256 in dist. Upload both to the release: the update button downloads them.
# Needs Inno Setup 6: winget install JRSoftware.InnoSetup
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
# The library licenses require their notices to ship with the exe.
$notices = foreach ($package in $meta.packages | Where-Object source | Sort-Object name) {
    $files = Get-ChildItem (Split-Path $package.manifest_path) -Recurse -File |
        Where-Object Name -Match '^(LICEN[CS]E|COPYING|NOTICE|OFL|UFL)'
    "==== $($package.name) $($package.version) ($($package.license)) $($package.repository)"
    foreach ($file in $files) { [IO.File]::ReadAllText($file.FullName) }
}
[IO.File]::WriteAllLines("$PSScriptRoot\target\dist\THIRD-PARTY-LICENSES.txt", [string[]]$notices)

$version = ($meta.packages | Where-Object name -EQ 'rust-desktop-tools').version
$iscc = "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is not installed.' }
& $iscc /Qp "/DVersion=$version" installer\setup.iss
if ($LASTEXITCODE) { throw 'Building the installer failed' }
$setup = "$PSScriptRoot\dist\rust-explorer-setup.exe"
$hash = (Get-FileHash $setup).Hash
[IO.File]::WriteAllText("$setup.sha256", $hash)
"$setup $((Get-Item $setup).Length)"
$hash

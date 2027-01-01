# 배포용 zip을 dist에 만든다.
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"

# 이 변수는 .cargo/config.toml의 설정을 대신하므로 crt-static도 다시 적는다. 나머지는 exe에서 내 PC의 경로를 지운다.
# 경로에 공백이 있을 수 있어 RUSTFLAGS 대신 0x1F로 구분하는 변수를 쓴다.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', 'target-feature=+crt-static'
    "--remap-path-prefix=$env:USERPROFILE\.cargo=cargo"
    "--remap-path-prefix=$PSScriptRoot=src"
    '-C', 'link-arg=/PDBALTPATH:%_PDB%'
) -join [char]0x1F
& $cargo build --release --locked --target-dir target\dist
if ($LASTEXITCODE) { throw '빌드 실패' }
$exe = 'target\dist\release\explorer.exe'
$text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("$PSScriptRoot\$exe"))
if ($text -match 'VCRUNTIME140' -or $text.Contains($env:USERPROFILE)) { throw 'exe에 런타임 의존성이나 내 PC의 경로가 남아 있습니다.' }

$meta = & $cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json
$stage = "$PSScriptRoot\target\dist\zip"
if (Test-Path $stage) { Remove-Item -Recurse $stage }
New-Item -ItemType Directory $stage | Out-Null
Copy-Item $exe "$stage\파일 탐색기.exe"
Copy-Item default-explorer.ps1, set-default.cmd, undo-default.cmd $stage

# 라이브러리들의 라이선스는 exe와 함께 고지문을 배포하라고 요구한다.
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

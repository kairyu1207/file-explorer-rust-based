# 폴더·드라이브 더블클릭과 Win+E를 이 탐색기로 연결한다. 새로 빌드한 뒤 다시 실행하면 exe도 갱신된다.
# 되돌리기: powershell -ExecutionPolicy Bypass -File .\default-explorer.ps1 -Undo
param([switch]$Undo)
$ErrorActionPreference = 'Stop'
$verb = 'rust-explorer'
$saved = 'rust-explorer.previous'
$winE = 'CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}'
$dir = "$env:LOCALAPPDATA\Programs\rust-explorer"
$exe = "$dir\파일 탐색기.exe"
$classes = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Software\Classes')

function Set-Command($path, $command) {
    $key = $classes.CreateSubKey("$path\command")
    $key.SetValue('', $command)
    $key
}

if ($Undo) {
    foreach ($class in 'Directory', 'Drive') {
        $shell = $classes.OpenSubKey("$class\shell", $true)
        if (-not $shell) { continue }
        if ($shell.GetValue('') -eq $verb) {
            $previous = $shell.GetValue($saved)
            if ($null -ne $previous) { $shell.SetValue('', $previous) } else { $shell.DeleteValue('') }
        }
        $shell.DeleteValue($saved, $false)
        $shell.DeleteSubKeyTree($verb, $false)
    }
    $key = $classes.OpenSubKey("$winE\shell\opennewwindow\command")
    if ($key -and $key.GetValue('') -eq "`"$exe`"") { $classes.DeleteSubKeyTree($winE) }
}
else {
    # 배포판에서는 스크립트 옆에, 소스 폴더에서는 dist에 있다.
    $source = "$PSScriptRoot\파일 탐색기.exe"
    if (-not (Test-Path -LiteralPath $source)) { $source = "$PSScriptRoot\dist\파일 탐색기.exe" }
    if (-not (Test-Path -LiteralPath $source)) { throw "없는 파일: $source" }
    $key = $classes.OpenSubKey("$winE\shell\opennewwindow\command")
    if ($key -and $key.GetValue('') -ne "`"$exe`"") { throw 'Win+E가 이미 다른 프로그램에 연결되어 있어 멈췄습니다.' }

    # 실행 중인 exe는 덮어쓸 수 없지만 이름은 바꿀 수 있다.
    New-Item -ItemType Directory -Force $dir | Out-Null
    Get-ChildItem $dir -Filter *.old | Remove-Item -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $exe) { Move-Item -LiteralPath $exe "$exe.$([guid]::NewGuid()).old" }
    Copy-Item -LiteralPath $source $exe

    foreach ($class in 'Directory', 'Drive') {
        # 기존 "열기"는 그대로 두고 새 명령을 기본으로 정한다.
        $null = Set-Command "$class\shell\$verb" "`"$exe`" `"%1`""
        $classes.CreateSubKey("$class\shell\$verb").SetValue('', '파일 탐색기(Rust)로 열기')
        $shell = $classes.CreateSubKey("$class\shell")
        $previous = $shell.GetValue('')
        if ($null -ne $previous -and $previous -ne $verb) { $shell.SetValue($saved, $previous) }
        $shell.SetValue('', $verb)
    }
    # DelegateExecute가 비어 있어야 윈도우 기본 처리기 대신 이 명령을 쓴다.
    (Set-Command "$winE\shell\opennewwindow" "`"$exe`"").SetValue('DelegateExecute', '')
}

Add-Type -Namespace Win -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, IntPtr a, IntPtr b);'
[Win.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)   # 연결이 바뀌었다고 알림

foreach ($class in 'Directory', 'Drive') {
    $shell = $classes.OpenSubKey("$class\shell")
    $command = $classes.OpenSubKey("$class\shell\$verb\command")
    '{0}: 기본={1} 명령={2}' -f $class, $(if ($shell) { $shell.GetValue('') }), $(if ($command) { $command.GetValue('') })
}
$key = $classes.OpenSubKey("$winE\shell\opennewwindow\command")
'Win+E: {0}' -f $(if ($key) { $key.GetValue('') } else { '윈도우 기본' })
if ($Undo) { "되돌렸습니다. $dir 폴더는 탐색기 창을 모두 닫은 뒤 지워도 됩니다." }

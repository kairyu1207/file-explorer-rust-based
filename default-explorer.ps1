# Opens folders, drives and Win+E with this explorer. Run it again after a new build to update the installed exe.
# Undo: powershell -ExecutionPolicy Bypass -File .\default-explorer.ps1 -Undo
# Uninstall: the same with -Uninstall. Also deletes the installed copy and the saved settings.
param([switch]$Undo, [switch]$Uninstall)
$ErrorActionPreference = 'Stop'
$verb = 'rust-explorer'
$saved = 'rust-explorer.previous'
$winE = 'CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}'
$dir = "$env:LOCALAPPDATA\Programs\rust-explorer"
$exe = "$dir\rust-explorer.exe"
$labels = @{
    ko = '파일 탐색기(Rust)로 열기'; ja = 'ファイル エクスプローラー (Rust) で開く'
    zh = '用文件资源管理器 (Rust) 打开'; es = 'Abrir con el explorador de archivos (Rust)'
}
$label = $labels[(Get-UICulture).TwoLetterISOLanguageName]
if (-not $label) { $label = 'Open with File Explorer (Rust)' }
$classes = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Software\Classes')

function Set-Command($path, $command) {
    $key = $classes.CreateSubKey("$path\command")
    $key.SetValue('', $command)
    $key
}

if ($Uninstall) {
    # Releases before 0.2.0 used the Korean exe name.
    # The app saves its settings when it closes, and a running exe cannot be deleted.
    if (Get-Process 'rust-explorer', '파일 탐색기' -ErrorAction SilentlyContinue) {
        throw 'Close every explorer window of this app, then run this again. Nothing was changed.'
    }
    $Undo = $true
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
    if ($key -and $key.GetValue('').Contains("$dir\")) { $classes.DeleteSubKeyTree($winE) }
}
else {
    # Next to this script in a release, in target in the source tree.
    $source = "$PSScriptRoot\rust-explorer.exe"
    if (-not (Test-Path -LiteralPath $source)) { $source = "$PSScriptRoot\target\release\explorer.exe" }
    if (-not (Test-Path -LiteralPath $source)) { throw "File not found: $source" }
    $key = $classes.OpenSubKey("$winE\shell\opennewwindow\command")
    if ($key -and -not $key.GetValue('').Contains("$dir\")) { throw 'Stopped: Win+E is already assigned to another program.' }

    # A running exe cannot be overwritten, but it can be renamed.
    New-Item -ItemType Directory -Force $dir | Out-Null
    Get-ChildItem $dir -Filter *.old | Remove-Item -ErrorAction SilentlyContinue
    foreach ($old in Get-ChildItem -LiteralPath $dir -Filter *.exe) {
        Move-Item -LiteralPath $old.FullName "$($old.FullName).$([guid]::NewGuid()).old"
    }
    Copy-Item -LiteralPath $source $exe

    foreach ($class in 'Directory', 'Drive') {
        # Keep the original "open" verb and make the new one the default.
        $null = Set-Command "$class\shell\$verb" "`"$exe`" `"%1`""
        $classes.CreateSubKey("$class\shell\$verb").SetValue('', $label)
        $shell = $classes.CreateSubKey("$class\shell")
        $previous = $shell.GetValue('')
        if ($null -ne $previous -and $previous -ne $verb) { $shell.SetValue($saved, $previous) }
        $shell.SetValue('', $verb)
    }
    # An empty DelegateExecute makes Windows use this command instead of its built-in handler.
    (Set-Command "$winE\shell\opennewwindow" "`"$exe`"").SetValue('DelegateExecute', '')
}

Add-Type -Namespace Win -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, IntPtr a, IntPtr b);'
[Win.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)   # announce the changed associations

foreach ($class in 'Directory', 'Drive') {
    $shell = $classes.OpenSubKey("$class\shell")
    $command = $classes.OpenSubKey("$class\shell\$verb\command")
    '{0}: default={1} command={2}' -f $class, $(if ($shell) { $shell.GetValue('') }), $(if ($command) { $command.GetValue('') })
}
$key = $classes.OpenSubKey("$winE\shell\opennewwindow\command")
'Win+E: {0}' -f $(if ($key) { $key.GetValue('') } else { 'Windows default' })
if ($Uninstall) {
    foreach ($path in $dir, "$env:APPDATA\rust-explorer") {
        if (Test-Path -LiteralPath $path) {
            Remove-Item -LiteralPath $path -Recurse -Force
            "Deleted $path"
        }
    }
    "Uninstalled. You can now delete this folder: $PSScriptRoot"
}
elseif ($Undo) { "Restored. You can delete $dir after closing every explorer window." }

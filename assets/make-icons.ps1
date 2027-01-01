# 아이콘을 그려 .png(창), .res(exe에 넣는 리소스)를 만든다. 그림을 바꿨을 때만 실행한다.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$sizes = 16, 20, 24, 32, 40, 48, 64, 256

function New-Color($hex) { [Drawing.ColorTranslator]::FromHtml($hex) }

function New-Rounded([single]$x, [single]$y, [single]$w, [single]$h, [single]$r) {
    $p = New-Object Drawing.Drawing2D.GraphicsPath
    $d = 2 * $r
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    $p
}

function Add-Fill($g, $path, $top, $bottom) {
    $b = $path.GetBounds()
    $b.Inflate(1, 1)
    $g.FillPath((New-Object Drawing.Drawing2D.LinearGradientBrush $b, (New-Color $top), (New-Color $bottom), 90), $path)
}

# 좌표는 모두 100x100 기준
$draw = @{
    explorer = {
        param($g)
        Add-Fill $g (New-Rounded 5 14 44 40 6) '#F0A31C' '#D98A0B'   # 탭
        Add-Fill $g (New-Rounded 5 23 90 60 6) '#F0A31C' '#D98A0B'   # 뒤판
        Add-Fill $g (New-Rounded 5 33 90 54 6) '#FFE391' '#FFC42E'   # 앞판
        Add-Fill $g (New-Rounded 24 66 52 21 6) '#2FA4F0' '#0B6CC4'  # 파란 받침
        Add-Fill $g (New-Rounded 36 75 28 12.5 4) '#FFD765' '#FFC42E'
    }
    taskmgr  = {
        param($g)
        Add-Fill $g (New-Rounded 5 9 90 82 11) '#4FC3F7' '#0B5FB0'   # 테두리
        Add-Fill $g (New-Rounded 13 17 74 66 5) '#12324F' '#0A1F33'  # 화면
        $grid = New-Object Drawing.Pen (New-Color '#2B5675'), 2
        foreach ($y in 33.5, 50, 66.5) { $g.DrawLine($grid, 13, [single]$y, 87, [single]$y) }
        $points = [Drawing.PointF[]]@('13,60', '30,60', '40,32', '53,74', '64,44', '71,56', '87,56' | % {
                $x, $y = $_ -split ','; New-Object Drawing.PointF ([single]$x), ([single]$y) })
        $line = New-Object Drawing.Pen (New-Color '#7CF29A'), 7
        $line.LineJoin = 'Round'
        $g.DrawLines($line, $points)
    }
}

$rc = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\rc.exe" | Select-Object -Last 1
foreach ($name in $draw.Keys) {
    $images = foreach ($n in $sizes) {
        $bitmap = New-Object Drawing.Bitmap $n, $n
        $g = [Drawing.Graphics]::FromImage($bitmap)
        $g.SmoothingMode = 'AntiAlias'
        $g.PixelOffsetMode = 'HighQuality'
        $g.ScaleTransform($n / 100, $n / 100)
        & $draw[$name] $g
        $g.Dispose()
        $stream = New-Object IO.MemoryStream
        $bitmap.Save($stream, [Drawing.Imaging.ImageFormat]::Png)
        , $stream.ToArray()
    }
    [IO.File]::WriteAllBytes("$PSScriptRoot\$name.png", $images[-1])
    # ICO: 머리말 6바이트, 크기마다 목록 16바이트, 그 뒤에 PNG들
    $ico = "$env:TEMP\$name.ico"
    $w = New-Object IO.BinaryWriter ([IO.File]::Create($ico))
    foreach ($v in 0, 1, $sizes.Count) { $w.Write([uint16]$v) }
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $side = [byte]($sizes[$i] % 256)   # 256은 0으로 적는다
        $w.Write($side); $w.Write($side); $w.Write([uint16]0)
        $w.Write([uint16]1); $w.Write([uint16]32)
        $w.Write([uint32]$images[$i].Length); $w.Write([uint32]$offset)
        $offset += $images[$i].Length
    }
    foreach ($image in $images) { $w.Write([byte[]]$image) }
    $w.Close()
    "1 ICON `"$($ico.Replace('\', '\\'))`"" | Set-Content "$env:TEMP\$name.rc" -Encoding Default
    & $rc.FullName /nologo /fo "$PSScriptRoot\$name.res" "$env:TEMP\$name.rc"
    if ($LASTEXITCODE) { throw "rc.exe 실패: $name" }
    Remove-Item $ico, "$env:TEMP\$name.rc"
}
Get-ChildItem $PSScriptRoot | % { "$($_.Name) $($_.Length)" }

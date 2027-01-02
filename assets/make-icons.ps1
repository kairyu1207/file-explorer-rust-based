# Draws the icon and writes .png (window), .ico (installer) and .res (resource linked into the exe). Run only after changing the drawing.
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

# All coordinates are on a 100x100 canvas
$draw = @{
    explorer = {
        param($g)
        Add-Fill $g (New-Rounded 5 14 44 40 6) '#F0A31C' '#D98A0B'   # tab
        Add-Fill $g (New-Rounded 5 23 90 60 6) '#F0A31C' '#D98A0B'   # back
        Add-Fill $g (New-Rounded 5 33 90 54 6) '#FFE391' '#FFC42E'   # front
        Add-Fill $g (New-Rounded 24 66 52 21 6) '#2FA4F0' '#0B6CC4'  # blue base
        Add-Fill $g (New-Rounded 36 75 28 12.5 4) '#FFD765' '#FFC42E'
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
    # ICO: 6-byte header, 16-byte directory entry per size, then the PNGs
    $ico = "$PSScriptRoot\$name.ico"
    $w = New-Object IO.BinaryWriter ([IO.File]::Create($ico))
    foreach ($v in 0, 1, $sizes.Count) { $w.Write([uint16]$v) }
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $side = [byte]($sizes[$i] % 256)   # 256 is stored as 0
        $w.Write($side); $w.Write($side); $w.Write([uint16]0)
        $w.Write([uint16]1); $w.Write([uint16]32)
        $w.Write([uint32]$images[$i].Length); $w.Write([uint32]$offset)
        $offset += $images[$i].Length
    }
    foreach ($image in $images) { $w.Write([byte[]]$image) }
    $w.Close()
    "1 ICON `"$($ico.Replace('\', '\\'))`"" | Set-Content "$env:TEMP\$name.rc" -Encoding Default
    & $rc.FullName /nologo /fo "$PSScriptRoot\$name.res" "$env:TEMP\$name.rc"
    if ($LASTEXITCODE) { throw "rc.exe failed: $name" }
    Remove-Item "$env:TEMP\$name.rc"
}
Get-ChildItem $PSScriptRoot | % { "$($_.Name) $($_.Length)" }

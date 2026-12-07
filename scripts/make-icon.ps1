param(
    [string]$Source = (Join-Path (Split-Path -Parent $PSScriptRoot) 'YouRandy_icon.png'),
    [string]$Output = (Join-Path (Split-Path -Parent $PSScriptRoot) 'assets/yourandy.ico')
)
# Cuts the rounded tile out of the artwork, with transparent corners, and writes an icon file
# with PNG images from 16 to 256 pixels. build.rs embeds the result in yourandy.exe.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$art = [Drawing.Image]::FromFile((Resolve-Path -LiteralPath $Source).Path)
# The tile and its glow lie inside this square of the 1254-pixel artwork.
$crop = New-Object Drawing.Rectangle 118, 105, 1010, 1010
$images = foreach ($size in 16, 20, 24, 32, 40, 48, 64, 128, 256) {
    $scaled = New-Object Drawing.Bitmap $size, $size
    $g = [Drawing.Graphics]::FromImage($scaled)
    $g.InterpolationMode = 'HighQualityBicubic'; $g.PixelOffsetMode = 'Half'
    $g.DrawImage($art, (New-Object Drawing.Rectangle 0, 0, $size, $size), $crop, 'Pixel'); $g.Dispose()
    $icon = New-Object Drawing.Bitmap $size, $size, ([Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [Drawing.Graphics]::FromImage($icon)
    $g.SmoothingMode = 'AntiAlias'
    $r = $size * 0.30; $d = 2 * $r; $e = $size - 1
    $path = New-Object Drawing.Drawing2D.GraphicsPath
    $path.AddArc(0, 0, $d, $d, 180, 90); $path.AddArc($e - $d, 0, $d, $d, 270, 90)
    $path.AddArc($e - $d, $e - $d, $d, $d, 0, 90); $path.AddArc(0, $e - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    $g.FillPath((New-Object Drawing.TextureBrush $scaled), $path); $g.Dispose()
    $stream = New-Object IO.MemoryStream
    $icon.Save($stream, [Drawing.Imaging.ImageFormat]::Png)
    [pscustomobject]@{ Size = $size; Data = $stream.ToArray() }
}
$out = New-Object IO.MemoryStream
$w = New-Object IO.BinaryWriter $out
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$images.Count)
$offset = 6 + 16 * $images.Count
foreach ($image in $images) {
    $side = if ($image.Size -ge 256) { 0 } else { $image.Size }
    $w.Write([byte]$side); $w.Write([byte]$side); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]$image.Data.Length); $w.Write([uint32]$offset)
    $offset += $image.Data.Length
}
foreach ($image in $images) { $w.Write($image.Data) }
[IO.File]::WriteAllBytes($Output, $out.ToArray())
"{0}: {1} images, {2:N0} bytes" -f $Output, $images.Count, $out.Length

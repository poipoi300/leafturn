# JPEG XR fixture

`rgba-17x19.jxr` is a lossless pattern with varying alpha, written by Windows'
own encoder on Windows Server 2025. The non-square size and varying alpha
exercise row packing, channel order, and straight alpha. imagecodecs
2026.11.11 decodes it to the same pixels.

The fixture was first written by imagecodecs' encoder. WIC reported no frames
in that file. Its alpha length was wrong, and correcting only that did not help.

```powershell
Add-Type -AssemblyName PresentationCore, WindowsBase
$width, $height = 17, 19
$pixels = [byte[]]::new($width * $height * 4)
foreach ($y in 0..($height - 1)) { foreach ($x in 0..($width - 1)) {
    $at = 4 * ($y * $width + $x)
    $pixels[$at] = 160 - $x - $y            # blue
    $pixels[$at + 1] = 96 + 2 * $y          # green
    $pixels[$at + 2] = 32 + 3 * $x          # red
    $pixels[$at + 3] = 128 + 2 * $x + $y    # alpha
} }
$bitmap = [Windows.Media.Imaging.BitmapSource]::Create($width, $height, 96, 96, [Windows.Media.PixelFormats]::Bgra32, $null, $pixels, $width * 4)
$encoder = [Windows.Media.Imaging.WmpBitmapEncoder]::new()
$encoder.Lossless = $true
$encoder.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bitmap))
$file = [IO.File]::Create("$PWD/rgba-17x19.jxr")
$encoder.Save($file)
$file.Dispose()
```

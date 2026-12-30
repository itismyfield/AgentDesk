$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Handoff -Name Dpi -MemberDefinition '[DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);'
if ([Handoff.Dpi]::SetThreadDpiAwarenessContext([IntPtr](-4)) -eq [IntPtr]::Zero) { exit 1 }
$screen = [System.Windows.Forms.Screen]::AllScreens | Where-Object { $_.DeviceName -eq $env:ADK_HANDOFF_DISPLAY }
if (!$screen) { exit 1 }
$bounds = $screen.Bounds
$bitmap = [System.Drawing.Bitmap]::new($bounds.Width, $bounds.Height)
$graphics = [System.Drawing.Graphics]::FromImage($bitmap)
$graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
$graphics.Dispose()
$scale = 360.0 / [Math]::Max($bounds.Width, $bounds.Height)
$thumbnail = [System.Drawing.Bitmap]::new($bitmap, [int]($bounds.Width * $scale), [int]($bounds.Height * $scale))
$jpeg = [IO.MemoryStream]::new()
$thumbnail.Save($jpeg, [System.Drawing.Imaging.ImageFormat]::Jpeg)
$jpeg.WriteTo([Console]::OpenStandardOutput())

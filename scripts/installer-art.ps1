# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Shared Inno Setup wizard art for scripts/package.ps1 (product installer) and
# scripts/package-gpui.ps1 (gpui preview installer). Dot-source it:
#
#   . (Join-Path $PSScriptRoot 'installer-art.ps1')

# Draw the setup wizard images from the app icon so setup shows ReCraft rather than
# Inno Setup's stock images: a 240x459 image for the Welcome/Finished pages and a
# 55x55 image for the header. Both PNG (Inno Setup 6.3+ accepts PNG with alpha).
# AccentColor lets the preview installer use a different stripe colour from the
# product installer.
function New-InstallerArt {
    param(
        [Parameter(Mandatory = $true)][string]$IconPng,
        [Parameter(Mandatory = $true)][string]$ImageOut,
        [Parameter(Mandatory = $true)][string]$SmallOut,
        [string]$AccentColor = '#1EB5CD'
    )

    Add-Type -AssemblyName System.Drawing
    $panelColor = [System.Drawing.ColorTranslator]::FromHtml('#0C3A46')
    $accent = [System.Drawing.ColorTranslator]::FromHtml($AccentColor)
    $icon = [System.Drawing.Image]::FromFile($IconPng)
    try {
        $big = New-Object System.Drawing.Bitmap 240, 459, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
        $graphics = [System.Drawing.Graphics]::FromImage($big)
        try {
            $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
            $graphics.Clear($panelColor)
            $stripe = New-Object System.Drawing.SolidBrush $accent
            try { $graphics.FillRectangle($stripe, 0, 451, 240, 8) } finally { $stripe.Dispose() }
            $graphics.DrawImage($icon, 40, 150, 160, 160)
        } finally { $graphics.Dispose() }
        $big.Save($ImageOut, [System.Drawing.Imaging.ImageFormat]::Png)
        $big.Dispose()

        $small = New-Object System.Drawing.Bitmap 55, 55, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
        $graphics = [System.Drawing.Graphics]::FromImage($small)
        try {
            $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
            $graphics.Clear([System.Drawing.Color]::White)
            $graphics.DrawImage($icon, 4, 4, 47, 47)
        } finally { $graphics.Dispose() }
        $small.Save($SmallOut, [System.Drawing.Imaging.ImageFormat]::Png)
        $small.Dispose()
    } finally { $icon.Dispose() }
}

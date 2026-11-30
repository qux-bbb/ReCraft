# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Smoke test for the gpui-kit preview build (ADR-016). It boots the release
# binary, has it render a real project and hand back one frame through
# `Window::render_to_image`, then checks the frame is a plausible size. The
# point is to catch "compiles but does not start" (missing DLLs, GPU init,
# panics in the first frames) in CI and before packaging.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/smoke-gpui.ps1
#     -Project .tmp\w3-notepad.rcraft     project to open (optional)
#     -Exe     <path>                     defaults to the crate's release binary
#
# Exit code 0 = pass, 1 = fail.

[CmdletBinding()]
param(
    [string]$Project = '',
    [string]$Exe = ''
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Exe) {
    $Exe = Join-Path $repo 'crates\recraft-ui-gpui\target\release\recraft-gpui.exe'
}
if (-not (Test-Path -LiteralPath $Exe)) {
    Write-Error "missing $Exe (build it first: cargo build --release --manifest-path crates/recraft-ui-gpui/Cargo.toml)"
    exit 1
}

$shot = Join-Path ([System.IO.Path]::GetTempPath()) ("recraft-gpui-smoke-" + [guid]::NewGuid().ToString('N') + ".png")
$env:RECRAFT_GPUI_SHOT = $shot
try {
    $arguments = @()
    if ($Project) {
        if (-not (Test-Path -LiteralPath (Join-Path $repo $Project))) {
            Write-Error "project not found: $Project"
            exit 1
        }
        $arguments += (Join-Path $repo $Project)
    }

    $stdout = [System.IO.Path]::GetTempFileName()
    $stderr = [System.IO.Path]::GetTempFileName()
    $startArgs = @{
        FilePath               = $Exe
        PassThru               = $true
        RedirectStandardOutput = $stdout
        RedirectStandardError  = $stderr
    }
    if ($arguments.Count -gt 0) { $startArgs['ArgumentList'] = $arguments }
    $process = Start-Process @startArgs
    if (-not $process.WaitForExit(120000)) {
        $process.Kill()
        Write-Host "FAIL: preview did not exit within 120 s"
        exit 1
    }
    $process.Refresh()
    $exitCode = $process.ExitCode
    if ($null -ne $exitCode -and $exitCode -ne 0) {
        Write-Host "FAIL: preview exited with $exitCode"
        Write-Host "--- stdout ---"
        Get-Content -LiteralPath $stdout -ErrorAction SilentlyContinue | Select-Object -First 20
        Write-Host "--- stderr ---"
        Get-Content -LiteralPath $stderr -ErrorAction SilentlyContinue | Select-Object -First 20
        exit 1
    }
    if (-not (Test-Path -LiteralPath $shot)) {
        Write-Host "FAIL: no frame was written to $shot"
        exit 1
    }
    $bytes = (Get-Item -LiteralPath $shot).Length
    if ($bytes -lt 10240) {
        Write-Host "FAIL: frame is only $bytes bytes (window likely blank)"
        exit 1
    }
    $size = '{0:N0}' -f $bytes
    Write-Host "PASS: preview rendered a frame ($size bytes)"
    exit 0
}
finally {
    Remove-Item Env:RECRAFT_GPUI_SHOT -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $shot) { Remove-Item -LiteralPath $shot -Force }
}

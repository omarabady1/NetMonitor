<#
.SYNOPSIS
Builds NetMonitor release binaries, a portable x64 zip archive, and the
Windows Inno Setup installer into dist/.
#>
param(
    [string]$Version = "0.2.0",
    [switch]$SkipInstaller
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot

try {
    if ($env:Path -notlike "*\.cargo\bin*") {
        $env:Path += ";$env:USERPROFILE\.cargo\bin"
    }

    Write-Host "==> Building release binaries..." -ForegroundColor Cyan
    cargo build --release --workspace
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }

    $DistDir = Join-Path $RepoRoot "dist"
    $StageDir = Join-Path $DistDir "NetMonitor-$Version-x64"
    New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
    if (Test-Path $StageDir) {
        Remove-Item -Recurse -Force $StageDir
    }
    New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

    $ReleaseDir = Join-Path $RepoRoot "target\release"
    $WinDivertDir = Join-Path $RepoRoot "third_party\windivert"

    Copy-Item (Join-Path $ReleaseDir "netmonitor.exe") $StageDir
    Copy-Item (Join-Path $ReleaseDir "netmonitor-service.exe") $StageDir
    Copy-Item (Join-Path $ReleaseDir "nmctl.exe") $StageDir
    Copy-Item (Join-Path $WinDivertDir "WinDivert.dll") $StageDir
    Copy-Item (Join-Path $WinDivertDir "WinDivert64.sys") $StageDir
    Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StageDir "LICENSE.txt")
    Copy-Item (Join-Path $WinDivertDir "LICENSE") (Join-Path $StageDir "WinDivert-LICENSE.txt")

    $ZipPath = Join-Path $DistDir "NetMonitor-$Version-x64-portable.zip"
    if (Test-Path $ZipPath) {
        Remove-Item -Force $ZipPath
    }
    Write-Host "==> Creating portable archive: $ZipPath" -ForegroundColor Cyan
    Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -CompressionLevel Optimal

    if (-not $SkipInstaller) {
        $IsccCandidates = @(
            (Get-Command "iscc.exe" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source),
            "${env:LOCALAPPDATA}\Programs\Inno Setup 6\ISCC.exe",
            "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
            "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
        ) | Where-Object { $_ -and (Test-Path $_) }

        $Iscc = $IsccCandidates | Select-Object -First 1
        if (-not $Iscc) {
            Write-Warning "Inno Setup 6 (ISCC.exe) not found. Install it with: winget install --scope user JRSoftware.InnoSetup"
        } else {
            Write-Host "==> Compiling Windows installer with $Iscc..." -ForegroundColor Cyan
            $IssPath = Join-Path $RepoRoot "installer\netmonitor.iss"
            & $Iscc "/DAppVersion=$Version" $IssPath
            if ($LASTEXITCODE -ne 0) {
                throw "ISCC failed with exit code $LASTEXITCODE"
            }
        }
    }

    Write-Host "==> Release artifacts in ${DistDir}:" -ForegroundColor Green
    Get-ChildItem $DistDir -File | Select-Object Name, @{Name="SizeMB";Expression={[math]::Round($_.Length / 1MB, 2)}} | Format-Table -AutoSize
} finally {
    Pop-Location
}

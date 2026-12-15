# Install Starling on Windows 10/11 or Windows Server 2019+ (PowerShell).
#
#   From a GitHub release (recommended, no compiler):
#     $env:STARLING_REPO = "<owner>/<repo>"; powershell -ExecutionPolicy Bypass -File scripts\install.ps1
#   From this folder (builds from source; needs Rust + Visual Studio Build Tools):
#     powershell -ExecutionPolicy Bypass -File scripts\install.ps1
$ErrorActionPreference = "Stop"

$arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x86_64" }

if ($env:STARLING_REPO) {
    $name = "starling-windows-$arch.exe"
    $url = "https://github.com/$($env:STARLING_REPO)/releases/latest/download/$name"
    $dest = Join-Path $env:LOCALAPPDATA "Starling\bin"
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    $bin = Join-Path $dest "starling.exe"
    Write-Host "Downloading $url"
    Invoke-WebRequest -Uri $url -OutFile "$bin.tmp" -UseBasicParsing
    Move-Item -Force "$bin.tmp" $bin
    # Add to the user's PATH (takes effect in new terminals).
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not ($userPath -split ";" | Where-Object { $_ -eq $dest })) {
        [Environment]::SetEnvironmentVariable("Path", "$userPath;$dest", "User")
        Write-Host "Added $dest to your PATH (open a new terminal to use it)."
    }
} else {
    $src = Split-Path -Parent $PSScriptRoot
    if (-not (Test-Path (Join-Path $src "app\Cargo.toml"))) { throw "Run this from the Starling folder (app\Cargo.toml not found)." }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Write-Host "Rust isn't installed. Install it first:"
        Write-Host "  1. Visual Studio Build Tools (C++):"
        Write-Host "     winget install Microsoft.VisualStudio.2022.BuildTools --override `"--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended`""
        Write-Host "  2. Rust: winget install Rustlang.Rustup   (or https://rustup.rs)"
        Write-Host "Then open a new terminal and run this script again."
        exit 1
    }
    Write-Host "Building Starling (takes a few minutes the first time)..."
    cargo install --path (Join-Path $src "app") --locked
    if ($LASTEXITCODE -ne 0) { throw "build failed" }
    $bin = Join-Path $env:USERPROFILE ".cargo\bin\starling.exe"
}

& $bin --version
Write-Host ""
Write-Host "Installed: $bin"
Write-Host "Next:"
Write-Host "  starling init --name <device-name>"
Write-Host "  starling service install --now     # start at every logon, hidden, restarted if it stops"
Write-Host "  starling join <ticket>             # or 'starling invite' on the first device"

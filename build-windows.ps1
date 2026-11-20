# Ferrum Windows build / test / package script.
#
#   .\build-windows.ps1                 # release build (target\release\ferrum.exe)
#   .\build-windows.ps1 -Test           # cargo test --workspace (twice), then build
#   .\build-windows.ps1 -Package        # build with the embedded Linux server + portable zip + MSI (if WiX is installed)
#
# Prerequisites (see docs\WINDOWS.md): rustup with the stable-x86_64-pc-windows-msvc
# toolchain, Visual Studio Build Tools with the "Desktop development with C++" workload
# (MSVC + Windows SDK), Git for Windows (tests). Optional, for the MSI: the WiX Toolset
# `wix` on PATH. User-level install, no admin: `dotnet tool install --global wix --version 5.0.2`
# (WiX 5, MS-RL). WiX 7 also works but first requires accepting its Open Source Maintenance
# Fee EULA (`wix eula accept wix7`, see https://wixtoolset.org/osmf/): accepting it is a decision for the maintainer of the build.
# Nothing here needs administrator rights, changes PATH, the registry or system settings.

param(
    [switch]$Test,
    [switch]$Package,
    [string]$Version = "0.1.0"
)
$ErrorActionPreference = "Stop"
Set-Location -Path $PSScriptRoot

function Step($msg) { Write-Host "==> $msg" -ForegroundColor Cyan }

if ($Test) {
    foreach ($run in 1, 2) {
        Step "cargo test --workspace (run $run of 2)"
        cargo test --workspace
        if ($LASTEXITCODE -ne 0) { throw "tests failed (run $run)" }
    }
}

if ($Package) {
    # The package ships the static Linux server inside ferrum.exe (feature `embed-server`),
    # so connecting to WSL needs nothing else. The binary comes from FERRUM_EMBED_SERVER, else
    # the default build location (target\x86_64-unknown-linux-musl\release-server), else it
    # is built here through WSL with scripts/build-server.sh (a user-level command in the
    # default distribution; nothing is installed).
    $server = $env:FERRUM_EMBED_SERVER
    if (-not $server) { $server = Join-Path $PSScriptRoot "target\x86_64-unknown-linux-musl\release-server\ferrum-server" }
    if (-not (Test-Path $server)) {
        Step "building the Linux server in WSL (scripts/build-server.sh)"
        $linuxRoot = (wsl.exe -e wslpath -a "$PSScriptRoot").Trim()
        wsl.exe -e sh -c 'cd "$1" && sh scripts/build-server.sh' sh "$linuxRoot"
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $server)) { throw "no Linux server binary at $server (set FERRUM_EMBED_SERVER)" }
    }
    $env:FERRUM_EMBED_SERVER = (Resolve-Path $server).Path
    Step "cargo build --release -p ferrum --features embed-server (server: $env:FERRUM_EMBED_SERVER)"
    cargo build --release -p ferrum --features embed-server
} else {
    Step "cargo build --release -p ferrum"
    cargo build --release -p ferrum
}
if ($LASTEXITCODE -ne 0) { throw "release build failed" }
$exe = Join-Path $PSScriptRoot "target\release\ferrum.exe"
Write-Host ("ferrum.exe: {0:N1} MB" -f ((Get-Item $exe).Length / 1MB))

if ($Package) {
    $dist = Join-Path $PSScriptRoot "dist"
    New-Item -ItemType Directory -Force -Path $dist | Out-Null

    # ---- SIGNING PLACEHOLDER -------------------------------------------------------------
    # No certificate exists yet. When one does, sign here, BEFORE zipping and
    # before building the MSI, e.g.:
    #   signtool sign /fd SHA256 /tr <timestamp-url> /td SHA256 /f <cert.pfx> /p <password> $exe
    # and sign the MSI after `wix build` the same way. Do not commit certificates.
    # --------------------------------------------------------------------------------------

    Step "portable zip"
    $stage = Join-Path $dist "Ferrum-$Version-x64-portable"
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item $exe $stage
    Copy-Item (Join-Path $PSScriptRoot "docs\WINDOWS.md") (Join-Path $stage "README-WINDOWS.md")
    $zip = Join-Path $dist "Ferrum-$Version-x64-portable.zip"
    Remove-Item -Force $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
    Write-Host "zip: $zip"

    $wix = Get-Command wix -ErrorAction SilentlyContinue
    if ($wix) {
        Step "MSI (WiX)"
        $msi = Join-Path $dist "Ferrum-$Version-x64.msi"
        wix build packaging\windows\ferrum.wxs -arch x64 -d "BinDir=target\release" -d "Version=$Version" -o $msi
        if ($LASTEXITCODE -ne 0) { throw "wix build failed" }
        Write-Host "msi: $msi"
    } else {
        Write-Warning "WiX not found: skipping the MSI. User-level install: dotnet tool install --global wix --version 5.0.2"
    }
}

# Ferrum Windows build / test / package script.
#
#   .\build-windows.ps1                 # release build (target\release\ferrum.exe)
#   .\build-windows.ps1 -Test           # cargo test --workspace (twice), then build
#   .\build-windows.ps1 -Package        # build with the embedded Linux server, then dist\:
#                                       #   Ferrum-<version>-x64.msi (per-user installer, needs WiX)
#                                       #   Ferrum-<version>-x64.zip (portable)
#                                       # <version> is read from crates\ferrum\Cargo.toml.
#
# Prerequisites (see docs\WINDOWS.md): rustup with the stable-x86_64-pc-windows-msvc
# toolchain, Visual Studio Build Tools with the "Desktop development with C++" workload
# (MSVC + Windows SDK), Git for Windows (tests). Optional, for the MSI: the WiX Toolset
# `wix` on PATH. User-level install, no admin: `dotnet tool install --global wix --version 5.0.2`
# (WiX 5, MS-RL). WiX 7 also works but first requires accepting its Open Source Maintenance
# Fee EULA (`wix eula accept wix7`, see https://wixtoolset.org/osmf/): accepting it is a decision for the maintainer of the build.
# Nothing here needs administrator rights, changes PATH, the registry or system settings.
#
# Signing (optional). With -Package the script signs automatically when configured and
# otherwise skips with one line. No secret is stored in the repository: only environment
# variables are read.
#   FERRUM_SIGN=pfx    FERRUM_SIGN_PFX=<path to .pfx>  FERRUM_SIGN_PFX_PASSWORD=<password>
#   FERRUM_SIGN=azure  FERRUM_SIGN_AZURE_DLIB=<path to Azure.CodeSigning.Dlib.dll>
#                      FERRUM_SIGN_AZURE_METADATA=<metadata.json with Endpoint,
#                      CodeSigningAccountName, CertificateProfileName>; the credentials come from
#                      the usual AZURE_* variables (or `az login`) read by the Azure client library.
#   FERRUM_SIGN_TIMESTAMP_URL=<RFC 3161 server> (default: DigiCert for pfx, Microsoft for azure)
#   signtool.exe comes from PATH or the newest Windows SDK (Windows Kits\10\bin\*\x64).
# ferrum.exe is signed before it goes into the zip and the MSI; the MSI is signed after it is built;
# each signature is verified.

param(
    [switch]$Test,
    [switch]$Package,
    [string]$Version = ""
)
$ErrorActionPreference = "Stop"
Set-Location -Path $PSScriptRoot

function Step($msg) { Write-Host "==> $msg" -ForegroundColor Cyan }

if (-not $Version) {
    $m = Select-String -Path (Join-Path $PSScriptRoot "crates\ferrum\Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $m) { throw "no version in crates\ferrum\Cargo.toml" }
    $Version = $m.Matches[0].Groups[1].Value
}

# ---- signing (see the header) ----------------------------------------------------------------
$script:SignNoticeShown = $false
function Find-SignTool {
    $c = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($c) { return $c.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
    if (Test-Path $kits) {
        $f = Get-ChildItem -Path $kits -Filter signtool.exe -Recurse -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName | Select-Object -Last 1
        if ($f) { return $f.FullName }
    }
    return $null
}
function Sign-File([string]$path) {
    $mode = $env:FERRUM_SIGN
    if (-not $mode) {
        if (-not $script:SignNoticeShown) {
            Write-Host "unsigned build (SmartScreen will warn on other PCs)"
            $script:SignNoticeShown = $true
        }
        return
    }
    $tool = Find-SignTool
    if (-not $tool) { throw "FERRUM_SIGN=$mode but signtool.exe was not found (install the Windows SDK or add it to PATH)" }
    $ts = $env:FERRUM_SIGN_TIMESTAMP_URL
    switch ($mode) {
        "pfx" {
            if (-not $env:FERRUM_SIGN_PFX -or -not (Test-Path $env:FERRUM_SIGN_PFX)) { throw "FERRUM_SIGN=pfx needs FERRUM_SIGN_PFX (path to a .pfx)" }
            if (-not $env:FERRUM_SIGN_PFX_PASSWORD) { throw "FERRUM_SIGN=pfx needs FERRUM_SIGN_PFX_PASSWORD" }
            if (-not $ts) { $ts = "http://timestamp.digicert.com" }
            & $tool sign /fd SHA256 /tr $ts /td SHA256 /d "Ferrum" /f $env:FERRUM_SIGN_PFX /p $env:FERRUM_SIGN_PFX_PASSWORD $path
        }
        "azure" {
            if (-not $env:FERRUM_SIGN_AZURE_DLIB -or -not (Test-Path $env:FERRUM_SIGN_AZURE_DLIB)) { throw "FERRUM_SIGN=azure needs FERRUM_SIGN_AZURE_DLIB (Azure.CodeSigning.Dlib.dll)" }
            if (-not $env:FERRUM_SIGN_AZURE_METADATA -or -not (Test-Path $env:FERRUM_SIGN_AZURE_METADATA)) { throw "FERRUM_SIGN=azure needs FERRUM_SIGN_AZURE_METADATA (metadata.json)" }
            if (-not $ts) { $ts = "http://timestamp.acs.microsoft.com" }
            & $tool sign /v /fd SHA256 /tr $ts /td SHA256 /d "Ferrum" /dlib $env:FERRUM_SIGN_AZURE_DLIB /dmdf $env:FERRUM_SIGN_AZURE_METADATA $path
        }
        default { throw "FERRUM_SIGN must be 'pfx' or 'azure' (got '$mode')" }
    }
    if ($LASTEXITCODE -ne 0) { throw "signtool sign failed for $path" }
    & $tool verify /pa $path | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "signature verification failed for $path" }
    Write-Host "signed: $path"
}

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
    $env:FERRUM_EMBED_SERVER = (Resolve-Path $server).ProviderPath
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

    # Sign a copy, not cargo's output, BEFORE it goes into the zip and the MSI.
    $bin = Join-Path $dist "bin"
    Remove-Item -Recurse -Force $bin -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    Copy-Item $exe $bin
    # The licences of the fonts compiled into the exe travel with it (zip and MSI): OFL-1.1
    # (Inter, JetBrains Mono) and the Symbols Nerd Font's licences with its attribution NOTICE.
    Copy-Item (Join-Path $PSScriptRoot "crates\ferrum-gfx\fonts\OFL-*.txt") $bin
    Copy-Item (Join-Path $PSScriptRoot "crates\ferrum-gfx\fonts\SymbolsNerdFont-*.txt") $bin
    $pexe = Join-Path $bin "ferrum.exe"
    Sign-File $pexe

    Step "portable zip"
    $stage = Join-Path $dist "Ferrum-$Version-x64"
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item $pexe $stage
    Copy-Item (Join-Path $bin "OFL-*.txt") $stage
    Copy-Item (Join-Path $bin "SymbolsNerdFont-*.txt") $stage
    Copy-Item (Join-Path $PSScriptRoot "docs\INSTALL.md") (Join-Path $stage "INSTALL.md")
    Copy-Item (Join-Path $PSScriptRoot "docs\WINDOWS.md") (Join-Path $stage "README-WINDOWS.md")
    $zip = Join-Path $dist "Ferrum-$Version-x64.zip"
    Remove-Item -Force $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
    Remove-Item -Recurse -Force $stage
    Write-Host ("zip: {0} ({1:N1} MB)" -f $zip, ((Get-Item $zip).Length / 1MB))

    $wix = Get-Command wix -ErrorAction SilentlyContinue
    if ($wix) {
        Step "MSI (WiX)"
        $msi = Join-Path $dist "Ferrum-$Version-x64.msi"
        Remove-Item -Force $msi -ErrorAction SilentlyContinue
        wix build packaging\windows\ferrum.wxs -arch x64 -d "BinDir=$bin" -d "Version=$Version" -o $msi
        if ($LASTEXITCODE -ne 0) { throw "wix build failed" }
        Sign-File $msi
        Remove-Item -Force (Join-Path $dist "Ferrum-$Version-x64.wixpdb") -ErrorAction SilentlyContinue
        Write-Host ("msi: {0} ({1:N1} MB)" -f $msi, ((Get-Item $msi).Length / 1MB))
    } else {
        Write-Warning "WiX not found: skipping the MSI. User-level install: dotnet tool install --global wix --version 5.0.2"
    }
    Remove-Item -Recurse -Force $bin
}

# Ferrum Windows build / test / package script.
#
#   .\build-windows.ps1                 # release build (target\release\ferrum.exe)
#   .\build-windows.ps1 -Test           # cargo test --workspace (twice), then build
#   .\build-windows.ps1 -Package        # build the components (the server and the font in WSL, the four grammar
#                                       # DLLs here; all in dist\components), then the exe that carries their
#                                       # manifest, then dist\:
#                                       #   Ferrum-<version>-x64.msi (per-user installer, needs WiX)
#                                       #   Ferrum-<version>-x64.zip (portable: ferrum.exe, features\installed and a
#                                       #     marker per feature but Collaboration, components\symbols-font\ with the
#                                       #     font and its licences, components\grammars-<group>\ with the four grammar
#                                       #     DLLs, THIRD-PARTY-NOTICES.txt, ferrum-grammars-NOTICES.txt,
#                                       #     ferrum-language-servers-NOTICES.txt, LICENSE, LICENSE-MIT and LICENSE-APACHE)
#   .\build-windows.ps1 -Package -AllowNoLicense   # a LOCAL TEST run without the project's LICENSE file at the repository
#                                       # root (a release stops without it: "Add the project's LICENSE file before
#                                       # packaging a release."); prints a loud warning, the result is not to be released
#                                       # <version> is read from crates\ferrum\Cargo.toml.
#   .\build-windows.ps1 -Package -ComponentsDir <dir>   # for a machine without WSL: the server, the font and the
#                                       # language server lines are taken from <dir>, the output of
#                                       # scripts/release-components.sh on Linux for the same commit (its grammar lines,
#                                       # .so files and zip are left there: the DLLs and the Windows zip are made here).
#                                       # Every file taken is checked against the size and SHA-256 of its line. Nothing
#                                       # runs in WSL, so the two licence checks are not run either: run
#                                       # scripts/check-licenses.sh --components on dist\components, and
#                                       # scripts/check-licenses.sh, where bash and cargo are.
#
# Prerequisites: rustup with the stable-x86_64-pc-windows-msvc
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
    [switch]$AllowNoLicense,
    [string]$Version = "",
    [string]$ComponentsDir = ""
)
$ErrorActionPreference = "Stop"
Set-Location -Path $PSScriptRoot

# THE SWITCH: are the tree-sitter grammars components on Windows, as they are on Linux?
#   $false (today): the package's ferrum.exe is built with `--features gpu,bundled-grammars`: the grammars are inside the
#     exe and the app never consults the grammar loader (nothing registers a grammar source, no install prompt). The
#     four DLLs are still built, checked, hashed, written into components.tsv and the components zip, and staged in the
#     MSI and the portable zip (components\grammars-<group>\), so the layout is ready, but nothing reads them.
#   $true: ferrum.exe is built with `--features gpu` only (about 11.5 MB smaller) and loads the grammars from those DLLs.
# Flip it only when the Windows loader run has passed. The Windows grammar loader has never run on a real Windows machine.
$GrammarsAsComponents = $false
$ferrumFeatures = if ($GrammarsAsComponents) { "gpu" } else { "gpu,bundled-grammars" }

function Step($msg) { Write-Host "==> $msg" -ForegroundColor Cyan }

# The WSL steps run a script of this checkout through a NON-login bash. A login shell (`bash -l`) runs the user's
# ~/.bash_logout on exit, and a Debian/Ubuntu one runs `/usr/bin/clear_console -q` when SHLVL is 1 (as it is under
# wsl.exe), which fails in WSL; that failure becomes the shell's exit status, so a script that printed success reported
# 1. Handing SHLVL=5 across with WSLENV was tried and did not hold in a real run, so nothing here depends on the
# environment of the caller or on the logout file: no login shell, no logout file. `exec` makes the script's own
# status the status of wsl.exe. The user's ~/.profile (PATH: ~/.local/bin, ~/.cargo/bin) and ~/.cargo/env are sourced
# by hand, as a login shell would, so cargo and rustup are found as in the user's terminal. The -c string holds no
# double quote: Windows PowerShell 5.1 would drop it on the way to wsl.exe. $0 is the script, the rest its arguments.
function Invoke-WslScript([string]$script, [string[]]$scriptArgs) {
    $prologue = '[ -f ~/.profile ] && . ~/.profile; [ -f ~/.cargo/env ] && . ~/.cargo/env; exec bash $0 $@'
    wsl.exe --cd "$PSScriptRoot" -e bash -c $prologue $script @scriptArgs
}

# Every file under $srcDir into a new zip, with forward-slash entry names relative to $srcDir. Written with
# System.IO.Compression: Windows PowerShell 5.1's Compress-Archive writes backslashes, which Python's zipfile and
# bsdtar on Linux keep as part of the name. Used for the portable zip and the offline components zip.
function Write-ZipFromDirectory([string]$srcDir, [string]$zipPath) {
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    Remove-Item -Force $zipPath -ErrorAction SilentlyContinue
    $zroot = (Resolve-Path -LiteralPath $srcDir).ProviderPath.TrimEnd('\')
    $zw = [System.IO.Compression.ZipFile]::Open($zipPath, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        Get-ChildItem -LiteralPath $zroot -Recurse -File | ForEach-Object {
            $zname = $_.FullName.Substring($zroot.Length + 1).Replace('\', '/')
            [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zw, $_.FullName, $zname, [System.IO.Compression.CompressionLevel]::Optimal)
        }
    } finally { $zw.Dispose() }
}

# dumpbin.exe without a Developer PowerShell: on PATH if it is there, else the newest one in the Visual Studio Build
# Tools that vswhere.exe names, else in the standard install directories. Nothing is added to PATH or changed on the
# machine: the path is only used by this process. Returns $null when there is none.
function Find-Dumpbin {
    $c = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
    if ($c) { return [pscustomobject]@{ Path = $c.Source; How = "on PATH" } }
    $roots = @()
    $pf86 = ${env:ProgramFiles(x86)}
    if ($pf86) {
        $vswhere = Join-Path $pf86 "Microsoft Visual Studio\Installer\vswhere.exe"
        if (Test-Path -LiteralPath $vswhere) {
            $found = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
            foreach ($f in @($found)) { if ($f) { $roots += [pscustomobject]@{ Dir = "$f"; How = "found with vswhere.exe" } } }
        }
        $roots += [pscustomobject]@{ Dir = (Join-Path $pf86 "Microsoft Visual Studio\2022\BuildTools"); How = "standard Build Tools location" }
    }
    if ($env:ProgramFiles) {
        $roots += [pscustomobject]@{ Dir = (Join-Path $env:ProgramFiles "Microsoft Visual Studio\2022\BuildTools"); How = "standard Build Tools location" }
    }
    foreach ($r in $roots) {
        $msvc = Join-Path $r.Dir "VC\Tools\MSVC"
        if (-not (Test-Path -LiteralPath $msvc)) { continue }
        $d = Get-ChildItem -LiteralPath $msvc -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending |
            ForEach-Object { Join-Path $_.FullName "bin\Hostx64\x64\dumpbin.exe" } | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        if ($d) { return [pscustomobject]@{ Path = $d; How = $r.How } }
    }
    return $null
}
$script:DumpbinNoticeShown = $false

# The imports of a DLL, by dumpbin /dependents, or llvm-objdump -p when dumpbin cannot be found.
function Get-DllImports([string]$dll) {
    $dumpbin = Find-Dumpbin
    if ($dumpbin) {
        if (-not $script:DumpbinNoticeShown) { Write-Host "dumpbin: $($dumpbin.Path) ($($dumpbin.How))"; $script:DumpbinNoticeShown = $true }
        $text = & $dumpbin.Path /dependents $dll
        if ($LASTEXITCODE -ne 0) { throw "dumpbin /dependents failed for $dll" }
        return @($text | ForEach-Object { if ($_ -match '^\s+(\S+\.dll)\s*$') { $Matches[1] } })
    }
    $objdump = Get-Command llvm-objdump.exe -ErrorAction SilentlyContinue
    if ($objdump) {
        $text = & $objdump.Source -p $dll
        if ($LASTEXITCODE -ne 0) { throw "llvm-objdump -p failed for $dll" }
        # Case-sensitive and anchored: the export table prints "DLL name: <this dll>" (lower-case n), which is not an import.
        return @($text | ForEach-Object { if ($_ -cmatch '^\s+DLL Name:\s*(\S+)') { $Matches[1] } })
    }
    throw "neither dumpbin.exe nor llvm-objdump.exe is on PATH (and dumpbin.exe was not found with vswhere.exe or in the standard Build Tools location either): cannot check the imports of $dll (use a Developer PowerShell for VS, or add the rustup toolchain's lib\rustlib\x86_64-pc-windows-msvc\bin, which holds llvm-objdump.exe once `rustup component add llvm-tools` is done, to PATH)"
}

# -ComponentsDir: dist\components as the WSL step leaves it (release-components.sh --no-grammars --no-zip), made from
# a directory that script wrote on Linux. Taken over: every line of its components.tsv but the grammar lines (the
# grammars of Windows are the four DLLs built below), the file of every line taken that is not a language server (the
# servers and the font; a language server is a download and only its line is needed), the two notices and the font's
# licence files. A file whose size or SHA-256 is not that of its line stops the build.
function Import-ComponentsDir([string]$from, [string]$to) {
    if (-not (Test-Path -LiteralPath $from -PathType Container)) { throw "-ComponentsDir: $from is not a directory" }
    $src = (Resolve-Path -LiteralPath $from).ProviderPath.TrimEnd('\')
    $srcManifest = Join-Path $src "components.tsv"
    if (-not (Test-Path -LiteralPath $srcManifest) -or (Get-Item -LiteralPath $srcManifest).Length -eq 0) { throw "-ComponentsDir: no component list: $srcManifest is missing or empty" }
    if (Test-Path -LiteralPath (Join-Path $src ".incomplete")) { throw "-ComponentsDir: $src is marked .incomplete: it is not a release" }
    if (Test-Path -LiteralPath $to) {
        if ((Resolve-Path -LiteralPath $to).ProviderPath.TrimEnd('\') -ieq $src) { throw "-ComponentsDir: $src is the directory this build writes; give the directory that came from Linux" }
        # As release-components.sh does: only an empty directory or one marked as a components directory is replaced.
        if (@(Get-ChildItem -LiteralPath $to -Force).Count -ne 0 -and -not (Test-Path -LiteralPath (Join-Path $to ".ferrum-components"))) {
            throw "$to is not empty and is not a components directory (no .ferrum-components marker): move it away first"
        }
        Remove-Item -Recurse -Force -LiteralPath $to
    }
    New-Item -ItemType Directory -Force -Path $to | Out-Null
    $kept = New-Object System.Text.StringBuilder
    $taken = 0
    foreach ($raw in [System.IO.File]::ReadAllLines($srcManifest)) {
        $line = ([string]$raw).TrimEnd("`r")
        if ($line.StartsWith("grammars-")) { continue }
        [void]$kept.Append($line + "`n")
        if ($line.Trim() -eq "" -or $line.StartsWith("#") -or $line.StartsWith("lsp-")) { continue }
        $c = $line -split "`t"
        if ($c.Count -lt 4) { throw "-ComponentsDir: bad line in ${srcManifest}: $line" }
        if ($c[1] -cnotmatch '^[A-Za-z0-9_+-][A-Za-z0-9._+-]*$' -or $c[1].Contains("..")) { throw "-ComponentsDir: bad file name in ${srcManifest}: $($c[1])" }
        $f = Join-Path $src $c[1]
        if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "-ComponentsDir: $f is missing (components.tsv lists it)" }
        if ((Get-Item -LiteralPath $f).Length -ne [int64]$c[2]) { throw "-ComponentsDir: $f has not the size components.tsv lists ($($c[2]))" }
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $f).Hash.ToLowerInvariant() -cne $c[3].Trim().ToLowerInvariant()) { throw "-ComponentsDir: $f has not the SHA-256 components.tsv lists" }
        Copy-Item -LiteralPath $f -Destination (Join-Path $to $c[1])
        $taken++
    }
    if ($taken -eq 0) { throw "-ComponentsDir: $srcManifest lists no server and no font" }
    [System.IO.File]::WriteAllText((Join-Path $to "components.tsv"), $kept.ToString(), (New-Object System.Text.UTF8Encoding($false)))
    foreach ($n in "ferrum-language-servers-NOTICES.txt", "ferrum-grammars-NOTICES.txt") {
        $f = Join-Path $src $n
        if (-not (Test-Path -LiteralPath $f -PathType Leaf) -or (Get-Item -LiteralPath $f).Length -eq 0) { throw "-ComponentsDir: no $f" }
        Copy-Item -LiteralPath $f -Destination (Join-Path $to $n)
    }
    foreach ($l in @(Get-ChildItem -LiteralPath $src -Filter "SymbolsNerdFont-*.txt" -File)) { Copy-Item -LiteralPath $l.FullName -Destination (Join-Path $to $l.Name) }
    [System.IO.File]::WriteAllBytes((Join-Path $to ".ferrum-components"), (New-Object byte[] 0))
    Write-Host ("components from {0}: {1} files checked against components.tsv" -f $src, $taken)
}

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
    # A release carries the project's licence. The file needs the copyright holder's name and the year, which only the
    # maintainer can give: until it exists a release is refused. -AllowNoLicense is for local test runs only.
    $licenseFile = Join-Path $PSScriptRoot "LICENSE"
    if (-not (Test-Path -LiteralPath $licenseFile)) {
        if ($AllowNoLicense) {
            Write-Warning "-AllowNoLicense: the repository has no LICENSE file. These packages are for LOCAL TESTING ONLY; do not release them."
        } else {
            throw "$licenseFile does not exist. Add the project's LICENSE file before packaging a release. (-AllowNoLicense lets a local test run go on without it; the result must not be released.)"
        }
    }
    # A package made without the LICENSE (-AllowNoLicense) is named so it cannot pass for a release.
    $nameSuffix = if (Test-Path -LiteralPath $licenseFile) { "" } else { "-nolicense" }
    if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot "THIRD-PARTY-NOTICES.txt"))) {
        throw "THIRD-PARTY-NOTICES.txt is missing: run scripts/third-party-notices.sh --out THIRD-PARTY-NOTICES.txt in WSL"
    }
    # The Linux server is not embedded in ferrum.exe: it is a component, downloaded on demand and
    # checked against the size and SHA-256 compiled into the exe. So the package first builds the
    # components and their manifest, in WSL with scripts/release-components.sh (the static servers
    # come from scripts/build-server.sh, a user-level command; nothing is installed), into
    # dist\components of this checkout (sync-to-windows.sh excludes /dist, so it is not involved),
    # and cargo compiles dist\components\components.tsv into the exe (FERRUM_COMPONENTS_MANIFEST).
    # A package never ships without its component list: a missing or empty file stops the build.
    if (-not $ComponentsDir -and -not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
        throw "-Package needs WSL: the components (the Linux server) are built there with scripts/release-components.sh. Install WSL, or build without -Package."
    }
    $manifest = Join-Path $PSScriptRoot "dist\components\components.tsv"
    if ($ComponentsDir) {
        Step "taking the components and their manifest from $ComponentsDir (-ComponentsDir; nothing runs in WSL)"
        Import-ComponentsDir $ComponentsDir (Join-Path $PSScriptRoot "dist\components")
    } else {
        Step "building the components and their manifest in WSL (scripts/release-components.sh)"
        # Invoke-WslScript: --cd takes the Windows checkout path as one argument (spaces are fine on Windows
        # PowerShell 5.1); cargo and rustup are on PATH as in the user's terminal.
        # --no-grammars --no-zip: the Linux script writes no grammar line and no zip; the four grammar .dll, their
        # lines and the offline zip are made below, so no id is in the manifest twice and the zip holds the DLLs.
        Invoke-WslScript "scripts/release-components.sh" @("--out", "dist/components", "--target", "windows-x86_64", "--no-grammars", "--no-zip")
        if ($LASTEXITCODE -ne 0) { throw "scripts/release-components.sh failed in WSL (see its output above)" }
    }
    if (-not (Test-Path $manifest) -or (Get-Item $manifest).Length -eq 0) { throw "no component list: $manifest is missing or empty" }
    if (Test-Path (Join-Path $PSScriptRoot "dist\components\.incomplete")) { throw "dist\components is marked .incomplete: it is not a release" }
    # The language servers Ferrum can install (scripts/lsp-servers.tsv): the WSL run fetched each one for every
    # platform (Windows, Linux for WSL and remote folders, macOS), checked its SHA-256 and wrote its line. The lines
    # depend only on that list, so they are the same in the Linux and the macOS build of this release: the printed
    # SHA-256 of the lines is the value to compare. Their licence notices are beside them.
    $lspNotices = Join-Path $PSScriptRoot "dist\components\ferrum-language-servers-NOTICES.txt"
    $lspLines = @(Get-Content -LiteralPath $manifest | ForEach-Object { ([string]$_).TrimEnd("`r") } | Where-Object { $_.StartsWith("lsp-") })
    if ($lspLines.Count -eq 0) { throw "components.tsv has no language server line (lsp-*)" }
    if (-not (Test-Path -LiteralPath $lspNotices) -or (Get-Item -LiteralPath $lspNotices).Length -eq 0) { throw "no $lspNotices" }
    $lspSha = [System.Security.Cryptography.SHA256]::Create()
    try { $lspHash = ([System.BitConverter]::ToString($lspSha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes(($lspLines -join "`n") + "`n")))).Replace("-", "").ToLowerInvariant() } finally { $lspSha.Dispose() }
    Write-Host ("language server lines: {0} lines, SHA-256 of the lines {1}" -f $lspLines.Count, $lspHash)
    # The licence notices of the grammar crates and the Rust standard library, beside the DLLs and in the components zip
    # (release-components.sh writes them only when it builds the grammars itself, which it does not here).
    $grammarNotices = Join-Path $PSScriptRoot "dist\components\ferrum-grammars-NOTICES.txt"
    # (-ComponentsDir: the file came with the directory, written there by the same script.)
    if (-not $ComponentsDir) {
        Invoke-WslScript "scripts/third-party-notices.sh" @("--grammars", "--out", "dist/components/ferrum-grammars-NOTICES.txt")
        if ($LASTEXITCODE -ne 0) { throw "scripts/third-party-notices.sh --grammars failed in WSL (see its output above)" }
    }
    if (-not (Test-Path -LiteralPath $grammarNotices) -or (Get-Item -LiteralPath $grammarNotices).Length -eq 0) { throw "no $grammarNotices" }
    # ---- the grammar groups: four DLLs, built here (Linux builds the .so in release-components.sh) ----------
    # Ferrum loads each DLL with LOAD_LIBRARY_SEARCH_SYSTEM32 only, so a DLL's own imports are never looked for in
    # the user-writable store directory (a planted VCRUNTIME140.dll beside a verified grammar would load with no hash
    # check). A Rust cdylib for MSVC imports VCRUNTIME140.dll unless the CRT is static: hence +crt-static, set for these
    # four builds only (restored in finally, also when a build fails) and with their own --target-dir, so the build
    # cache of ferrum is untouched and ferrum itself is not built with it.
    $compDir = Join-Path $PSScriptRoot "dist\components"
    $grammarGroups = "web", "systems", "scripting", "data"
    $grammarTarget = Join-Path $PSScriptRoot "target\grammars"
    $grammarDlls = @{}
    Step "building the grammar DLLs (cargo build -p ferrum-grammar-pack, +crt-static)"
    # CARGO_ENCODED_RUSTFLAGS, when set, wins over RUSTFLAGS: save and clear it too, for these builds only.
    $savedRustflags = $env:RUSTFLAGS
    $savedEncodedRustflags = $env:CARGO_ENCODED_RUSTFLAGS
    try {
        Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
        $env:RUSTFLAGS = "-C target-feature=+crt-static"
        foreach ($g in $grammarGroups) {
            Write-Host "  grammars-$g"
            cargo build --release --locked -p ferrum-grammar-pack --no-default-features --features $g --target-dir $grammarTarget
            if ($LASTEXITCODE -ne 0) { throw "cargo build of the grammar DLL '$g' failed" }
            $built = Join-Path $grammarTarget "release\ferrum_grammar_pack.dll"
            if (-not (Test-Path -LiteralPath $built)) { throw "no $built after the build of '$g'" }
            $dest = Join-Path $compDir "ferrum-grammars-$g-$Version-windows-x86_64.dll"
            Copy-Item -LiteralPath $built -Destination $dest -Force
            $grammarDlls[$g] = $dest
        }
    } finally {
        if ($null -eq $savedRustflags) { Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue } else { $env:RUSTFLAGS = $savedRustflags }
        if ($null -eq $savedEncodedRustflags) { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue } else { $env:CARGO_ENCODED_RUSTFLAGS = $savedEncodedRustflags }
    }
    # The imports: none of the C runtime (it is linked in), every one an API set of the core or a file of System32.
    $system32 = Join-Path $env:SystemRoot "System32"
    foreach ($g in $grammarGroups) {
        $dll = $grammarDlls[$g]
        $imports = @(Get-DllImports $dll)
        if ($imports.Count -eq 0) { throw "found no import in $dll (the import listing could not be read)" }
        foreach ($i in $imports) {
            if ($i -match '^(VCRUNTIME|MSVCP|MSVCR|VCOMP|CONCRT)' -or $i -ieq "ucrtbase.dll" -or $i -match '^api-ms-win-crt-') {
                throw "$dll imports the C runtime ($i): build with -C target-feature=+crt-static"
            }
            if ($i -notmatch '^api-ms-win-core-' -and -not (Test-Path -LiteralPath (Join-Path $system32 $i))) {
                throw "$dll imports $i, which is neither an api-ms-win-core-* API set nor a file in $system32"
            }
        }
        Write-Host ("  {0} imports: {1}" -f (Split-Path -Leaf $dll), ($imports -join ", "))
    }
    # The manifest lines: <id> TAB <file> TAB <size> TAB <sha256>, LF, no byte-order mark, appended to the file
    # the Linux script wrote (which has the server and the font lines).
    $manifestText = [System.IO.File]::ReadAllText($manifest)
    $newLines = New-Object System.Text.StringBuilder
    if ($manifestText.Length -gt 0 -and -not $manifestText.EndsWith("`n")) { [void]$newLines.Append("`n") }
    foreach ($g in $grammarGroups) {
        $dll = $grammarDlls[$g]
        # SIGNING RULE (provisional): when the DLLs are signed as the exe is, Sign-File each DLL
        # FIRST and hash it AFTER. Signing rewrites the file, so a DLL signed after its hash was compiled into ferrum.exe
        # is refused by every signed release build and by no test build. The signed DLL is the file staged in the MSI
        # and the zip and uploaded. (Builds are not signed today: Sign-File below only prints its notice.)
        Sign-File $dll
        $size = (Get-Item -LiteralPath $dll).Length
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $dll).Hash.ToLowerInvariant()
        [void]$newLines.Append(("grammars-{0}`t{1}`t{2}`t{3}`n" -f $g, (Split-Path -Leaf $dll), $size, $hash))
    }
    [System.IO.File]::AppendAllText($manifest, $newLines.ToString(), (New-Object System.Text.UTF8Encoding($false)))
    # No id twice (parse_tsv and build.rs refuse a duplicate; better to stop here with the name), and all four present.
    $manifestIds = @(Get-Content -LiteralPath $manifest | ForEach-Object { ([string]$_).TrimEnd("`r") } |
        Where-Object { $_.Trim() -ne "" -and -not $_.StartsWith("#") } | ForEach-Object { ($_ -split "`t")[0].Trim() })
    $dups = @($manifestIds | Group-Object | Where-Object { $_.Count -gt 1 } | ForEach-Object { $_.Name })
    if ($dups.Count -gt 0) { throw "components.tsv lists an id twice: $($dups -join ', ')" }
    foreach ($g in $grammarGroups) { if (-not ($manifestIds -ccontains "grammars-$g")) { throw "components.tsv has no grammars-$g line" } }

    # The offline zip (the component files and the font's five licence files at its root; Ferrum never reads a zip, the
    # user extracts it): made here because the Linux script ran with --no-zip and has no .dll.
    Step "the offline components zip"
    $zipStage = Join-Path $compDir ".zip-stage"
    Remove-Item -Recurse -Force $zipStage -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $zipStage | Out-Null
    $compZip = Join-Path $compDir "ferrum-components-$Version-windows-x86_64.zip"
    # The language servers are not in it (several hundred MB): each is installed by itself, from the release or with
    # Install from File... and its ferrum-lsp-* file.
    $compFiles = @(Get-Content -LiteralPath $manifest | ForEach-Object { ([string]$_).TrimEnd("`r") } |
        Where-Object { $_.Trim() -ne "" -and -not $_.StartsWith("#") -and -not $_.StartsWith("lsp-") } | ForEach-Object { ($_ -split "`t")[1].Trim() })
    $nerdLicences = @(Get-ChildItem -Path (Join-Path $PSScriptRoot "crates\ferrum-gfx\fonts") -Filter "SymbolsNerdFont-*.txt")
    if ($nerdLicences.Count -ne 5) { throw "expected the five SymbolsNerdFont-*.txt licence files, found $($nerdLicences.Count)" }
    try {
        foreach ($f in $compFiles) { Copy-Item -LiteralPath (Join-Path $compDir $f) -Destination $zipStage }
        # The font's licences travel with it (the Linux script does the same in its zip) and sit beside it in dist\components.
        foreach ($l in $nerdLicences) { Copy-Item -LiteralPath $l.FullName -Destination $zipStage }
        Copy-Item -LiteralPath $grammarNotices -Destination $zipStage
        Write-ZipFromDirectory $zipStage $compZip
    } finally { Remove-Item -Recurse -Force $zipStage -ErrorAction SilentlyContinue }
    $cza = [System.IO.Compression.ZipFile]::OpenRead($compZip)
    try { $czEntries = @($cza.Entries | ForEach-Object { $_.FullName }) } finally { $cza.Dispose() }
    if (@($czEntries | Where-Object { $_.Contains('\') -or $_.Contains('/') }).Count -ne 0) { throw "the components zip has an entry that is not at its root" }
    foreach ($f in ($compFiles + @($nerdLicences | ForEach-Object { $_.Name }) + @("ferrum-grammars-NOTICES.txt"))) { if (-not ($czEntries -ccontains $f)) { throw "the components zip lacks $f" } }
    if (@($czEntries | Where-Object { $_.StartsWith("ferrum-lsp-") }).Count -ne 0) { throw "the components zip holds a language server" }
    Write-Host "the components zip holds no language server: each one is installed by itself"

    # The licences, per component: the font in dist\components is the font whose five licence files go beside it, the
    # server's and the grammars' crates pass the licence check (WSL: it needs cargo).
    if ($ComponentsDir) {
        # Both checks need bash and cargo, which -ComponentsDir does not ask for: they are left to the one who runs it.
        Write-Host "licence checks: NOT run here (-ComponentsDir). Run scripts/check-licenses.sh --components on dist\components, and scripts/check-licenses.sh, where bash and cargo are."
    } else {
        Step "checking the licences of the components (scripts/check-licenses.sh --components)"
        Invoke-WslScript "scripts/check-licenses.sh" @("--components", "dist/components")
        if ($LASTEXITCODE -ne 0) { throw "scripts/check-licenses.sh --components dist/components failed in WSL (see its output above)" }
        # ... and THIRD-PARTY-NOTICES.txt (committed, copied into the zip and the MSI) is what the script writes today.
        Step "checking the licences of every crate and THIRD-PARTY-NOTICES.txt (scripts/check-licenses.sh)"
        Invoke-WslScript "scripts/check-licenses.sh" @()
        if ($LASTEXITCODE -ne 0) { throw "scripts/check-licenses.sh failed in WSL (see its output above)" }
    }
    try {
        $env:FERRUM_COMPONENTS_MANIFEST = (Resolve-Path $manifest).ProviderPath
        # No bundled symbols font: it is the component `symbols-font`, installed beside the exe by the
        # MSI. The grammars are inside the exe unless $GrammarsAsComponents (the switch at the top of this file).
        Step "cargo build --release -p ferrum --no-default-features --features $ferrumFeatures (components: $env:FERRUM_COMPONENTS_MANIFEST)"
        cargo build --release -p ferrum --no-default-features --features $ferrumFeatures
        if ($LASTEXITCODE -ne 0) { throw "release build failed" }
    } finally {
        Remove-Item Env:FERRUM_COMPONENTS_MANIFEST -ErrorAction SilentlyContinue
    }
} else {
    # A value inherited from the caller's environment must not reach a build that is not a package.
    Remove-Item Env:FERRUM_COMPONENTS_MANIFEST -ErrorAction SilentlyContinue
    Step "cargo build --release -p ferrum"
    cargo build --release -p ferrum
}
if ($LASTEXITCODE -ne 0) { throw "release build failed" }
$exe = Join-Path $PSScriptRoot "target\release\ferrum.exe"
Write-Host ("ferrum.exe: {0:N1} MB" -f ((Get-Item $exe).Length / 1MB))

if ($Package) {
    # Prove the list the exe carries: run it once in script mode (the same run as
    # scripts/check-built-manifest.sh). /components/manifest must hold exactly the ids of
    # components.tsv, and every line of it (size and hash included) must be inside the exe, which
    # embeds the manifest text: an exe built from an older list with the same ids fails. build.rs
    # rejects a malformed list, but not a list that is wrong for this platform or out of date.
    Step "checking the component list the exe carries"
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("ferrum-manifest-check-" + [guid]::NewGuid().ToString("N"))
    foreach ($d in "config", "state", "components", "profile", "appdata", "localappdata") {
        New-Item -ItemType Directory -Force -Path (Join-Path $tmp $d) | Out-Null
    }
    $dump = Join-Path $tmp "state.json"
    $scriptFile = Join-Path $tmp "script.txt"
    # UTF-8 without a byte-order mark, so a temp path with non-ASCII characters survives.
    [System.IO.File]::WriteAllText($scriptFile, "dump-state $dump`n", (New-Object System.Text.UTF8Encoding($false)))
    $set = @{
        FERRUM_CONFIG_DIR = (Join-Path $tmp "config")
        FERRUM_STATE_DIR = (Join-Path $tmp "state")
        FERRUM_COMPONENTS_DIR = (Join-Path $tmp "components")
        USERPROFILE = (Join-Path $tmp "profile")
        APPDATA = (Join-Path $tmp "appdata")
        LOCALAPPDATA = (Join-Path $tmp "localappdata")
    }
    $clear = "FERRUM_TEST_COMPONENTS_MANIFEST", "FERRUM_INSTALL_DIR", "FERRUM_SERVER_BIN", "FERRUM_SERVER_BIN_AARCH64", "FERRUM_WSL_SERVER"
    $saved = @{}
    foreach ($n in (@($set.Keys) + $clear)) { $saved[$n] = [Environment]::GetEnvironmentVariable($n, "Process") }
    try {
        foreach ($n in $set.Keys) { [Environment]::SetEnvironmentVariable($n, $set[$n], "Process") }
        foreach ($n in $clear) { [Environment]::SetEnvironmentVariable($n, $null, "Process") }
        # ferrum.exe is a GUI program: start it, wait at most 120 s, kill it on timeout.
        $p = Start-Process -FilePath $exe -ArgumentList "--no-render", "--script", ('"{0}"' -f $scriptFile) `
            -PassThru -NoNewWindow -RedirectStandardOutput (Join-Path $tmp "out.log") -RedirectStandardError (Join-Path $tmp "err.log")
        $null = $p.Handle   # keeps the exit code readable on Windows PowerShell 5.1
        if (-not $p.WaitForExit(120000)) {
            try { $p.Kill() } catch { }
            throw "ferrum.exe did not finish the manifest check within 120 s and was killed"
        }
        $p.WaitForExit()
        if ($p.ExitCode -ne 0) { throw "ferrum.exe exited with $($p.ExitCode) in the manifest check: $(Get-Content -Raw (Join-Path $tmp 'err.log'))" }
        if (-not (Test-Path $dump)) { throw "the manifest check run wrote no state dump" }
        $lines = @(Get-Content -LiteralPath $manifest | ForEach-Object { ([string]$_).TrimEnd("`r") } | Where-Object { $_.Trim() -ne "" -and -not $_.StartsWith("#") })
        $expected = @($lines | ForEach-Object { ($_ -split "`t")[0].Trim() } | Sort-Object -CaseSensitive)
        $actual = @((Get-Content -Raw $dump | ConvertFrom-Json).components.manifest | Sort-Object -CaseSensitive)
        if ($expected.Count -eq 0 -or (($expected -join ",") -cne ($actual -join ","))) {
            Write-Host "ids in ${manifest}:" ; $expected | ForEach-Object { Write-Host "  $_" }
            Write-Host "ids in ferrum.exe (/components/manifest):" ; $actual | ForEach-Object { Write-Host "  $_" }
            throw "the component list in ferrum.exe differs from $manifest"
        }
        # Every line must be in the exe as one contiguous string (read as Latin-1: one char per byte).
        $exeText = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($exe))
        foreach ($line in $lines) {
            if (-not $exeText.Contains($line)) {
                throw "ferrum.exe was built from a different manifest than ${manifest}; this line is not in it: $line"
            }
        }
        Write-Host ("ok: ferrum.exe carries exactly the {0} ids and lines of components.tsv" -f $expected.Count)
    } finally {
        foreach ($n in $saved.Keys) { [Environment]::SetEnvironmentVariable($n, $saved[$n], "Process") }
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
}

if ($Package) {
    $dist = Join-Path $PSScriptRoot "dist"
    New-Item -ItemType Directory -Force -Path $dist | Out-Null

    # Sign a copy, not cargo's output, BEFORE it goes into the zip and the MSI.
    $bin = Join-Path $dist "bin"
    Remove-Item -Recurse -Force $bin -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    Copy-Item $exe $bin
    # The font licences travel with the exe (zip and MSI): OFL-1.1 of the fonts compiled into it
    # (Inter, JetBrains Mono), and the licences and attribution NOTICE of the Symbols Nerd Font,
    # which the package installs as a component and Ferrum can download.
    Copy-Item (Join-Path $PSScriptRoot "crates\ferrum-gfx\fonts\OFL-*.txt") $bin
    Copy-Item (Join-Path $PSScriptRoot "crates\ferrum-gfx\fonts\SymbolsNerdFont-*.txt") $bin
    $pexe = Join-Path $bin "ferrum.exe"
    Sign-File $pexe

    # The symbols font component for the MSI: components\symbols-font\<file> under $bin (the install
    # folder gets the same layout; the app looks there first). It is the file dist\components holds,
    # the one the manifest compiled into the exe describes, and the script proves that here: size and
    # SHA-256 must equal the line of components.tsv (columns: id, file, size, sha256).
    $fontLine = Get-Content -LiteralPath $manifest | ForEach-Object { ([string]$_).TrimEnd("`r") } |
        Where-Object { $_.StartsWith("symbols-font`t") } | Select-Object -First 1
    if (-not $fontLine) { throw "no symbols-font line in $manifest" }
    $fc = $fontLine -split "`t"
    $fontSrc = Join-Path $PSScriptRoot ("dist\components\" + $fc[1])
    if (-not (Test-Path $fontSrc)) { throw "the symbols font is missing: $fontSrc" }
    if ((Get-Item $fontSrc).Length -ne [int64]$fc[2]) { throw "$fontSrc has not the size components.tsv lists ($($fc[2]))" }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $fontSrc).Hash.ToLowerInvariant() -ne $fc[3].Trim().ToLowerInvariant()) { throw "$fontSrc has not the SHA-256 components.tsv lists" }
    if ($fc[1] -ne "SymbolsNerdFontMono-Regular.ttf") { throw "ferrum.wxs installs SymbolsNerdFontMono-Regular.ttf but components.tsv names $($fc[1])" }
    $fontDir = Join-Path $bin "components\symbols-font"
    New-Item -ItemType Directory -Force -Path $fontDir | Out-Null
    Copy-Item $fontSrc (Join-Path $fontDir $fc[1])
    # The grammar libraries for the MSI and the zip: components\grammars-<group>\<file> under $bin, each the file
    # dist\components holds (the one the manifest compiled into the exe describes; size and SHA-256 proven here, as for the
    # font). The MSI names them ferrum-grammars-<group>-<version>-windows-x86_64.dll (packaging\windows\ferrum.wxs).
    # With the switch off (bundled grammars) the app does not read them.
    $grammarStaged = @{}
    foreach ($g in $grammarGroups) {
        $gl = Get-Content -LiteralPath $manifest | ForEach-Object { ([string]$_).TrimEnd("`r") } |
            Where-Object { $_.StartsWith("grammars-$g`t") } | Select-Object -First 1
        if (-not $gl) { throw "no grammars-$g line in $manifest" }
        $gc = $gl -split "`t"
        $gsrc = Join-Path $PSScriptRoot ("dist\components\" + $gc[1])
        if (-not (Test-Path -LiteralPath $gsrc)) { throw "the grammar library is missing: $gsrc" }
        if ((Get-Item -LiteralPath $gsrc).Length -ne [int64]$gc[2]) { throw "$gsrc has not the size components.tsv lists ($($gc[2]))" }
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $gsrc).Hash.ToLowerInvariant() -ne $gc[3].Trim().ToLowerInvariant()) { throw "$gsrc has not the SHA-256 components.tsv lists" }
        if ($gc[1] -cne "ferrum-grammars-$g-$Version-windows-x86_64.dll") { throw "ferrum.wxs installs ferrum-grammars-$g-$Version-windows-x86_64.dll but components.tsv names $($gc[1])" }
        $gdir = Join-Path $bin "components\grammars-$g"
        New-Item -ItemType Directory -Force -Path $gdir | Out-Null
        Copy-Item -LiteralPath $gsrc -Destination (Join-Path $gdir $gc[1])
        $grammarStaged[$g] = $gc[1]
    }
    # The licence notices (zip root and MSI install folder): the third-party notices of the exe (committed, checked
    # current above), the grammar libraries' own, and the project's LICENSE when there is one.
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "THIRD-PARTY-NOTICES.txt") -Destination $bin
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "dist\components\ferrum-grammars-NOTICES.txt") -Destination $bin
    # The language servers are downloads, in no package; their notices travel with the exe that offers them.
    Copy-Item -LiteralPath $lspNotices -Destination $bin
    # LICENSE names the two licence texts (MIT OR Apache-2.0): a package with it carries both.
    $licenceTexts = @("LICENSE-MIT", "LICENSE-APACHE")
    if (Test-Path -LiteralPath $licenseFile) {
        Copy-Item -LiteralPath $licenseFile -Destination $bin
        foreach ($t in $licenceTexts) {
            if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot $t))) { throw "$t is missing at the repository root: LICENSE names it" }
            Copy-Item -LiteralPath (Join-Path $PSScriptRoot $t) -Destination $bin
        }
    }
    # The empty feature marker the MSI installs under each name (packaging\windows\feature-marker.txt).
    $marker = Join-Path $PSScriptRoot "packaging\windows\feature-marker.txt"
    if (-not (Test-Path $marker) -or (Get-Item $marker).Length -ne 0) { throw "$marker must exist and be empty" }
    # The marker names are the ids of crates\ferrum\src\features.rs (Feature::id), read from there so they cannot
    # drift (scripts/package-linux.sh reads them the same way; crates\ferrum\tests\agent_mode_launchers.rs checks
    # this script against Feature::ALL). Every feature but Collaboration gets a marker: it is chosen later.
    $featuresSrc = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $PSScriptRoot "crates\ferrum\src\features.rs")
    $idFn = [regex]::Match($featuresSrc, '(?s)pub fn id\(self\)[^{]*\{(.*?)\r?\n    \}')
    if (-not $idFn.Success) { throw "no Feature::id in crates\ferrum\src\features.rs" }
    $allIds = @([regex]::Matches($idFn.Groups[1].Value, '=>\s*"([A-Za-z0-9-]+)"') | ForEach-Object { $_.Groups[1].Value })
    if ($allIds.Count -ne [regex]::Matches($idFn.Groups[1].Value, 'Feature::').Count) { throw "the feature ids read from features.rs ($($allIds -join ', ')) are not all of Feature::id's arms" }
    if (-not ($allIds -ccontains "collaboration")) { throw "no collaboration id in Feature::id" }
    $featureIds = @($allIds | Where-Object { $_ -cne "collaboration" })
    if ($featureIds.Count -lt 1) { throw "no feature ids read from features.rs" }
    $fontLicences = @(Get-ChildItem -Path (Join-Path $PSScriptRoot "crates\ferrum-gfx\fonts") -Filter "SymbolsNerdFont-*.txt" | ForEach-Object { $_.Name })
    if ($fontLicences.Count -ne 5) { throw "expected the five SymbolsNerdFont-*.txt licence files, found $($fontLicences.Count)" }

    Step "portable zip"
    $stage = Join-Path $dist "Ferrum-$Version-x64"
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item $pexe $stage
    Copy-Item (Join-Path $bin "OFL-*.txt") $stage
    # The features the user gets by default (same rule as the MSI, the .deb and the tar.gz): imported on a
    # genuine first start only. No marker for Collaboration.
    $zipFeatures = Join-Path $stage "features"
    New-Item -ItemType Directory -Force -Path $zipFeatures | Out-Null
    foreach ($n in (@("installed") + $featureIds)) { Copy-Item $marker (Join-Path $zipFeatures $n) }
    # The symbols font is a component beside the exe (components\symbols-font\, the layout the MSI installs),
    # and its licences sit with it: in the zip the font's licences are in the same folder as the font.
    $zipFont = Join-Path $stage "components\symbols-font"
    New-Item -ItemType Directory -Force -Path $zipFont | Out-Null
    Copy-Item (Join-Path $fontDir $fc[1]) (Join-Path $zipFont $fc[1])
    Copy-Item (Join-Path $bin "SymbolsNerdFont-*.txt") $zipFont
    # The grammar libraries (components\grammars-<group>\, the layout the MSI installs) and the notices.
    foreach ($g in $grammarGroups) {
        $zg = Join-Path $stage "components\grammars-$g"
        New-Item -ItemType Directory -Force -Path $zg | Out-Null
        Copy-Item -LiteralPath (Join-Path $bin "components\grammars-$g\$($grammarStaged[$g])") -Destination $zg
    }
    Copy-Item -LiteralPath (Join-Path $bin "THIRD-PARTY-NOTICES.txt"), (Join-Path $bin "ferrum-grammars-NOTICES.txt"), (Join-Path $bin "ferrum-language-servers-NOTICES.txt") -Destination $stage
    if (Test-Path -LiteralPath (Join-Path $bin "LICENSE")) { foreach ($t in (@("LICENSE") + $licenceTexts)) { Copy-Item -LiteralPath (Join-Path $bin $t) -Destination $stage } }
    Copy-Item (Join-Path $PSScriptRoot "packaging\guides\INSTALL.md") (Join-Path $stage "INSTALL.md")
    Copy-Item (Join-Path $PSScriptRoot "packaging\guides\WINDOWS.md") (Join-Path $stage "README-WINDOWS.md")
    $zip = Join-Path $dist "Ferrum-$Version-x64$nameSuffix.zip"
    # Forward-slash entry names (Write-ZipFromDirectory, above).
    Write-ZipFromDirectory $stage $zip
    Remove-Item -Recurse -Force $stage
    # Look inside the finished zip: every entry name uses / and none is a folder.
    $za = [System.IO.Compression.ZipFile]::OpenRead($zip)
    try { $entries = @($za.Entries | ForEach-Object { $_.FullName } | Where-Object { -not $_.EndsWith("/") }) } finally { $za.Dispose() }
    if (@($entries | Where-Object { $_.Contains('\') }).Count -ne 0) { throw "the zip has entry names with a backslash" }
    $need = @("ferrum.exe", "features/installed", "components/symbols-font/$($fc[1])")
    $need += @($featureIds | ForEach-Object { "features/$_" })
    $need += @($fontLicences | ForEach-Object { "components/symbols-font/$_" })
    $need += @($grammarGroups | ForEach-Object { "components/grammars-$_/$($grammarStaged[$_])" })
    $need += @("THIRD-PARTY-NOTICES.txt", "ferrum-grammars-NOTICES.txt", "ferrum-language-servers-NOTICES.txt")
    if (Test-Path -LiteralPath $licenseFile) { $need += @("LICENSE") + $licenceTexts }
    foreach ($e in $need) { if (-not ($entries -ccontains $e)) { throw "the zip lacks $e" } }
    if ($entries -ccontains "features/collaboration") { throw "the zip holds features/collaboration: Collaboration is off at install" }
    if (@($entries | Where-Object { $_.StartsWith("features/") }).Count -ne ($featureIds.Count + 1)) { throw "the zip holds other files under features/ than installed and $($featureIds -join ', ')" }
    if (@($entries | Where-Object { $_.Contains("ferrum-lsp-") }).Count -ne 0) { throw "the zip holds a language server: they are downloads" }
    if (@($entries | Where-Object { $_.StartsWith("SymbolsNerdFont-") }).Count -ne 0) { throw "the font's licences must sit with the font (components/symbols-font/), not at the zip's root" }
    Write-Host ("zip: {0} ({1:N1} MB)" -f $zip, ((Get-Item $zip).Length / 1MB))

    # A WiX 5 (or older) `wix` on PATH, else a local copy under this checkout's tools\ (never part of the mirror:
    # sync-to-windows.sh leaves tools\ alone): tools\wix5\wix.exe, any tools\wix*\wix.exe, then tools\wix.exe. Each
    # candidate is asked for its --version and the first with major version 5 or lower is used: WiX 6 and 7 are under the
    # Open Source Maintenance Fee, and v7 refuses to run until its EULA is accepted (error WIX7015). Accepting it is the
    # a decision for the maintainer, so it is never done here: no EULA flag, no acceptance variable, and a v6+ copy alone means no MSI.
    # Nothing is installed or put on PATH.
    $wixExe = $null; $wixHow = $null; $wixVersion = $null; $wixSkipped = @()
    $toolsDir = Join-Path $PSScriptRoot "tools"
    $cands = @()
    $wixCmd = Get-Command wix -ErrorAction SilentlyContinue
    if ($wixCmd) { $cands += [pscustomobject]@{ Path = $wixCmd.Source; How = "on PATH" } }
    $local = @((Join-Path $toolsDir "wix5\wix.exe"))
    if (Test-Path -LiteralPath $toolsDir) {
        $local += @(Get-ChildItem -LiteralPath $toolsDir -Directory -Filter "wix*" -ErrorAction SilentlyContinue | Sort-Object Name -Descending | ForEach-Object { Join-Path $_.FullName "wix.exe" })
    }
    $local += @((Join-Path $toolsDir "wix.exe"))
    foreach ($l in $local) { $cands += [pscustomobject]@{ Path = $l; How = "local copy under tools\" } }
    $seenWix = @{}
    foreach ($c in $cands) {
        if (-not (Test-Path -LiteralPath $c.Path)) { continue }
        $key = ([string]$c.Path).ToLowerInvariant()
        if ($seenWix.ContainsKey($key)) { continue }
        $seenWix[$key] = $true
        $ver = $null
        try { $ver = (& $c.Path --version 2>&1 | Out-String).Trim() } catch { $ver = $null }
        if ($ver -match '^(\d+)\.(\d+)') {
            if ([int]$Matches[1] -le 5) { $wixExe = $c.Path; $wixHow = $c.How; $wixVersion = $ver; break }
            $wixSkipped += "$($c.Path) is WiX $ver"
        } else { $wixSkipped += "$($c.Path) gave no version (--version printed: $ver)" }
    }
    if ($wixExe) {
        # `wix` below is this one, whether it is on PATH or the copy under tools\ (a function shadows PATH for this process only)
        $script:WixExe = $wixExe
        function wix { & $script:WixExe @args }
        Step "MSI (WiX ${wixVersion}: $wixExe, $wixHow)"
        $msi = Join-Path $dist "Ferrum-$Version-x64$nameSuffix.msi"
        Remove-Item -Force $msi -ErrorAction SilentlyContinue
        $wixArgs = @("-d", "BinDir=$bin", "-d", "Version=$Version")
        if (Test-Path -LiteralPath (Join-Path $bin "LICENSE")) { $wixArgs += @("-d", "LicenseFile=$(Join-Path $bin 'LICENSE')") }
        wix build packaging\windows\ferrum.wxs -arch x64 @wixArgs -o $msi
        if ($LASTEXITCODE -ne 0) { throw "wix build failed" }
        Sign-File $msi
        Remove-Item -Force (Join-Path $dist "Ferrum-$Version-x64$nameSuffix.wixpdb") -ErrorAction SilentlyContinue
        Write-Host ("msi: {0} ({1:N1} MB)" -f $msi, ((Get-Item $msi).Length / 1MB))
    } else {
        if ($wixSkipped.Count -gt 0) {
            Write-Warning ("skipping the MSI: no WiX 5 or older found. " + ($wixSkipped -join "; ") + ". WiX 6 and 7 need their Open Source Maintenance Fee EULA accepted (https://wixtoolset.org/osmf/), which this script never does. To get the MSI, provide WiX 5: put wix.exe 5.x at tools\wix5\wix.exe (dotnet tool install --tool-path tools\wix5 wix --version 5.0.2) or install it user-level (dotnet tool install --global wix --version 5.0.2).")
        } else {
            Write-Warning "WiX not found (not on PATH, and no wix.exe under tools\): skipping the MSI. User-level install: dotnet tool install --global wix --version 5.0.2"
        }
    }
    Remove-Item -Recurse -Force $bin
}

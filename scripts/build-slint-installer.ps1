param(
    [string]$OutputDirectory = "artifacts",
    [string]$SigningThumbprint = $env:ETHRA_SIGNING_THUMBPRINT
)

$ErrorActionPreference = "Stop"
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$workspaceManifest = Get-Content -LiteralPath (Join-Path $repoRoot "Cargo.toml") -Raw
$versionMatch = [regex]::Match($workspaceManifest, '(?ms)^\[workspace\.package\]\s*[^\[]*?^version\s*=\s*"(?<version>\d+\.\d+\.\d+)"')
if (-not $versionMatch.Success) {
    throw "Could not read the Rust workspace package version from Cargo.toml."
}
$Version = $versionMatch.Groups["version"].Value
$exe = Join-Path $repoRoot "target\release\ethra-app.exe"
$overlay = Join-Path $repoRoot "target\release\ethra-overlay.exe"
$icon = Join-Path $repoRoot "installer\assets\ethra.ico"
$script = Join-Path $repoRoot "installer\ethra.nsi"
$license = Join-Path $repoRoot "LICENSE"
$notice = Join-Path $repoRoot "NOTICE.md"
$fontLicense = Join-Path $repoRoot "ui\assets\fonts\OFL.txt"
$iconLicense = Join-Path $repoRoot "ui\assets\icons\LICENSE-Lucide-Feather.txt"
$outputRoot = Join-Path $repoRoot $OutputDirectory
$outputFile = Join-Path $outputRoot "Ethra_$($Version)_x64-setup.exe"

# These executables have no PE version resource. Require Cargo to identify
# both release artifacts instead of trusting files left by an earlier build.
Push-Location -LiteralPath $repoRoot
try {
    $metadata = cargo metadata --locked --format-version 1 --no-deps | ConvertFrom-Json
    if ($LASTEXITCODE -or !$metadata.packages) { throw "Cannot read Cargo metadata." }
    $binaries = @{ 'ethra-app' = $exe; 'ethra-overlay' = $overlay }
    foreach ($name in $binaries.Keys) {
        $package = $metadata.packages | Where-Object name -eq $name
        if ($package.version -ne $Version) { throw "$name version does not match workspace $Version." }
    }
    $built = cargo build --locked --release -p ethra-app -p ethra-overlay --message-format=json-render-diagnostics |
        ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.reason -eq 'compiler-artifact' -and $_.executable }
    if ($LASTEXITCODE) { throw "Cargo release build failed." }
    foreach ($name in $binaries.Keys) {
        $package = $metadata.packages | Where-Object name -eq $name
        $artifact = $built | Where-Object {
            $_.package_id -eq $package.id -and $_.target.name -eq $name -and
            $_.executable -eq $binaries[$name]
        }
        if (!$artifact -or !(Test-Path -LiteralPath $binaries[$name] -PathType Leaf)) {
            throw "Missing verified release artifact for $name $Version."
        }
    }
} finally {
    Pop-Location
}
if (-not (Test-Path -LiteralPath $icon -PathType Leaf)) {
    throw "Missing installer icon: $icon"
}
$makensis = Get-Command makensis -ErrorAction SilentlyContinue
$makensisPath = if ($makensis) { $makensis.Source } else { $null }
if (-not $makensis) {
    $candidatePaths = @(
        "${env:ProgramFiles(x86)}\NSIS\makensis.exe",
        "$env:ProgramFiles\NSIS\makensis.exe",
        "$env:LOCALAPPDATA\Programs\NSIS\makensis.exe"
    )
    $candidate = $candidatePaths | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
    if ($candidate) {
        $makensisPath = $candidate
    }
}
if (-not $makensisPath) {
    throw "makensis was not found. Install NSIS and ensure makensis.exe is on PATH."
}

New-Item -ItemType Directory -Path $outputRoot -Force | Out-Null
$identityArgs = @()
if ($SigningThumbprint) {
    $package = & (Join-Path $PSScriptRoot "build-ethra-identity.ps1") -Version $Version -SigningThumbprint $SigningThumbprint
    $identityArgs += "/DIDENTITY_PACKAGE=$package"
} else {
    Write-Warning "Building without a signed identity package. Windows notification access will be unavailable."
}
& $makensisPath "/DAPP_VERSION=$Version" "/DAPP_EXE=$exe" "/DOVERLAY_EXE=$overlay" "/DAPP_ICON=$icon" "/DAPP_LICENSE=$license" "/DAPP_NOTICE=$notice" "/DFONT_LICENSE=$fontLicense" "/DICON_LICENSE=$iconLicense" "/DOUTPUT_FILE=$outputFile" @identityArgs $script
if ($LASTEXITCODE -ne 0) {
    throw "NSIS failed with exit code $LASTEXITCODE"
}

$hash = Get-FileHash -LiteralPath $outputFile -Algorithm SHA256
$hashPath = "$outputFile.sha256"
"$($hash.Hash.ToLowerInvariant()) *$(Split-Path -Leaf $outputFile)" | Set-Content -LiteralPath $hashPath -Encoding ascii
Write-Output "Installer: $outputFile"
Write-Output "SHA-256: $hashPath"

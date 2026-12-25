$ErrorActionPreference = "Stop"

$manifestPath = Join-Path $PSScriptRoot "installer\ethra-identity.xml"
[xml]$manifest = Get-Content -LiteralPath $manifestPath -Raw
$publisher = $manifest.Package.Identity.Publisher
$now = Get-Date
$thumbprint = $env:ETHRA_SIGNING_THUMBPRINT

$certificate = Get-ChildItem -Path Cert:\CurrentUser\My -CodeSigningCert |
    Where-Object {
        $_.Subject -eq $publisher -and $_.HasPrivateKey -and
        $_.NotBefore -le $now -and $_.NotAfter -gt $now -and
        (!$thumbprint -or $_.Thumbprint -eq $thumbprint)
    } |
    Sort-Object NotAfter -Descending |
    Select-Object -First 1

if (!$certificate) {
    throw "No valid signing certificate for $publisher was found in Cert:\CurrentUser\My. Check the certificate and ETHRA_SIGNING_THUMBPRINT if set."
}

Push-Location -LiteralPath $PSScriptRoot
try {
    cargo build --release --locked -p ethra-app -p ethra-overlay
    if ($LASTEXITCODE -ne 0) {
        throw "Ethra release build failed with exit code $LASTEXITCODE."
    }
    & (Join-Path $PSScriptRoot "scripts\build-slint-installer.ps1") -SigningThumbprint $certificate.Thumbprint
} finally {
    Pop-Location
}

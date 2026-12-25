param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][ValidatePattern('^[A-Fa-f0-9]{40}$')][string]$SigningThumbprint
)

$ErrorActionPreference = "Stop"
$repo = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$sdk = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
$sdkTools = Get-ChildItem -LiteralPath $sdk -Directory | Where-Object {
    (Test-Path (Join-Path $_.FullName "x64\makeappx.exe")) -and
    (Test-Path (Join-Path $_.FullName "x64\signtool.exe"))
} | Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
if (!$sdkTools) { throw "MakeAppx and SignTool are required from the Windows SDK." }

$staging = Join-Path $repo "target\ethra-identity\manifest"
$package = Join-Path $repo "target\ethra-identity\ethra-identity.msix"
New-Item -ItemType Directory -Path $staging -Force | Out-Null
[xml]$manifest = Get-Content -LiteralPath (Join-Path $repo "installer\ethra-identity.xml") -Raw
$manifest.Package.Identity.Version = "$Version.0"
$cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$SigningThumbprint"
if (!$cert.HasPrivateKey -or $cert.Subject -ne $manifest.Package.Identity.Publisher) {
    throw "Signing certificate must have a private key and match the Ethra package publisher."
}
$manifest.Save((Join-Path $staging "AppxManifest.xml"))
Copy-Item -LiteralPath (Join-Path $repo "Assets\StoreLogo.png") -Destination (Join-Path $staging "identity-logo.png") -Force

& (Join-Path $sdkTools.FullName "x64\makeappx.exe") pack /o /nv /d $staging /p $package | Out-Host
if ($LASTEXITCODE -ne 0) { throw "MakeAppx failed with exit code $LASTEXITCODE" }
& (Join-Path $sdkTools.FullName "x64\signtool.exe") sign /fd SHA256 /sha1 $SigningThumbprint $package | Out-Host
if ($LASTEXITCODE -ne 0) { throw "SignTool failed with exit code $LASTEXITCODE" }
$package

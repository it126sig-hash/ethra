param([switch]$Remove)

$ErrorActionPreference = "Stop"
$name = "Ethra.Desktop"

if ($Remove) {
    Get-AppxPackage -Name $name | Remove-AppxPackage
    return
}

$package = Join-Path $PSScriptRoot "ethra-identity.msix"
try {
    Add-AppxPackage -Path $package -ExternalLocation $PSScriptRoot
} catch {
    # AppX does not replace an existing registration with the same version.
    $registered = Get-AppxPackage -Name $name
    if (!$registered -or $_.Exception.Message -notmatch '0x80073CFB') { throw }
    $registered | Remove-AppxPackage
    Add-AppxPackage -Path $package -ExternalLocation $PSScriptRoot
}

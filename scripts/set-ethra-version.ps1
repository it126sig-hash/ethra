param(
    [Parameter(Mandatory)]
    [ValidatePattern('^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\z')]
    [string]$Version
)

$ErrorActionPreference = 'Stop'
foreach ($part in $Version.Split('.')) {
    if ([decimal]$part -gt 65535) { throw "Version exceeds Windows package limits." }
}
Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
try {
    $manifest = (Resolve-Path Cargo.toml).Path
    $lock = (Resolve-Path Cargo.lock).Path
    $source = [IO.File]::ReadAllText($manifest)
    $originalLock = [IO.File]::ReadAllBytes($lock)
    $pattern = '(?ms)(^\[workspace\.package\]\s*[^\[]*?^version\s*=\s*")[0-9]+\.[0-9]+\.[0-9]+"'
    if ($source -cnotmatch $pattern) { throw "Missing numeric workspace.package.version." }
    try {
        [IO.File]::WriteAllText($manifest, ($source -creplace $pattern, ('${1}' + $Version + '"')))
        cargo update --workspace --offline
        if ($LASTEXITCODE) { throw "Unable to synchronize Cargo.lock offline." }
        $metadata = cargo metadata --no-deps --offline --locked --format-version 1 | ConvertFrom-Json
        if ($LASTEXITCODE -or !$metadata.packages -or ($metadata.packages | Where-Object version -ne $Version)) {
            throw "All desktop crates must inherit the workspace version."
        }
    } catch {
        [IO.File]::WriteAllText($manifest, $source)
        [IO.File]::WriteAllBytes($lock, $originalLock)
        throw
    }
    Write-Output "Ethra workspace version $Version"
} finally {
    Pop-Location
}

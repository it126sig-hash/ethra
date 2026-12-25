# This modifies HKCU and the Start menu. Never run on a developer workstation.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:ETHRA_RUNNER_KIND -ne 'github-hosted' -or
    $env:RUNNER_OS -ne 'Windows' -or $env:GITHUB_EVENT_NAME -ne 'workflow_dispatch') {
    throw 'Requires a disposable GitHub-hosted Windows runner.'
}

$root = Split-Path -Parent $PSScriptRoot
$install = Join-Path $env:LOCALAPPDATA 'Programs\Ethra'
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\BloomSlint'
$programs = [Environment]::GetFolderPath('Programs')
$folder = Join-Path $programs 'Ethra'
$link = Join-Path $folder 'Ethra.lnk'
function Assert-CleanEthraRunner {
    foreach ($path in @($install, $key, $folder, (Join-Path $programs 'Bloom Slint'))) {
        if (Test-Path -LiteralPath $path) { throw "Expected clean runner, found $path" }
    }
}
function Invoke-EthraSetup([string]$File) {
    $process = Start-Process -FilePath $File -ArgumentList '/S' -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "$File exited with $($process.ExitCode)" }
}

Assert-CleanEthraRunner
$files = @(Get-ChildItem -LiteralPath "$root\artifacts" -File -Filter 'Ethra_*_x64-setup.exe')
if ($files.Count -ne 1 -or $files[0].Name -notmatch '^Ethra_(\d+\.\d+\.\d+)_x64-setup\.exe$') {
    throw 'Expected exactly one Ethra x64 installer.'
}
$version = $Matches[1]
$setup = $files[0].FullName
$hash = (Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash
if ((Get-Content -LiteralPath "$setup.sha256" -Raw).Trim() -ne "$hash *$($files[0].Name)") {
    throw 'Installer checksum or filename mismatch.'
}

foreach ($stage in 'fresh install', 'same-version reinstall') {
    Invoke-EthraSetup $setup
    $entry = Get-ItemProperty -LiteralPath $key
    if ($entry.DisplayVersion -ne $version -or $entry.InstallLocation -ne $install) {
        throw "Unexpected registration after $stage"
    }
    foreach ($exe in 'ethra-app.exe', 'ethra-overlay.exe') {
        $expected = (Get-FileHash -LiteralPath "$root\target\release\$exe").Hash
        if ((Get-FileHash -LiteralPath "$install\$exe").Hash -ne $expected) {
            throw "Unexpected $exe after $stage"
        }
    }
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
    if ($shortcut.TargetPath -ne "$install\ethra-app.exe") { throw "Invalid shortcut after $stage" }
}
Invoke-EthraSetup "$install\uninstall.exe"
Assert-CleanEthraRunner

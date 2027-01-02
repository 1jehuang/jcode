# Safe to run under pwsh on Linux or Windows. Use synthetic binaries, no network,
# no persistent environment writes, and a disposable profile.
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
$settings = @{ LOCALAPPDATA = $root; TEMP = $root; JCODE_HOME = "$root/home"; JCODE_INSTALL_PS1_IMPORT_ONLY = '1'; JCODE_SKIP_SERVER_RELOAD = '1'; JCODE_INSTALL_SKIP_BINARY_VALIDATION = '0' }
$original = @{}
try {
    foreach ($key in $settings.Keys) {
        $original[$key] = [Environment]::GetEnvironmentVariable($key)
        [Environment]::SetEnvironmentVariable($key, $settings[$key])
    }
    New-Item -ItemType Directory -Path $root | Out-Null
    $fixture = Join-Path $root 'local [fixture].exe'
    . (Join-Path $PSScriptRoot 'install.ps1') -Version 'v1.2.3' -ArtifactExePath $fixture
    function Get-JcodeReleaseDownloadBases { throw 'Local artifact attempted network lookup' }
    function Get-JcodeVersionFromBinary($BinaryPath) {
        if (Test-Path -LiteralPath $BinaryPath) { Get-Content -LiteralPath $BinaryPath -Raw }
    }
    function Test-AlacrittyInstalled { return $false }
    function Set-JcodeUserPath($InstallDir) { Resolve-JcodePathUpdate $InstallDir '' }
    function Set-JcodeProcessPath($InstallDir) {}

    $unrelated = "${InstallDir}-extras"
    $pathUpdate = Resolve-JcodePathUpdate $InstallDir $unrelated
    if ($pathUpdate.Path -ne "$InstallDir;$unrelated") { throw 'Unexpected PATH entry removal' }
    $parentEntry = Split-Path -Parent $InstallDir
    if ((Resolve-JcodePathUpdate $InstallDir $parentEntry).Path -ne "$InstallDir;$parentEntry") { throw 'Installer removed parent directory from PATH' }

    Set-Content -LiteralPath $fixture -Value $Version -NoNewline
    Invoke-JcodeInstall
    if (Test-Path -LiteralPath (Join-Path $root 'jcode/builds/manifest.json')) { throw 'Fresh install created a build manifest' }
    $cache = Join-Path $root 'jcode/builds/versions/1.2.3/jcode.exe'
    Set-Content -LiteralPath $fixture -Value 'v9.9.9' -NoNewline
    try { Invoke-JcodeInstall; throw 'Wrong-version reinstall unexpectedly succeeded' }
    catch { if ($_.Exception.Message -notlike '*installer requested v1.2.3*') { throw } }
    foreach ($file in @($cache, (Join-Path $InstallDir 'jcode.exe'))) {
        if ((Get-Content -LiteralPath $file -Raw) -ne $Version) { throw "Failed reinstall damaged $file" }
    }
    $manifestPath = Join-Path $root 'jcode/builds/manifest.json'
    [System.IO.File]::WriteAllText($manifestPath, '{"stable":"old-version","canary":"canary-1","history":[]}')
    $manifestLock = "$manifestPath.lock"
    New-Item -ItemType Directory -Path $manifestLock | Out-Null
    (Get-Item -LiteralPath $manifestLock).LastWriteTimeUtc = (Get-Date).AddMinutes(-5).ToUniversalTime()
    $Version = 'v1.2.4'
    Set-Content -LiteralPath $fixture -Value $Version -NoNewline
    Invoke-JcodeInstall
    foreach ($file in @('bin/jcode.exe', 'builds/current/jcode.exe', 'builds/stable/jcode.exe', 'builds/versions/1.2.4/jcode.exe')) {
        if ((Get-Content -LiteralPath (Join-Path $root "jcode/$file") -Raw) -ne $Version) { throw "Upgrade missed $file" }
    }
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ($manifest.stable -ne '1.2.4') { throw "Manifest stable not updated: $($manifest.stable)" }
    if ($manifest.canary -ne 'canary-1') { throw 'Manifest canary was not preserved' }
    if (Test-Path -LiteralPath $manifestLock) { throw 'Stale manifest lock was not removed' }
} finally {
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}

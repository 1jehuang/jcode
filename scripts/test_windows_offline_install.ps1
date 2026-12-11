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
    $cache = Join-Path $env:JCODE_HOME 'builds/versions/1.2.3/jcode.exe'
    Set-Content -LiteralPath $fixture -Value 'v9.9.9' -NoNewline
    try { Invoke-JcodeInstall; throw 'Wrong-version reinstall unexpectedly succeeded' }
    catch { if ($_.Exception.Message -notlike '*installer requested v1.2.3*') { throw } }
    foreach ($file in @($cache, (Join-Path $InstallDir 'jcode.exe'))) {
        if ((Get-Content -LiteralPath $file -Raw) -ne $Version) { throw "Failed reinstall damaged $file" }
    }
    $Version = 'v1.2.4'
    Set-Content -LiteralPath $fixture -Value $Version -NoNewline
    Invoke-JcodeInstall
    foreach ($file in @(
        (Join-Path $InstallDir 'jcode.exe'),
        (Join-Path $env:JCODE_HOME 'builds/current/jcode.exe'),
        (Join-Path $env:JCODE_HOME 'builds/stable/jcode.exe'),
        (Join-Path $env:JCODE_HOME 'builds/versions/1.2.4/jcode.exe')
    )) {
        if ((Get-Content -LiteralPath $file -Raw) -ne $Version) { throw "Upgrade missed $file" }
    }
} finally {
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}

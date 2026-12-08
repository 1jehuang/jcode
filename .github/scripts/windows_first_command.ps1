$ErrorActionPreference = 'Stop'
$progressPreference = 'SilentlyContinue'
# Exercise the same script-text invocation as the documented one-liner,
# but use the checked-out installer so changes are tested before release.
$installer = [scriptblock]::Create((Get-Content scripts/install.ps1 -Raw))
& $installer
$expected = Join-Path $env:LOCALAPPDATA 'jcode\bin\jcode.exe'
if ((Get-Command jcode -CommandType Application).Source -ne $expected) {
  throw 'The freshly installed launcher did not win command resolution'
}
& jcode --version
if ($LASTEXITCODE -ne 0) { throw 'Installed CLI failed to start' }
& jcode --help
if ($LASTEXITCODE -ne 0) { throw 'Installed CLI failed to display help' }
$persisted = [Environment]::GetEnvironmentVariable('Path', 'User') -split ';'
if ($persisted -notcontains (Split-Path $expected)) { throw 'Launcher missing from persistent PATH' }

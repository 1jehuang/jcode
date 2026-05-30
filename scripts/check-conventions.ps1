#!/usr/bin/env pwsh
<#
.SYNOPSIS
    CarpAI Convention Check -- CONVENTIONS.md v2.1
.DESCRIPTION
    Checks:
      1. Crate naming: carpai-{layer} / carpai-{domain}
      2. No *_impl.rs files
      3. Module file naming snake_case
      4. Dependency direction: core must not depend on cli/server
      5. Pub item doc comments
      6. Compilation + clippy (if not -Fast)
.PARAMETER Fast
    Skip compilation and clippy checks
#>

param([switch]$Fast = $false)

$ErrorActionPreference = "Stop"
$ROOT = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
$exitCode = 0

function Write-Pass { Write-Host "  [PASS] $args" -ForegroundColor Green }
function Write-Fail { Write-Host "  [FAIL] $args" -ForegroundColor Red; $script:exitCode = 1 }
function Write-Warn { Write-Host "  [WARN] $args" -ForegroundColor Yellow }

Write-Host "================================================" -ForegroundColor Cyan
Write-Host "  CarpAI Convention Check -- v2.1" -ForegroundColor Cyan
Write-Host "================================================" -ForegroundColor Cyan

# --- Rule 1: Crate naming check ---
Write-Host "`n[Rule 1] Crate naming (carpai-* / carpai-*)..." -ForegroundColor Yellow
$workspaceMembers = & cargo metadata --format-version 1 --no-deps 2>$null | ConvertFrom-Json | Select-Object -ExpandProperty packages
if ($workspaceMembers) {
    $violations = 0
    foreach ($pkg in $workspaceMembers) {
        $name = $pkg.name
        if ($name -notmatch '^(carpai-|carpai-)' -and $name -ne 'carpai') {
            Write-Fail "$name -- should use carpai-* or carpai-* prefix"
            $violations++
        }
    }
    if ($violations -eq 0) {
        Write-Pass "All crate names follow convention"
    }
} else {
    Write-Warn "Could not read workspace metadata"
}

# --- Rule 2: No *_impl.rs files ---
Write-Host "`n[Rule 2] No *_impl.rs files..." -ForegroundColor Yellow
$implFiles = Get-ChildItem -Path $ROOT -Recurse -Filter "*_impl.rs" `
    | Where-Object { $_.FullName -notmatch '\\target\\' -and $_.FullName -notmatch '\\node_modules\\' }
if ($implFiles) {
    foreach ($f in $implFiles) {
        Write-Fail "$($f.FullName.Replace($ROOT,'')) -- _impl.rs suffix prohibited"
    }
} else {
    Write-Pass "No _impl.rs files found"
}

# --- Rule 3: snake_case module files ---
Write-Host "`n[Rule 3] Module file naming snake_case..." -ForegroundColor Yellow
$badFiles = Get-ChildItem -Path (Join-Path $ROOT 'crates') -Recurse -Filter "*.rs" `
    | Where-Object { $_.Name -cmatch '[A-Z]' -and $_.FullName -notmatch '\\target\\' -and $_.Name -ne 'Cargo.toml' }
if ($badFiles) {
    foreach ($f in $badFiles) {
        Write-Warn "$($f.FullName.Replace($ROOT,'')) -- contains uppercase"
    }
} else {
    Write-Pass "All .rs files are snake_case"
}

# --- Rule 4: Dependency direction ---
Write-Host "`n[Rule 4] Dependency direction check..." -ForegroundColor Yellow
$coreCargo = Join-Path $ROOT 'crates\carpai-core\Cargo.toml'
if (Test-Path $coreCargo) {
    $coreContent = Get-Content $coreCargo -Raw
    if ($coreContent -match 'carpai-cli' -or $coreContent -match 'carpai-server') {
        Write-Fail "carpai-core depends on carpai-cli or carpai-server"
    } else {
        Write-Pass "carpai-core has no reverse dependency"
    }
}

# --- Rule 5: Pub item doc comments (sampling) ---
Write-Host "`n[Rule 5] Pub item doc comments (sampling)..." -ForegroundColor Yellow
$missingDocs = 0
$checked = 0
Get-ChildItem -Path (Join-Path $ROOT 'crates\carpai-core\src') -Recurse -Filter "*.rs" | ForEach-Object {
    $content = Get-Content $_.FullName -Raw
    $items = [regex]::Matches($content, 'pub (fn|struct|enum|trait)\s+(\w+)')
    foreach ($item in $items) {
        $checked++
        $pos = $item.Index
        $lineStart = $content.LastIndexOf("`n", $pos) + 1
        $contextStart = [Math]::Max(0, $lineStart - 200)
        $context = $content.Substring($contextStart, $pos - $contextStart)
        if ($context -notmatch '///') {
            $missingDocs++
        }
    }
}
if ($missingDocs -gt 0) {
    Write-Warn "$missingDocs / $checked pub items missing doc comments (first 5 shown above)"
} else {
    Write-Pass "All pub items have doc comments"
}

# --- Rule 6: Compilation + clippy (skip if -Fast) ---
if (-not $Fast) {
    Write-Host "`n[Rule 6] cargo check..." -ForegroundColor Yellow
    $checkResult = & cargo check --workspace 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Fail "cargo check failed"
    } else {
        Write-Pass "cargo check passed"
    }

    Write-Host "`n[Rule 7] cargo clippy..." -ForegroundColor Yellow
    $clippyResult = & cargo clippy -- -D warnings 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Fail "cargo clippy has warnings/errors"
    } else {
        Write-Pass "cargo clippy passed"
    }
}

# --- Summary ---
Write-Host ""
if ($exitCode -eq 0) {
    Write-Host "[PASS] All convention checks passed -- CONVENTIONS.md v2.1" -ForegroundColor Green
} else {
    Write-Host "[FAIL] Some checks failed -- please fix above issues" -ForegroundColor Red
}
exit $exitCode

# Batch fix: targeted replaces for remaining errors
$root = "d:\studying\Codecargo\CarpAI"
$count = 0

function Replace-InFile($path, $old, $new) {
    if (-not (Test-Path $path)) { return }
    $content = Get-Content $path -Raw -Encoding UTF8 -ErrorAction Stop
    $original = $content
    $content = $content.Replace($old, $new)
    if ($content -ne $original) {
        Set-Content $path $content -Encoding UTF8 -NoNewline
        $global:count++
    }
}

# 1. LoginProviderTarget::Jcode → CarpAI (renamed variant)
Replace-InFile "$root\src\cli\login.rs" 'LoginProviderTarget::Jcode' 'LoginProviderTarget::Carpai'
Replace-InFile "$root\src\cli\provider_init.rs" 'LoginProviderTarget::Jcode' 'LoginProviderTarget::Carpai'
Replace-InFile "$root\src\cli\auth_test\probes.rs" 'LoginProviderTarget::Jcode' 'LoginProviderTarget::Carpai'

# 2. jcode_git_hash → carpai_git_hash, jcode_git_dirty → carpai_git_dirty
Replace-InFile "$root\src\agent\environment.rs" 'jcode_git_hash' 'carpai_git_hash'
Replace-InFile "$root\src\agent\environment.rs" 'jcode_git_dirty' 'carpai_git_dirty'

# 3. scanned_jcode_sessions → scanned_carpai_sessions
Replace-InFile "$root\src\tool\session_search.rs" 'scanned_jcode_sessions' 'scanned_carpai_sessions'
Replace-InFile "$root\src\tool\session_search.rs" 'candidate_jcode_sessions' 'candidate_carpai_sessions'

# 4. Gateway Stream trait → use Arc<dyn Stream> instead
Replace-InFile "$root\src\gateway.rs" 'use crate::transport::Stream' 'use std::sync::Arc'

Write-Host "Applied $count targeted fixes."

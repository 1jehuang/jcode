#!/bin/bash
# ════════════════════════════════════════════════════════════════
#  Post-Batch Migration Verification Script
#  Version: 1.0 (for CarpAI v4.1.1 Architecture Refactor)
#  Usage: ./scripts/post_batch_verify.sh <batch_name> [target_crate]
#
#  Description:
#    Runs comprehensive verification after a batch migration.
#    Creates a post-migration git tag if all checks pass.
#
#  Examples:
#    ./scripts/post_batch_verify.sh batch1 carpai-core
#    ./scripts/post_batch_verify.sh batch3a carpai-core
#    ./scripts/post_batch_verify.sh batch6a carpai-server
# ════════════════════════════════════════════════════════════════

set -euo pipefail

# Colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

# ====================================================================
# [1] Parameter Validation
# ====================================================================

if [ $# -eq 0 ]; then
    echo -e "${RED}❌ Error: No batch name provided${NC}"
    echo ""
    echo "Usage: $0 <batch_name> [target_crate]"
    echo ""
    echo "Arguments:"
    echo "  batch_name    - Batch identifier (e.g., batch1, batch3a, batch5)"
    echo "  target_crate - Crate to verify (default: carpai-core)"
    echo ""
    echo "Examples:"
    echo "  $0 batch1 carpai-core"
    echo "  $0 batch6a carpai-server"
    echo "  $0 batch7 carpai-cli"
    exit 1
fi

BATCH_NAME="$1"
TARGET_CRATE="${2:-carpai-core}"
TIMESTAMP=$(date +%Y%m%d_%H%M%S)
TAG_NAME="post-${BATCH_NAME}-${TIMESTAMP}"

echo -e "${BLUE}🔍 Post-Batch Migration Verification Tool${NC}"
echo -e "${BLUE}==========================================${NC}"
echo ""
echo -e "${YELLOW}Batch Name:${NC}   ${BATCH_NAME}"
echo -e "${YELLOW}Target Crate:${NC}  ${TARGET_CRATE}"
echo -e "${YELLOW}Timestamp:${NC}    ${TIMESTAMP}"
echo ""

# Initialize result tracking
TOTAL_CHECKS=0
PASSED_CHECKS=0
FAILED_CHECKS=0
WARNINGS=0

# Helper functions
pass() {
    TOTAL_CHECKS=$((TOTAL_CHECKS + 1))
    PASSED_CHECKS=$((PASSED_CHECKS + 1))
    echo -e "  ${GREEN}✅ PASS${NC}: $1"
}

fail() {
    TOTAL_CHECKS=$((TOTAL_CHECKS + 1))
    FAILED_CHECKS=$((FAILED_CHECKS + 1))
    echo -e "  ${RED}❌ FAIL${NC}: $1"
}

warn() {
    WARNINGS=$((WARNINGS + 1))
    echo -e "  ${YELLOW}⚠️  WARN${NC}: $1"
}

# ====================================================================
# [2] Layer 1: Compilation Verification (MUST PASS)
# ====================================================================

echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo -e "${BLUE}[Layer 1] COMPILATION VERIFICATION (Must Pass)${NC}"
echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo ""

# Check 1: Target crate compilation
echo -e "${YELLOW}[1/4] Checking ${TARGET_CRATE} compilation...${NC}"
if timeout 180 cargo check -p "${TARGET_CRATE}" 2>&1 | tail -5; then
    pass "cargo check -p ${TARGET_CRATE} (0 errors)"
else
    fail "cargo check -p ${TARGET_CRATE} (errors detected)"
fi

# Check 2: Workspace compilation
echo ""
echo -e "${YELLOW}[2/4] Checking workspace-wide compilation...${NC}"
WORKSPACE_OUTPUT=$(timeout 300 cargo check --workspace 2>&1 || true)
ERROR_COUNT=$(echo "${WORKSPACE_OUTPUT}" | grep -c "error\[" || true)
WARNING_COUNT=$(echo "${WORKSPACE_OUTPUT}" | grep -c "warning:" || true)

if [ "${ERROR_COUNT}" -eq 0 ]; then
    pass "cargo check --workspace (0 errors)"
else
    fail "cargo check --workspace (${ERROR_COUNT} errors)"
fi

if [ "${WARNING_COUNT}" -lt 30 ]; then
    pass "cargo check --workspace warnings (< 30, actual: ${WARNING_COUNT})"
else
    warn "cargo check --workspace warnings (>= 30, actual: ${WARNING_COUNT})"
fi

# Check 3: Clippy lints
echo ""
echo -e "${YELLOW}[3/4] Running Clippy on ${TARGET_CRATE}...${NC}"
if command -v cargo-clippy &> /dev/null || cargo clippy --version &> /dev/null; then
    CLIPPY_OUTPUT=$(timeout 180 cargo clippy -p "${TARGET_CRATE}" 2>&1 || true)
    CLIPPY_WARNINGS=$(echo "${CLIPPY_OUTPUT}" | grep -c "warning:" || true)

    if [ "${CLIPPY_WARNINGS}" -eq 0 ]; then
        pass "cargo clippy -p ${TARGET_CRITE} (0 warnings)"
    else
        warn "cargo clippy -p ${TARGET_CRATE} (${CLIPPY_WARNINGS} warnings)"
    fi
else
    warn "cargo clippy not installed (skipping)"
fi

# Check 4: Format check
echo ""
echo -e "${YELLOW}[4/4] Checking code format...${NC}"
if command -v cargo-fmt &> /dev/null || cargo fmt --version &> /dev/null; then
    if cargo fmt -p "${TARGET_CRATE}" --check 2>&1; then
        pass "cargo fmt --check (properly formatted)"
    else
        warn "cargo fmt --check (formatting issues found, run: cargo fmt -p ${TARGET_CRATE})"
    fi
else
    warn "cargo fmt not installed (skipping)"
fi

# ====================================================================
# [3] Layer 2: Test Verification (Should Pass)
# ====================================================================

echo ""
echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo -e "${BLUE}[Layer 2] TEST VERIFICATION (Should Pass)${NC}"
echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo ""

# Check 5: Target crate tests
echo -e "${YELLOW}[1/3] Running ${TARGET_CRATE} tests...${NC}"
TEST_OUTPUT=$(timeout 300 cargo test -p "${TARGET_CRATE}" 2>&1 || true)
TEST_RESULT=$(echo "${TEST_OUTPUT}" | tail -3)

if echo "${TEST_OUTPUT}" | grep -q "test result:.*0 failed"; then
    pass "cargo test -p ${TARGET_CRATE} (0 failures)"
else
    FAIL_COUNT=$(echo "${TEST_OUTPUT}" | grep -o "[0-9]* failed" | head -1 | awk '{print $1}' || echo "unknown")
    fail "cargo test -p ${TARGET_CRATE} (${FAIL_COUNT} failures)"
fi

# Check 6: Workspace tests (regression check)
echo ""
echo -e "${YELLOW}[2/3] Running workspace tests (regression check)...${NC}"
WS_TEST_OUTPUT=$(timeout 600 cargo test --workspace 2>&1 || true)

if echo "${WS_TEST_OUTPUT}" | grep -q "test result:.*0 failed"; then
    pass "cargo test --workspace (0 failures, no regression)"
else
    WS_FAIL_COUNT=$(echo "${WS_TEST_OUTPUT}" | grep -o "[0-9]* failed" | head -1 | awk '{print $1}' || echo "?")
    warn "cargo test --workspace (${WS_FAIL_COUNT} failures - check for regressions)"
fi

# Check 7: Doc tests
echo ""
echo -e "${YELLOW}[3/3] Running doc tests...${NC}"
DOC_TEST_OUTPUT=$(timeout 180 cargo test --doc -p "${TARGET_CRATE}" 2>&1 || true)

if echo "${DOC_TEST_OUTPUT}" | grep -q "test result:.*0 failed"; then
    pass "cargo test --doc (0 failures)"
else
    warn "cargo test --doc (some doc test failures)"
fi

# ====================================================================
# [4] Layer 3: Functional Verification (Nice to Have)
# ====================================================================

echo ""
echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo -e "${BLUE}[Layer 3] FUNCTIONAL VERIFICATION (Nice to Have)${NC}"
echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo ""

# Check 8: Binary compilation (if applicable)
echo -e "${YELLOW}[1/4] Checking binary builds...${NC}"

case "${TARGET_CRATE}" in
    "carpai-server")
        if timeout 120 cargo build --package carpai-server --release 2>&1 | tail -3; then
            pass "carpai-server binary builds successfully"
            # Try to run health check if server binary exists
            if [ -f "./target/release/carpai-server" ] || [ -f "./target/debug/carpai-server" ]; then
                echo -e "  ℹ️  Server binary built (manual health check recommended)"
            fi
        else
            fail "carpai-server binary build failed"
        fi
        ;;
    "carpai-cli")
        if timeout 120 cargo build --package carpai-cli --release 2>&1 | tail -3; then
            pass "carpai-cli binary builds successfully"
        else
            fail "carpai-cli binary build failed"
        fi
        ;;
    *)
        # For carpai-core, just check lib build
        if timeout 60 cargo build -p "${TARGET_CRATE}" 2>&1 | tail -3; then
            pass "${TARGET_CRATE} library builds successfully"
        else
            fail "${TARGET_CRATE} library build failed"
        fi
        ;;
esac

# Check 9: Dependency graph validation
echo ""
echo -e "${YELLOW}[2/4] Checking dependency graph...${NC}"
if timeout 60 cargo tree -p "${TARGET_CRATE}" --duplicates 2>&1 | grep -q "No duplicates"; then
    pass "Dependency graph (no duplicate dependencies)"
else
    warn "Dependency graph (duplicate deps found - review with: cargo tree -p ${TARGET_CRATE} --duplicates)"
fi

# Check 10: Feature flags
echo ""
echo -e "${YELLOW}[3/4] Checking feature flags...${NC}"
if timeout 60 cargo check -p "${TARGET_CRATE}" --all-features 2>&1 | tail -3; then
    pass "All feature flags compile"
else
    warn "Some feature flags have issues (check output above)"
fi

# Check 11: Security audit (basic)
echo ""
echo -e "${YELLOW}[4/4] Running basic security check...${NC}"
if command -v cargo-audit &> /dev/null; then
    if timeout 60 cargo audit 2>&1; then
        pass "Cargo audit (no vulnerabilities)"
    else
        warn "Cargo audit (vulnerabilities found - review urgently)"
    fi
else
    warn "cargo-audit not installed (skipping security audit)"
fi

# ====================================================================
# [5] Generate Summary
# ====================================================================

echo ""
echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo -e "${BLUE}VERIFICATION SUMMARY${NC}"
echo -e "${BLUE}═══════════════════════════════════════════════════════${NC}"
echo ""
echo -e "Total Checks:  ${TOTAL_CHECKS}"
echo -e "${GREEN}Passed:       ${PASSED_CHECKS}${NC}"
if [ "${FAILED_CHECKS}" -gt 0 ]; then
    echo -e "${RED}Failed:       ${FAILED_CHECKS}${NC}"
else
    echo -e "${GREEN}Failed:       ${FAILED_CHECKS}${NC}"
fi
if [ "${WARNINGS}" -gt 0 ]; then
    echo -e "${YELLOW}Warnings:     ${WARNINGS}${NC}"
else
    echo -e "Warnings:     ${WARNINGS}"
fi
echo ""

# Determine overall status
if [ "${FAILED_CHECKS}" -eq 0 ]; then
    STATUS="✅ ALL CRITICAL CHECKS PASSED"
    STATUS_COLOR="${GREEN}"
    
    # Create post-migration tag
    echo -e "${BLUE}[Creating Post-Migration Tag]${NC}"
    
    LATEST_COMMIT=$(git log --oneline -1)
    RUST_FILE_COUNT=$(find . -name "*.rs" -not -path "./target/*" | wc -l)
    LOC=$(find . -name "*.rs" -not -path "./target/*" -exec wc -l {} + 2>/dev/null | tail -1 | awk '{print $1}')
    
    POST_TAG_MESSAGE="Post-Batch ${BATCH_NAME} Verification Passed ✅

Date: $(date '+%Y-%m-%d %H:%M:%S %Z')
Commit: ${LATEST_COMMIT}
Metrics:
  - Rust files: ${RUST_FILE_COUNT}
  - Lines of code: ${LOC}
  
Verification Results:
  - Total Checks: ${TOTAL_CHECKS}
  - Passed: ${PASSED_CHECKS}
  - Failed: ${FAILED_CHECKS}
  - Warnings: ${WARNINGS}

Generated by: post_batch_verify.sh v1.0"

    if git tag -a "${TAG_NAME}" -m "${POST_TAG_MESSAGE}"; then
        echo -e "${GREEN}✅ Post-migration tag created: ${TAG_NAME}${NC}"
        
        # Push tag
        if git push origin "${TAG_NAME}" 2>&1; then
            echo -e "${GREEN}✅ Tag pushed to remote${NC}"
        else
            echo -e "${YELLOW}⚠️ Could not push tag (remote inaccessible?)${NC}"
        fi
    else
        echo -e "${RED}❌ Failed to create post-migration tag${NC}"
    fi
    
    # Update migration log
    LOG_FILE=".migration-log/${BATCH_NAME}.log"
    if [ -f "${LOG_FILE}" ]; then
        cat >> "${LOG_FILE}" << EOF

## Post-Migration Verification ✅
- **Post-Tag**: ${TAG_NAME}}
- **End Time**: $(date '+%Y-%m-%d %H:%M:%S %Z')
- **Test Results**:
  - Total: ${TOTAL_CHECKS}
  - Passed: ${PASSED_CHECKS}
  - Failed: ${FAILED_CHECKS}
  - Warnings: ${WARNINGS}
EOF
        echo -e "${BLUE}📝 Migration log updated: ${LOG_FILE}${NC}"
    fi
    
else
    STATUS="❌ SOME CRITICAL CHECKS FAILED"
    STATUS_COLOR="${RED}"
    
    echo ""
    echo -e "${RED}╔══════════════════════════════════════════════════╗${NC}"
    echo -e "${RED}║  ⚠️  VERIFICATION FAILED - DO NOT MERGE!        ║${NC}"
    echo -e "${RED}╠══════════════════════════════════════════════════╣${NC}"
    echo -e "${RED}║                                                ║${NC}"
    echo -e "${RED}║  Failed checks need to be fixed before creating  ║${NC}"
    echo -e "${RED}║  the post-migration tag.                       ║${NC}"
    echo -e "${RED}║                                                ║${NC}"
    echo -e "${RED}║  Options:                                       ║${NC}"
    echo -e "${RED}║  1. Fix the failures and re-run this script    ║${NC}"
    echo -e "${RED}║  2. Rollback to pre-batch snapshot:             ║${NC}"
    echo -e "${RED}║     git reset --hard pre-${BATCH_NAME}-*         ║${NC}"
    echo -e "${RED}║                                                ║${NC}"
    echo -e "${RED}╚══════════════════════════════════════════════════╝${NC}"
fi

# Print final summary box
echo ""
echo -e "${STATUS_COLOR}╔══════════════════════════════════════════════════╗${NC}"
echo -e "${STATUS_COLOR}║  ${STATUS}               ║${NC}"
echo -e "${STATUS_COLOR}╠══════════════════════════════════════════════════╣${NC}"
echo -e "${STATUS_COLOR}║                                                ║${NC}"
echo -e "${STATUS_COLOR}║  📦 Batch: ${BATCH_NAME}                                ║${NC}"
echo -e "${STATUS_COLOR}║  🎯 Crate: ${TARGET_CRATE}                              ║${NC}"
if [ -n "${TAG_NAME+x}" ] && [ "${FAILED_CHECKS}" -eq 0 ]; then
    echo -e "${STATUS_COLOR}║  🏷️  Post-Tag: ${TAG_NAME}     ║${NC}"
fi
echo -e "${STATUS_COLOR}║                                                ║${NC}"
echo -e "${STATUS_COLOR}║  📊 Results:                                     ║${NC}"
echo -e "${STATUS_COLOR}║     ✅ Passed:  ${PASSED_CHECKS}                               ║${NC}"
echo -e "${STATUS_COLOR}║     ❌ Failed:  ${FAILED_CHECKS}                               ║${NC}"
echo -e "${STATUS_COLOR}║     ⚠️  Warnings: ${WARNINGS}                               ║${NC}"
echo -e "${STATUS_COLOR}║                                                ║${NC}"
echo -e "${STATUS_COLOR}╚══════════════════════════════════════════════════╝${NC}"
echo ""

# Next steps
if [ "${FAILED_CHECKS}" -eq 0 ]; then
    echo -e "${GREEN}🎉 Batch ${BATCH_NAME} migration verified successfully!${NC}"
    echo ""
    echo -e "${BLUE}📋 Recommended next steps:${NC}"
    echo "  1. Commit your changes:"
    echo "     git add -A"
    echo "     git commit -m \"refactor(${BATCH_NAME}): <description>\""
    echo ""
    echo "  2. Push to remote:"
    echo "     git push origin \$(git branch --show-current)"
    echo ""
    echo "  3. Notify team that Batch ${BATCH_NAME} is complete"
    echo ""
else
    echo -e "${RED}🔧 Action required before proceeding:${NC}"
    echo ""
    echo "  1. Review the failed checks above"
    echo "  2. Fix the issues"
    echo "  3. Re-run: ./scripts/post_batch_verify.sh ${BATCH_NAME} ${TARGET_CRATE}"
    echo ""
    echo "  Or rollback if needed:"
    echo "     git reset --hard pre-${BATCH_NAME}-*"
    echo ""
fi

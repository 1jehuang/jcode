#!/usr/bin/env bash
set -euo pipefail
proofs=$(cd "$(dirname "$0")" && pwd)
cd "${FORM_LANG_DIR:-$HOME/form-lang}"
lake build FormLang.Refine
for proof in "$proofs"/*.lean; do
    lake env lean -DwarningAsError=true "$proof"
done

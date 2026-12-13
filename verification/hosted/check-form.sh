#!/usr/bin/env bash
set -euo pipefail
proofs=$(cd "$(dirname "$0")" && pwd)
cd "${FORM_LANG_DIR:-$HOME/form-lang}"
lake build FormLang.Refine
for proof in "$proofs"/*.lean; do
    lake env lean -DwarningAsError=true "$proof"
done
form=$PWD
cd "$proofs/../.."
artifact=$(mktemp "${JCODE_SCRATCH_DIR:-${TMPDIR:-/tmp}}/hosted-policy.XXXXXXXX")
trap 'rm -f "$artifact"' EXIT
justrust test --locked -p jcode-serverless --test form_mir -- --ignored --nocapture > "$artifact"
python3 "$proofs/check-policy.py" "$form/scripts/form-rust.py" "$artifact"

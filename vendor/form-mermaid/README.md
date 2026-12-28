# Form Mermaid

This is the Rust runtime and test suite from `crates/form-mermaid` in
`1jehuang/jcode-mobile` at `ef060a051f1790c466d1e19a7425295ec8be21d7`.
The crate is unpublished. Keeping the snapshot here lets Jcode build without
a sibling checkout, a Form compiler or the mobile UI dependencies.

`src/` (including the generated `program.rs`) and `tests/` are unmodified.
The manifest points at [the upstream notice](../../docs/FORM_MERMAID_LICENSE.md),
stored in `docs/` so it also ships in Jcode's bundled documentation. This is
the `assets/FormLang-LICENSE.txt` referenced by the generated file.

To refresh, run the exporter checks in the mobile checkout first. Copy its
`src/`, `tests/` and notice together, review the manifest and update the pin
above. Run `cargo test --locked -p form-mermaid -p jcode-tui-mermaid` to
check the exact Form output as well as the terminal integration. Keep TUI
sizing and presentation changes out of the generated runtime.

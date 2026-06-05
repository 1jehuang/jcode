"""Batch fix remaining compilation issues"""
import os, re

root = r"d:\studying\Codecargo\CarpAI"

# Key replacements
fixes = [
    # browser.rs: crate::core::platform → platform doesn't exist there
    (r"src\browser.rs", r'use crate::core::platform;', '// use crate::core::platform; // stub'),
    # env.rs: carpai_core::env → remove
    (r"src\env.rs", r'pub use carpai_core::env::\*;', '// pub use carpai_core::env::*; // stub'),
    # process_title.rs: remove Command/AmbientCommand imports
    (r"src\process_title.rs", r'use crate::cli::args::\{AmbientCommand, Command\};', '// stub imports'),
]

for filepath, old, new in fixes:
    full = os.path.join(root, filepath)
    if not os.path.exists(full):
        print(f"SKIP: {full}")
        continue
    with open(full, 'r', encoding='utf-8') as f:
        content = f.read()
    if old in content:
        content = content.replace(old, new)
        with open(full, 'w', encoding='utf-8', newline='') as f:
            f.write(content)
        print(f"Fixed: {filepath}")
    else:
        print(f"Not found: {old[:50]} in {filepath}")

print("Done.")

#!/usr/bin/env python
"""Batch fix: uses_jcode_compaction → supports_compaction"""
import os, glob

root = r"d:\studying\Codecargo\CarpAI\src"
patterns = [
    "**/agent.rs", "**/agent/compaction.rs", "**/agent_tests.rs",
    "**/provider/mod.rs", "**/provider/jcode.rs",
    "**/provider/openai_provider_impl.rs", "**/provider/bedrock.rs"
]

for pat in patterns:
    for f in glob.glob(os.path.join(root, pat), recursive=True):
        with open(f, 'r', encoding='utf-8') as fh:
            content = fh.read()
        if '.uses_jcode_compaction(' in content:
            new_content = content.replace('.uses_jcode_compaction(', '.supports_compaction(')
            with open(f, 'w', encoding='utf-8', newline='') as fh:
                fh.write(new_content)
            print(f"Fixed: {f}")

print("Done.")

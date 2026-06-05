"""P0 fix: &str/String mismatches + clippy warnings"""
import os, glob

root = r"d:\studying\Codecargo\CarpAI\src"
count = 0

# Pattern 1: serde_json::from_str(data) where data is String → add &
fixes_src = [
    (r"src\tool\codesearch.rs", r'serde_json::from_str::<McpResponse>(data)', r'serde_json::from_str::<McpResponse>(&data)'),
    (r"src\tool\mod.rs", r'max_parallelism as', r'max_parallelism as usize'),
]

for fname, old, new in fixes_src:
    fp = os.path.join(root, fname)
    if os.path.exists(fp):
        with open(fp, 'r', encoding='utf-8') as f:
            c = f.read()
        if old in c:
            c = c.replace(old, new)
            with open(fp, 'w', encoding='utf-8', newline='') as f:
                f.write(c)
            print(f"Fixed: {fname}")
            count += 1

print(f"Done: {count} fixes applied.")

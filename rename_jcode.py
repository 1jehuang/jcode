import os, re, sys

# Safe rename rules — only replace functional code patterns, never comments
# Order: safest first (Cargo.toml = already done)

changed = 0
changed_files = 0

for root, dirs, fnames in os.walk('./crates'):
    if 'target' in dirs: dirs.remove('target')
    for f in fnames:
        if not f.endswith('.rs') and f != 'Cargo.toml':
            continue
        fp = os.path.join(root, f)
        try:
            original = open(fp, encoding='utf-8', errors='replace').read()
        except:
            continue

        modified = original

        # === Layer 1: Config paths (.jcode → .carpai) ===
        # Only match actual path usage, not comments
        modified = re.sub(r'(?<!")(?<!/)\.jcode(/|\\|\b)', '.carpai\\1', modified)
        modified = modified.replace(".jcode'", ".carpai'")
        modified = modified.replace('.jcode"', '.carpai"')

        # === Layer 2: JCODE_ env vars → CARPAI_ ===
        modified = modified.replace('JCODE_', 'CARPAI_')

        # === Layer 3: Rust use paths (jcode_xxx → carpai_xxx) ===
        # Only in use/mod statements, never in comments
        lines = modified.split('\n')
        new_lines = []
        for line in lines:
            stripped = line.strip()
            # Skip comment-only lines
            if stripped.startswith('//') or stripped.startswith('#') or stripped.startswith('*'):
                new_lines.append(line)
                continue
            # Replace crate references in code
            line = re.sub(r'\bjcode_([a-z0-9_]+)::', r'carpai_\1::', line)
            line = re.sub(r'^extern crate jcode_', 'extern crate carpai_', line)
            line = re.sub(r'"jcode-([a-z0-9_-]+)"', r'"carpai-\1"', line)
            new_lines.append(line)
        modified = '\n'.join(new_lines)

        if modified != original:
            open(fp, 'w', encoding='utf-8').write(modified)
            changed += 1
            changed_files += 1
            print(f'  Renamed: {fp}')

# Also fix root config files
for root_file in ['Cargo.toml', 'build.rs', 'Dockerfile', 'docker-compose.yml']:
    try:
        original = open(root_file, encoding='utf-8').read()
        modified = original.replace('JCODE_', 'CARPAI_').replace('.jcode/', '.carpai/').replace('.jcode\\', '.carpai\\')
        if modified != original:
            open(root_file, 'w', encoding='utf-8').write(modified)
            changed += 1
            print(f'  Renamed: {root_file}')
    except: pass

print(f'\nDone: {changed} files renamed')

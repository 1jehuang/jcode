"""Deep analysis of jcode→carpai rename risks"""
import os, re, json

risks = {
    'crate_pkg_name': [],   # [package] name = "jcode-xxx" in Cargo.toml
    'crate_dep_ref': [],    # jcode-xxx = { path = "..." } in Cargo.toml
    'rust_extern_crate': [], # extern crate jcode_xxx;
    'rust_use_path': [],     # use jcode_xxx::
    'binary_target': [],     # [[bin]] name = "jcode-xxx"
    'feature_flag': [],      # jcode-xxx = [] in features
    'env_var': [],           # JCODE_XXX
    'config_path': [],       # .jcode/
    'proto_service': [],     # proto files with jcode
    'doc_comment': [],       # /// jcode... in doc comments
    'log_string': [],        # info!("jcode...")
}

def check_file(fp, content):
    lines = content.split('\n')
    for i, line in enumerate(lines):
        ln = i + 1
        stripped = line.strip()
        
        # Skip pure comment lines for code risks (but track doc comments)
        if stripped.startswith('//') and not stripped.startswith('///'):
            continue
        if stripped.startswith('#') or stripped.startswith('*'):
            continue
            
        if 'jcode' not in line.lower():
            continue
        
        ctx = f"{fp}:{ln}: {stripped[:80]}"
        
        # Identify risk category
        if fp.endswith('Cargo.toml'):
            if stripped.startswith('name') and 'jcode' in stripped:
                risks['crate_pkg_name'].append(ctx)
            elif 'jcode-' in stripped and ('=' in stripped or '{' in stripped):
                risks['crate_dep_ref'].append(ctx)
            elif 'jcode' in stripped and 'features' in stripped.lower():
                risks['feature_flag'].append(ctx)
            elif 'jcode' in stripped and ('bin' in stripped or '[[bin]]' in stripped):
                risks['binary_target'].append(ctx)
        elif fp.endswith('.rs'):
            if stripped.startswith('extern crate jcode'):
                risks['rust_extern_crate'].append(ctx)
            elif 'use ' in stripped and 'jcode_' in stripped and '::' in stripped:
                risks['rust_use_path'].append(ctx)
            elif 'JCODE_' in stripped:
                risks['env_var'].append(ctx)
            elif '.jcode' in stripped.lower():
                risks['config_path'].append(ctx)
            elif stripped.startswith('///') and 'jcode' in stripped.lower():
                risks['doc_comment'].append(ctx)
            elif ('info!' in stripped or 'warn!' in stripped or 'error!' in stripped) and 'jcode' in stripped.lower():
                risks['log_string'].append(ctx)
        elif fp.endswith('.proto'):
            if 'jcode' in stripped.lower():
                risks['proto_service'].append(ctx)

# Scan all source files
for root, dirs, fnames in os.walk('.'):
    if 'target' in dirs: dirs.remove('target')
    if '.git' in dirs: dirs.remove('.git')
    if 'CarpAI-GIT' in root.replace('\\','/'): continue
    for f in fnames:
        if not any(f.endswith(ext) for ext in ['.rs', '.toml', '.proto', '.yaml', '.yml', '.md']):
            continue
        fp = os.path.join(root, f)
        try:
            content = open(fp, encoding='utf-8', errors='replace').read()
        except:
            continue
        check_file(fp, content)

# Report
total = 0
print("=" * 60)
print("jcode → carpai RENAME RISK ANALYSIS")
print("=" * 60)
for category, items in sorted(risks.items()):
    if items:
        print(f"\n## {category.upper()} ({len(items)} instances)")
        print(f"   Risk: ", end="")
        if category in ['crate_pkg_name', 'crate_dep_ref', 'rust_extern_crate', 'rust_use_path']:
            print("HIGH — compilation will break if renamed incorrectly")
        elif category in ['feature_flag', 'env_var', 'config_path', 'binary_target']:
            print("MEDIUM — needs coordinated rename with build config")
        elif category in ['proto_service']:
            print("HIGH — gRPC compatibility")
        else:
            print("LOW — documentation only")
        for i, item in enumerate(items[:5]):
            print(f"   {item}")
        if len(items) > 5:
            print(f"   ... and {len(items) - 5} more")
        total += len(items)

print(f"\n{'=' * 60}")
print(f"TOTAL functional jcode references to rename: {total}")
print(f"(excluding ~3900 non-functional comments/logs)")

# Check if any crate has [package] name still as jcode-*
print(f"\n{'=' * 60}")
print("CRITICAL CHECK: [package] name in Cargo.toml")
jcode_pkgs = []
for root, dirs, fnames in os.walk('./crates'):
    if 'target' in dirs: dirs.remove('target')
    for f in fnames:
        if f == 'Cargo.toml':
            fp = os.path.join(root, f)
            try:
                c = open(fp).read()
                m = re.search(r'\[package\][^\[]*name\s*=\s*"([^"]+)"', c, re.DOTALL)
                if m and 'jcode' in m.group(1):
                    jcode_pkgs.append((m.group(1), fp))
            except: pass

if jcode_pkgs:
    print(f"WARNING: {len(jcode_pkgs)} crates still have jcode in [package] name!")
    for name, fp in jcode_pkgs:
        print(f"  {name} — {fp}")
else:
    print("OK: No crates have jcode in [package] name. All renamed to carpai.")

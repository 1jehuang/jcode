import re
with open('errors_final.txt','r',encoding='utf-8') as f:
    c = f.read()

# Find error blocks for specific files
target_files = ['src\\\\id.rs', 'src\\\\tui\\\\app\\\\dictation.rs', 'src\\\\observability\\\\tracer.rs', 'src\\\\embedding.rs', 'src\\\\observability\\\\logger.rs']

for tf in target_files:
    # Find all error lines that reference this file
    pattern = rf'(error\[.*?\].*?\n.*?-->\s*{tf}:\d+:\d+.*?\n(?:.*?\n)*?.*?\s*\|)'
    matches = re.findall(r'error\[E\d+\][^\n]*\n\s+-->\s*' + tf + r':(\d+):\d+', c)
    if matches:
        print(f'\n=== {tf} ===')
        print(f'  Error lines: {matches}')

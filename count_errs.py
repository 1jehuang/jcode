import re
from collections import Counter
with open('errors_final.txt','r',encoding='utf-8') as f:
    c = f.read()
errs = re.findall(r'-->\s*(.+?):(\d+):(\d+)', c)
files = [e[0] for e in errs]
cnt = Counter(files)
print(f'Total: {len(errs)} errors')
for f,n in cnt.most_common():
    print(f'  {n:3d}  {f}')
codes = re.findall(r'error\[(E\d+)\]', c)
cc = Counter(codes)
print('\nError codes:')
for code,n in cc.most_common():
    print(f'  {code}: {n}')

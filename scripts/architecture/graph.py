# Purpose: Find dependency cycles and forbidden direct ownership-layer edges.
# Invariants: Only reviewed internal file edges enter graph traversal.
# Outbound module/file tree:
# scripts/architecture/graph.py
# └── none
# Inbound consuming file tree:
# scripts/architecture/graph.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py


def analyze(files: dict, boundaries: dict) -> dict:
    adjacency = {path: sorted({edge['target'] for edge in node['outbound']
                              if edge['target'] in files and edge.get('usage') != 'test'
                              and not (edge.get('kind') == 'declaration'
                                       and edge.get('relation') == 'module-declaration'
                                       and bool(edge.get('evidence', '').strip()))})
                 for path, node in files.items()}
    # Iterative reachability avoids recursion limits on large source inventories.
    order, visited = [], set()
    for start in sorted(adjacency):
        stack = [(start, False)]
        while stack:
            path, done = stack.pop()
            if done:
                order.append(path)
            elif path not in visited:
                visited.add(path)
                stack.append((path, True))
                stack.extend((target, False) for target in reversed(adjacency[path])
                             if target not in visited)
    reverse = {path: [] for path in adjacency}
    for source, targets in adjacency.items():
        for target in targets:
            reverse[target].append(source)
    visited, components = set(), []
    for start in reversed(order):
        if start in visited:
            continue
        component, stack = [], [start]
        while stack:
            path = stack.pop()
            if path in visited:
                continue
            visited.add(path)
            component.append(path)
            stack.extend(reverse[path])
        if len(component) > 1 or start in adjacency[start]:
            components.append(sorted(component))
    references = {path: sorted({edge['target'] for edge in node['outbound']
                               if edge['target'] in files}) for path, node in files.items()}
    errors = []
    rules = boundaries.get('forbidden', [])
    if not isinstance(rules, list):
        return {'cycles': sorted(components), 'errors': ['boundaries: forbidden must be array']}
    for rule in rules:
        if not isinstance(rule, dict) or not all(isinstance(rule.get(k), str) and rule[k]
                                               for k in ('from_owner', 'to_owner', 'reason')):
            errors.append('boundaries: invalid forbidden owner rule')
            continue
        for source, targets in adjacency.items():
            for target in targets:
                if (files[source]['owner'] == rule['from_owner'] and
                        files[target]['owner'] == rule['to_owner']):
                    errors.append(f'{source}: forbidden dependency {target}: {rule["reason"]}')
    if boundaries.get('reject_cycles', False):
        errors += ['dependency cycle: ' + ', '.join(c) for c in sorted(components)]
    return {'cycles': sorted(components), 'references': references, 'execution_edges': adjacency, 'errors': sorted(errors)}

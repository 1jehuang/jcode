"""Fix: rename remaining uses_jcode_compaction definitions + analyze dead code"""
import os

root = r"d:\studying\Codecargo\CarpAI\src"

# 1. Rename fn definitions that still use old name
files = [
    "agent_tests.rs", "provider/openai_provider_impl.rs",
    "provider/mod.rs", "provider/jcode.rs", "provider/bedrock.rs"
]
for fname in files:
    path = os.path.join(root, fname)
    if not os.path.exists(path):
        print(f"SKIP: {path}")
        continue
    with open(path, 'r', encoding='utf-8') as f:
        content = f.read()
    new = content.replace('fn uses_jcode_compaction', 'fn supports_compaction')
    if new != content:
        with open(path, 'w', encoding='utf-8', newline='') as f:
            f.write(new)
        print(f"Renamed: {fname}")

# 2. Print dead code analysis
print("\n=== DEAD CODE ANALYSIS ===")
dead_items = {
    "agent_isolation.rs: PooledAgentState::Expired": """NOT USED. Should be activated in gc():
            if agent last_idle_since > ttl: state = Expired → destroy""",
    "agent_isolation.rs: PooledAgent.created_at": """NOT READ. Use in release() to calculate agent lifetime stats""",
    "agent_isolation.rs: RemoteAgentDispatcher.node_discovery": """NOT READ. This is the node discovery channel — 
            should be used to auto-discover GPU nodes via mDNS/gossip""",
    "agent_isolation.rs: RemoteTaskHandle.*": """All fields never read. These are managed but never inspected.
            Should expose via get_stats() or a dashboard API""",
    "agent_isolation.rs: bind_session/unbind_session": """NOT CALLED. SessionAffinity routing needs to call
            bind_session() when dispatching and unbind_session() on completion""",
    "agent_isolation.rs: RemoteTaskStatus (Pending/Running/Completed etc)": """Only Dispatched constructed.
            Task lifecycle state machine should be fully used in dispatch()""",
    "carpai-core: LocalCompletionProvider.timeout": """Reserved. Likely for future timeout-based completion.""",
    "carpai-core: RequestMerger.complete": """Reserved. For merging duplicate requests.""",
}

for item, analysis in dead_items.items():
    print(f"  [{item}]")
    print(f"    {analysis}")
    print()

print("Done.")

"""MCP Server End-to-End Test — matches CarpAI's McpClient protocol flow"""
import subprocess, json, sys, time

server_path = r"d:\studying\Codecargo\CarpAI\mcp-servers\open_autoglm\src\server.py"
p = subprocess.Popen(
    [sys.executable, server_path],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    text=True
)
time.sleep(1)

def send(req: dict) -> dict:
    """Send JSON-RPC request, receive response."""
    p.stdin.write(json.dumps(req) + "\n")
    p.stdin.flush()
    lines = []
    while True:
        line = p.stdout.readline().strip()
        if line.startswith("{"):
            try:
                data = json.loads(line)
                if "id" in data and data["id"] == req.get("id"):
                    return data
            except json.JSONDecodeError:
                continue
        elif line == "":
            break
    return {}

# Step 1: Initialize
init_resp = send({
    "jsonrpc": "2.0", "id": 1, "method": "initialize",
    "params": {
        "protocolVersion": "2024-11-05",
        "capabilities": {"roots": {"listChanged": False}},
        "clientInfo": {"name": "test-client", "version": "1.0"}
    }
})
print(f"[1/4] Initialize: {'OK' if 'result' in init_resp else 'FAIL'}")

# Step 2: Initialized notification
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
print("[2/4] Initialized notification: sent")

# Step 3: List tools
list_resp = send({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
tools = list_resp.get("result", {}).get("tools", [])
print(f"[3/4] Tools listed: {len(tools)} found")
for t in tools:
    print(f"      [{t['name']}] {t.get('description','')[:60]}")

# Step 4: Call a tool (health)
call_resp = send({
    "jsonrpc": "2.0", "id": 3, "method": "tools/call",
    "params": {"name": "health", "arguments": {}}
})
content = call_resp.get("result", {}).get("content", [])
print(f"[4/4] health tool call: {'OK' if content else 'FAIL'}")

p.terminate()
print(f"\n=== RESULT ===")
success = len(tools) >= 15 and content is not None
print(f"{'PASS' if success else 'FAIL'}: {len(tools)} tools available, health check {'OK' if content else 'FAIL'}")

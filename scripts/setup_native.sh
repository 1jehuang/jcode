#!/bin/bash
# CarpAI 原生依赖安装脚本
# 拉取 Ruflo + Parallax 源码到项目根目录

set -e

CARPAI_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
echo "📦 CarpAI 原生依赖安装"
echo "   根目录: $CARPAI_ROOT"
echo ""

# ── 1. Ruflo (ruvnet/ruflo) ──────────────────────────────────────
RUFLO_DIR="$CARPAI_ROOT/ruflo-core"
if [ -d "$RUFLO_DIR/.git" ]; then
    echo "✅ Ruflo 已存在，更新中..."
    cd "$RUFLO_DIR" && git pull
else
    echo "⬇️  拉取 Ruflo (ruvnet/ruflo)..."
    git clone https://github.com/ruvnet/ruflo.git "$RUFLO_DIR"
    cd "$RUFLO_DIR"
fi

# 安装 Ruflo 依赖
if command -v npm &> /dev/null; then
    echo "📦 npm install..."
    npm install
fi

echo "✅ Ruflo 就绪: $RUFLO_DIR"

# ── 2. Parallax (GradientHQ/parallax) ──────────────────────────────
PARALLAX_DIR="$CARPAI_ROOT/parallax-cluster"
if [ -d "$PARALLAX_DIR/.git" ]; then
    echo "✅ Parallax 已存在，更新中..."
    cd "$PARALLAX_DIR" && git pull
else
    echo "⬇️  拉取 Parallax (GradientHQ/parallax)..."
    git clone https://github.com/GradientHQ/parallax.git "$PARALLAX_DIR"
    cd "$PARALLAX_DIR"
fi

# 安装 Parallax
if [ -f "install.sh" ]; then
    echo "📦 ./install.sh..."
    bash install.sh
fi

echo "✅ Parallax 就绪: $PARALLAX_DIR"

# ── 3. 配置 Ruflo → Parallax ──────────────────────────────────────
RUFLO_CONFIG="$HOME/.ruflo/config.yaml"
mkdir -p "$(dirname "$RUFLO_CONFIG")"
cat > "$RUFLO_CONFIG" << 'EOF'
# Ruflo 配置 — LLM 后端指向 Parallax
llm:
  provider: parallax
  parallax:
    endpoint: http://localhost:9090
    model: qwen-coder-7b

parallax:
  master: localhost:9090

agents:
  default_max_concurrent: 4
  default_timeout_secs: 300

memory:
  backend: vector
  path: ~/.ruflo/memory.db
EOF
echo "✅ Ruflo 配置已写入: $RUFLO_CONFIG"

# ── 4. 完成 ───────────────────────────────────────────────────────
echo ""
echo "╔════════════════════════════════════════╗"
echo "║  CarpAI 原生依赖安装完成               ║"
echo "║                                        ║"
echo "║  Ruflo:     $RUFLO_DIR"
echo "║  Parallax:  $PARALLAX_DIR"
echo "║                                        ║"
echo "║  下一步:                                ║"
echo "║  1. 配置 Parallax: 编辑 parallax-cluster/master_config.toml"
echo "║  2. 启动 Parallax Master               ║"
echo "║  3. 启动 Ruflo MCP: npx ruflo mcp start"
echo "║  4. CarpAI 自动通过 adapters/ 调用两者  ║"
echo "╚════════════════════════════════════════╝"

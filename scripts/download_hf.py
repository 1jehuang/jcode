#!/usr/bin/env python3
"""
从 HuggingFace 下载 Qwen3.5 模型

使用方法:
    python scripts/download_hf.py
"""

import os
from pathlib import Path

# 修复 SSL 证书问题
os.environ.pop("REQUESTS_CA_BUNDLE", None)
os.environ.pop("SSL_CERT_FILE", None)

MODEL_ID = "Qwen/Qwen3.5-4B-Instruct-GGUF"
OUTPUT_DIR = Path("./models") / MODEL_ID.replace("/", "_")
OUTPUT_DIR.mkdir(parents=True, exist_ok=True)

print(f"\n{'='*60}")
print(f"下载模型: {MODEL_ID}")
print(f"输出目录: {OUTPUT_DIR}")
print(f"{'='*60}\n")

try:
    from huggingface_hub import snapshot_download
    
    print("[1/1] 下载模型...")
    # 下载常用的量化版本
    model_path = snapshot_download(
        repo_id=MODEL_ID,
        local_dir=OUTPUT_DIR,
        resume_download=True,
        allow_patterns=[
            "*.gguf",
            "*.md",
            "*.json",
        ]
    )
    
    print(f"\n✅ 下载完成: {model_path}")
    
    # 列出文件
    print("\n下载的文件:")
    for f in sorted(OUTPUT_DIR.iterdir()):
        if f.is_file():
            size_mb = f.stat().st_size / (1024 * 1024)
            size_gb = size_mb / 1024
            if size_gb > 1:
                print(f"  - {f.name} ({size_gb:.2f} GB)")
            else:
                print(f"  - {f.name} ({size_mb:.2f} MB)")
    
    print(f"\n{'='*60}\n")
    print("使用提示:")
    print("  - Q4_K_M 是最常用的版本，在质量和速度之间平衡")
    print("  - Q8_0 质量更好，但速度稍慢")
    print(f"\n模型位置: {OUTPUT_DIR}")
    print(f"\n{'='*60}\n")
    
except ImportError:
    print("错误: 需要安装 huggingface_hub 库")
    print("运行: pip install huggingface_hub")
    print("\n或者使用 git 克隆:")
    print(f"  git clone https://huggingface.co/{MODEL_ID} {OUTPUT_DIR}")
except Exception as e:
    print(f"\n❌ 错误: {e}")
    import traceback
    traceback.print_exc()

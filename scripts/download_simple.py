#!/usr/bin/env python3
"""
简单的模型下载脚本，使用 ModelScope 的直接文件下载

使用方法:
    python scripts/download_simple.py
"""

import os
from pathlib import Path
import requests
from urllib.parse import quote

# 修复 SSL 证书问题
os.environ.pop("REQUESTS_CA_BUNDLE", None)
os.environ.pop("SSL_CERT_FILE", None)

MODEL_ID = "qwen/Qwen3.5-4B-GGUF"
OUTPUT_DIR = Path("./models") / MODEL_ID.replace("/", "_")
OUTPUT_DIR.mkdir(parents=True, exist_ok=True)

print(f"\n{'='*60}")
print(f"下载模型: {MODEL_ID}")
print(f"输出目录: {OUTPUT_DIR}")
print(f"{'='*60}\n")

# 首先获取文件列表
print("[1/2] 获取文件列表...")
api_url = f"https://modelscope.cn/api/v1/models/{MODEL_ID}/repo/files?Revision=master"
try:
    response = requests.get(api_url, verify=False, timeout=30)
    response.raise_for_status()
    data = response.json()
    
    if data.get("Code") == 200 and "Data" in data:
        files = data["Data"]
        print(f"  找到 {len(files)} 个文件")
        
        # 打印文件列表
        print("\n  可用文件:")
        for f in files:
            size_mb = f.get("Size", 0) / (1024 * 1024)
            size_gb = size_mb / 1024
            if size_gb > 1:
                print(f"    - {f['Path']} ({size_gb:.2f} GB)")
            else:
                print(f"    - {f['Path']} ({size_mb:.2f} MB)")
        
        # 下载所有文件
        print("\n[2/2] 下载文件...")
        for f in files:
            filepath = f["Path"]
            local_path = OUTPUT_DIR / filepath
            
            if local_path.exists():
                print(f"  跳过已存在: {filepath}")
                continue
            
            # 创建目录
            local_path.parent.mkdir(parents=True, exist_ok=True)
            
            # 下载
            file_url = f"https://modelscope.cn/api/v1/models/{MODEL_ID}/repo?Revision=master&FilePath={quote(filepath)}"
            print(f"  下载: {filepath}")
            
            try:
                with requests.get(file_url, stream=True, verify=False, timeout=300) as r:
                    r.raise_for_status()
                    with open(local_path, 'wb') as f_out:
                        total_size = int(r.headers.get('content-length', 0))
                        downloaded = 0
                        for chunk in r.iter_content(chunk_size=8192):
                            if chunk:
                                f_out.write(chunk)
                                downloaded += len(chunk)
                                if total_size > 0:
                                    progress = (downloaded / total_size) * 100
                                    print(f"    进度: {progress:.1f}%", end='\r')
                        print(f"\n    ✅ 完成")
            except Exception as e:
                print(f"    ❌ 失败: {e}")
                if local_path.exists():
                    local_path.unlink()
        
        print("\n✅ 全部下载完成!")
        print(f"模型位置: {OUTPUT_DIR}")
        
    else:
        print(f"  API 错误: {data}")
        
except Exception as e:
    print(f"\n❌ 错误: {e}")
    import traceback
    traceback.print_exc()

print(f"\n{'='*60}\n")

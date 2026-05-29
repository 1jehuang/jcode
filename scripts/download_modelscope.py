#!/usr/bin/env python3
"""
从 ModelScope 下载模型

使用方法:
    python scripts/download_modelscope.py --model qwen/Qwen3.5-4B-GGUF --output ./models
"""

import argparse
import os
from pathlib import Path


def parse_args():
    parser = argparse.ArgumentParser(
        description="从 ModelScope 下载模型"
    )
    parser.add_argument(
        "--model",
        default="qwen/Qwen3.5-4B-GGUF",
        help="ModelScope 模型 ID，如 qwen/Qwen3.5-4B-GGUF",
    )
    parser.add_argument(
        "--output",
        default="./models",
        help="输出目录 (默认 ./models)",
    )
    return parser.parse_args()


def main():
    args = parse_args()

    # 修复 SSL 证书问题
    os.environ.pop("REQUESTS_CA_BUNDLE", None)
    os.environ.pop("SSL_CERT_FILE", None)

    output_dir = Path(args.output)
    output_dir.mkdir(parents=True, exist_ok=True)

    print(f"\n{'='*60}")
    print(f"开始下载模型: {args.model}")
    print(f"输出目录: {output_dir}")
    print(f"{'='*60}\n")

    try:
        import requests
        print("[1/1] 下载模型...")
        
        # 使用 huggingface_hub 方式也可以下载 modelscope 模型
        try:
            from huggingface_hub import snapshot_download
            model_path = snapshot_download(
                repo_id=args.model,
                repo_type="model",
                local_dir=output_dir / args.model.replace("/", "_"),
                resume_download=True,
                token=None,
                endpoint="https://modelscope.cn"
            )
            print(f"\n✅ 下载完成: {model_path}")
        except ImportError:
            # 备选方案：直接使用 requests 下载
            print("未找到 huggingface_hub，尝试直接下载文件...")
            model_path = output_dir / args.model.replace("/", "_")
            model_path.mkdir(parents=True, exist_ok=True)
            
            # 尝试下载 README 和一些常见的 GGUF 文件
            files_to_try = [
                "README.md",
                "config.json",
                "qwen3.5-4b-instruct-q4_k_m.gguf",
                "qwen3.5-4b-instruct-q8_0.gguf",
                "Qwen3.5-4B-Instruct-Q4_K_M.gguf",
                "Qwen3.5-4B-Instruct-Q8_0.gguf",
            ]
            
            base_url = f"https://modelscope.cn/api/v1/models/{args.model}/repo?Revision=master&FilePath="
            
            for filename in files_to_try:
                try:
                    url = base_url + filename
                    print(f"  尝试下载: {filename}")
                    r = requests.get(url, stream=True, verify=False)
                    if r.status_code == 200:
                        with open(model_path / filename, 'wb') as f:
                            for chunk in r.iter_content(chunk_size=8192):
                                f.write(chunk)
                        size_mb = (model_path / filename).stat().st_size / (1024 * 1024)
                        print(f"    ✅ 下载成功 ({size_mb:.2f} MB)")
                except Exception as e:
                    print(f"    跳过: {e}")
        
        # 列出下载的文件
        if model_path.exists():
            print("\n下载的文件:")
            for f in sorted(model_path.iterdir()):
                if f.is_file():
                    size_mb = f.stat().st_size / (1024 * 1024)
                    size_gb = size_mb / 1024
                    if size_gb > 1:
                        print(f"  - {f.name} ({size_gb:.2f} GB)")
                    else:
                        print(f"  - {f.name} ({size_mb:.2f} MB)")
        
        print(f"\n{'='*60}\n")
    except ImportError as e:
        print(f"错误: 缺少依赖库: {e}")
        print("请安装依赖:")
        print("  pip install huggingface_hub requests")
    except Exception as e:
        print(f"\n❌ 下载失败: {e}")
        import traceback
        traceback.print_exc()


if __name__ == "__main__":
    main()

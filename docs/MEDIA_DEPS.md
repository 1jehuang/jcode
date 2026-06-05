# CarpAI 媒体引擎 — 外部依赖安装指南

## 核心依赖

| 功能 | Rust Crate | 系统依赖 | 安装方式 |
|------|-----------|---------|---------|
| 图片处理 | `image` | 无 (纯Rust) | 自动 |
| 语音识别 | `whisper-rs` | `whisper.cpp` + 模型 | `brew install whisper-cpp` / 源码编译 |
| OCR | `leptess` | `tesseract` + `leptonica` | `brew install tesseract` / `apt install tesseract-ocr` |
| 视频处理 | `ffmpeg-next` | `ffmpeg` | `brew install ffmpeg` / `apt install ffmpeg` |

## 安装命令

### macOS
```bash
brew install ffmpeg tesseract tesseract-lang cmake
# Whisper: clone whisper.cpp
git clone https://github.com/ggerganov/whisper.cpp
cd whisper.cpp && make -j4
# Download model
bash models/download-ggml-model.sh small
```

### Ubuntu/Debian
```bash
apt install -y ffmpeg tesseract-ocr libtesseract-dev libleptonica-dev cmake
# Whisper: same as macOS
```

### Windows
```powershell
# Use Chocolatey
choco install ffmpeg tesseract cmake
# Build whisper.cpp with CMake
```

## 启用编译

```bash
cargo build -p carpai-media --features media-full
```

## 模型下载

| 模型 | 大小 | 用途 |
|------|------|------|
| `whisper-small.bin` | ~500MB | 英语语音识别 |
| `whisper-tiny.bin` | ~78MB | 快速识别/测试 |
| `tesseract-ocr-eng` | ~30MB | 英语OCR |

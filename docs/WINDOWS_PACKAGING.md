# CarpAI Windows 打包方案

## 三个产品

| 产品 | 二进制 | 内置 Worker | 最大客户端 | 目标客户 |
|------|------|:--:|:--:|------|
| **carpai-enterprise** | `carpai-enterprise.exe` | Parallax Master + Worker | 200 程序员 + 100 网吧 | 企业 |
| **carpai-server** | `carpai-server.exe` | Parallax Worker | 20 程序员 | 小团队 |
| **carpai-cli** | `carpai-cli.exe` | 本地 7B 模型 | 1 人 | 个人 |

## 打包策略：全部融合

```
carpai-enterprise.exe 自解压 → 临时目录 → 运行
  ├─ carpai-server.exe           (Rust 编译)
  ├─ node.exe + npm/             (Node.js 便携版，内嵌)
  ├─ ruflo-core/                 (Ruflo 源码，内嵌)
  ├─ python-embed/               (Python 便携版，内嵌)
  ├─ parallax-cluster/           (Parallax 源码 + 依赖，内嵌)
  ├─ models/                     (7B 量化模型，可选)
  └─ install.bat                 (一键安装脚本)

安装过程（全自动）：
  1. 解压到 C:\Program Files\CarpAI\
  2. cd ruflo-core && ..\node\npm install --production
  3. cd parallax-cluster && ..\python-embed\python -m pip install -e .
  4. 注册 Windows 服务：carpai-enterprise serve
  5. 开机自启
```

## 实现方式

### Step 1：内嵌 Ruflo + Parallax 源码

```bash
# 从 GitHub 下载 zip（国内用镜像）
# Ruflo: https://gitcode.com/gh_mirrors/rtk4/ruflo
# Parallax: https://gitcode.com/gh_mirrors/rtk4/parallax

# 放到项目里
crates/carpai-enterprise/vendor/
  ├── ruflo-core.zip       # Ruflo 源码
  └── parallax-cluster.zip  # Parallax 源码
```

### Step 2：build.rs 编译时内嵌

```rust
// crates/carpai-enterprise/build.rs
fn main() {
    // 解压 vendor 目录中的 zip 到 OUT_DIR
    // 运行时从嵌入的资源中提取
    println!("cargo:rerun-if-changed=vendor/");
}
```

### Step 3：运行时自动安装

```rust
// 首次启动时
fn ensure_native_deps() {
    if !ruflo_installed() {
        extract_zip("vendor/ruflo-core.zip", &data_dir);
        run_npm_install(&data_dir.join("ruflo-core"));
    }
    if !parallax_installed() {
        extract_zip("vendor/parallax-cluster.zip", &data_dir);
        run_pip_install(&data_dir.join("parallax-cluster"));
    }
}
```

## 三个产品的 Cargo.toml feature 差异

```toml
# carpai-enterprise
[features]
default = ["enterprise", "parallax-master", "ruflo", "multi-tenant"]
enterprise = []
parallax-master = []
ruflo = []
multi-tenant = []
max_clients = 200

# carpai-server
[features]
default = ["parallax-worker"]
parallax-worker = []
max_clients = 20

# carpai-cli
[features]
default = ["local-model", "tui"]
local-model = []
tui = []
max_clients = 1
```

## 一键安装脚本（Windows）

```batch
@echo off
echo CarpAI Enterprise Installer
echo.

:: 1. 自解压到安装目录
set INSTALL_DIR=C:\Program Files\CarpAI
mkdir "%INSTALL_DIR%" 2>nul
xcopy /E /Y "%~dp0*" "%INSTALL_DIR%"

:: 2. 安装 Ruflo
echo Installing Ruflo...
cd "%INSTALL_DIR%\ruflo-core"
"%INSTALL_DIR%\node\npm.cmd" install --production

:: 3. 安装 Parallax
echo Installing Parallax...
cd "%INSTALL_DIR%\parallax-cluster"
"%INSTALL_DIR%\python-embed\python.exe" -m pip install -e . --no-deps

:: 4. 注册 Windows 服务
echo Registering service...
sc create "CarpAI Enterprise" binPath= "\"%INSTALL_DIR%\carpai-enterprise.exe\" serve" start= auto
sc start "CarpAI Enterprise"

echo.
echo CarpAI Enterprise installed successfully!
echo Service: CarpAI Enterprise (auto-start)
echo Config: %INSTALL_DIR%\config\server.toml
pause
```

## 部署流程

### 办公室（生成安装包）

```powershell
# 1. 下载源码包（一次性，用国内镜像）
# Ruflo
curl -L -o vendor/ruflo-core.zip https://gitcode.com/gh_mirrors/rtk4/ruflo/-/archive/main/ruflo-main.zip
# Parallax  
curl -L -o vendor/parallax-cluster.zip https://gitcode.com/gh_mirrors/rtk4/parallax/-/archive/main/parallax-main.zip

# 2. 编译
cargo build --release -p carpai-enterprise

# 3. 打包
# 输出: target/release/carpai-enterprise.exe（自解压安装包）
```

### 网吧/客户端（运行安装包）

```powershell
# 双击 carpai-enterprise.exe → 自动安装 → 重启 → 开始工作
```

## 版本升级

```
新版本 Ruflo/Parallax 发布：
  1. 下载新 zip → 替换 vendor/
  2. cargo build --release
  3. 生成新安装包
  4. 分发 → 覆盖安装 → 自动迁移配置

不需要手动 git clone、手动 npm install。
一个 exe 包含一切。
```

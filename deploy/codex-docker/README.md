# Codex 账号池网关（纯开源 Docker 一键部署包）

本部署包包含完整可独立运行的 Codex 网关服务：
- `kin-gateway`：Rust 网关控制面 + SFQ 公平排队 + GCRA RPM 限流 + Windows 离线客户端分发与自动同步
- `kin-codex-kernel`：纯开源 Rust ABI 2 Codex 共享内核（单账号独立连接池与 Cookie 隔离）
- Codex 精简控制台（GPT 总览、自定义分组池/降智池、统一用户与权限、无桌面 OAuth 登录导入、Windows 客户端下载页）

---

## 1. 服务器部署步骤

### 方式 A：直接加载已打包镜像（推荐，秒级启动）
```bash
docker load -i vm2api-codex-latest.tar.gz
```

### 方式 B：在服务器从源码构建镜像
```bash
# 在项目根目录执行
docker build -f Dockerfile.codex -t vm2api-codex:latest .
```

### 启动服务
```bash
cd deploy/codex-docker
cp .env.example .env
# 编辑 .env，修改管理员密码、数据库密码与随机密钥（openssl rand -hex 32）
vim .env

docker compose up -d
# 验证健康检查
curl -fsS http://127.0.0.1:8787/health
```

启动完成后打开控制台：`http://<服务器IP>:8787/cc`

---

## 2. 内网断网 Windows 电脑安装与升级 Codex

1. 管理员登录控制台 → 左侧 **「客户端下载」** → 点击 **「立即同步最新版」**（服务器会自动通过可用代理或直连拉取 GitHub 官方最新版 `codex-x86_64-pc-windows-msvc.exe.zip` 并缓存到 `./share/downloads/codex-windows/`）。
2. 完全断网的 Windows 10/11 电脑只需打开 **PowerShell**，运行控制台页面里复制的一行命令：
   ```powershell
   irm 'http://<服务器IP>:8787/downloads/codex/windows/install.ps1' | iex
   ```
3. 脚本会自动完成：
   - 从本服务器下载离线包并校验 SHA256
   - 安装 `codex.exe` 到 `%LOCALAPPDATA%\codex\bin` 并写入用户 `PATH`
   - 写入断网专用 `%USERPROFILE%\.codex\config.toml`（已关闭启动联网检查更新，直连内网网关）
   - 引导输入管理员在「用户与权限」中分配的 `sk-vm-...` API Key
4. **后续升级**：服务器开启 `VM2API_CODEX_CLIENT_AUTO_SYNC=1` 后会自动检测并同步官方新版；内网 Windows 电脑随时运行 `codex-update` 即可自动校验并升级到服务器最新缓存版本。

# Faro

轻量级 OpenAI 兼容网关代理，提供多上游路由、用户密钥管理、统计与基础可观测能力。

管理台的“通知”模块支持按 Cron 定时发送服务器状态与上游 Provider/客户端访问 Key 用量报表，也支持 CPU、内存、上游健康、请求、错误率、Token 和估算成本阈值告警。投递通道包括 SMTP 邮件、带 HMAC-SHA256 签名的通用 Webhook，以及飞书、企业微信、钉钉、Slack、Discord 机器人消息格式，配置与安全说明见 [docs/notifications.md](docs/notifications.md)。

上游配置、模型路由与直接授权已重组；升级前请阅读 [迁移、接口与验收说明](docs/upstream-refactor.md)，并备份数据库。

从 Little Gate 升级时，请把 Prometheus 查询和告警规则中的指标前缀 `little_gate_` 改为 `faro_`。使用通用 Webhook 的接收端也需要读取新的 [`X-Faro-*` 请求头](docs/notifications.md)，签名计算方式保持不变。

## 安装 Faro CLI

CLI 目前仅提供源码。安装 [Rust 和 Cargo](https://rustup.rs/)（Rust 1.88 或更高版本）后，运行以下命令从 GitHub 构建并安装 `faro`。

```bash
cargo install --git https://github.com/un4gt/codex-gate.git --locked faro-cli
```

用 `faro login http://127.0.0.1:8080` 登录本地网关。使用远程网关时，请换成实际的 HTTPS 地址。更多用法见 [CLI 使用说明](cli/README.md)。

更新到 `main` 的最新源码时，在使用 CLI 的机器上执行以下命令。已有登录和模型偏好会保留。

```bash
cargo install --git https://github.com/un4gt/codex-gate.git --locked --force faro-cli
faro --version
```

要安装指定版本，可在命令中加上 `--tag v0.0.68-beta`。如果之前使用过 `faro setup`，用 `faro setup list` 查看已接入的客户端，重新运行对应的 `faro setup <客户端>` 刷新配置。

### Codex 模型选择

直接运行 `faro codex`，在 Codex 中输入 `/model` 选择模型和推理强度。Faro 会将网关允许的 Responses 模型与本机 Codex 自带的模型信息合并。默认显示所有可见模型，无需设置环境变量。

```bash
# 只在选择器里显示这两个模型，按输入顺序排列
faro models codex gpt-6.3-astra gpt-6.2-sol
faro codex

# 查看本地偏好，或恢复全部可见模型
faro models codex
faro models codex --reset
```

偏好只决定菜单展示。手动使用 `--model` 仍可选择其他获授权模型，所有请求均由网关校验权限。使用 `faro setup codex` 持久接入的用户，更新 CLI、模型偏好或网关权限后，请重新运行该命令刷新目录，再重启 Codex。`faro reset codex` 会恢复首次接入前的配置。

### Claude Code 和其他客户端

`faro claude` 会从当前凭据支持 Messages 的模型中选择默认模型。可以用下面的命令指定菜单顺序，示例中的模型 ID 请换成第一条命令列出的实际 ID。

```bash
faro models --protocol messages
faro models claude claude-sonnet-4-5 gemini-4-neon
faro claude
faro models claude --reset
```

Claude Code 和 Codex 分开保存偏好。使用持久配置时，修改偏好后重新运行 `faro setup claude`。Pi、OpenCode、Kilo 等客户端也会按网关返回的协议选择接口，具体支持范围见 [CLI 说明](cli/README.md#gateway-protocols)。

## 部署方式

### 1) Docker Compose 快速部署（使用已发布镜像）

这条路径适合直接在服务器上部署，不需要本地构建源码。

#### 第一步：下载 `docker-compose.yml`

```bash
mkdir -p faro && cd faro
curl -fsSLO https://raw.githubusercontent.com/un4gt/codex-gate/main/docker-compose.yml
curl -fsSLo .env https://raw.githubusercontent.com/un4gt/codex-gate/main/.env.example
```

如果服务器没有 `curl`，也可以改用 `wget`。

#### 第二步：修改 `docker-compose.yml`

下载下来的 `docker-compose.yml` 默认是“从源码构建”，需要把它改成“直接拉取镜像”。

把下面这段：

```yaml
build:
  context: .
  dockerfile: Dockerfile
image: faro:local
```

改成：

```yaml
image: ghcr.io/un4gt/codex-gate:v1.0.0
```

说明：

- `v1.0.0` 请替换成你实际要部署的版本 tag
- 如果你使用 Docker Hub，也可以把镜像地址替换成对应的 Docker Hub 地址

#### 第三步：修改 `.env`

至少设置这些字段：

```bash
ADMIN_TOKEN=replace-with-strong-admin-token
MASTER_KEY=replace-with-strong-master-key
FARO_PORT=8080
CODEX_OAUTH_CALLBACK_LISTEN_ADDR=0.0.0.0:1455
RUST_LOG=info
```

其中：

- `ADMIN_TOKEN`：后台管理鉴权口令，必填
- `MASTER_KEY`：用于密钥加密，强烈建议单独设置
- `FARO_PORT`：宿主机映射端口，默认 `8080`
- `CODEX_OAUTH_CALLBACK_LISTEN_ADDR`：容器内 Codex OAuth 回调监听地址，Docker 中保持为 `0.0.0.0:1455`

#### 第四步：拉取镜像并启动

```bash
docker compose pull
docker compose up -d
```

#### 第五步：检查是否启动成功

```bash
docker compose ps
docker compose logs -f faro
curl -fsS http://127.0.0.1:8080/healthz
curl -fsS http://127.0.0.1:8080/readyz
```

#### 常用运维命令

更新镜像版本：

1. 修改 `docker-compose.yml` 中的镜像 tag
2. 执行：

```bash
docker compose pull
docker compose up -d
```

停止服务：

```bash
docker compose down
```

停止服务并删除数据卷：

```bash
docker compose down -v
```

数据默认存储在 Docker 卷 `<项目名>_faro-data`。如果开启归档，路径为容器内 `/app/data/archive/request_logs`。

从 Little Gate 升级时，先用 `docker volume ls` 确认原数据卷的完整名称，备份后停止旧容器。在原有 `.env` 中设置 `FARO_DATA_VOLUME=<项目名>_little-gate-data`，沿用原来的 `MASTER_KEY` 和数据库配置。未指定 `DB_DSN` 时，网关优先使用 `faro.sqlite`，也能识别已有的 `little_gate.sqlite`。

如果在 Docker 前使用 Nginx、Cloudflare 或其他反向代理，Responses WebSocket 还要求代理透传 `Upgrade` 和 `Connection`，并使用足够长的空闲超时。完整配置和 `101 Switching Protocols` 验证命令见 [Nginx 与 Cloudflare 反向代理](docs/reverse-proxy.md)。

### Codex OAuth 登录

管理台侧边栏的“OAuth 登录”页面支持 OpenAI Codex 浏览器授权码 + PKCE 登录，设备码登录仍可在登录对话框中切换使用。没有 Codex Provider 时，页面会创建默认 Provider 和 `https://chatgpt.com/backend-api/codex` endpoint，然后立即启动登录。

OpenAI Codex 客户端的 redirect URI 固定为 `http://localhost:1455/auth/callback`，因此回调监听端口必须是 `1455`：

- 浏览器与 faro 在同一台机器时，登录完成后 `localhost:1455` 会自动接收回调。
- 浏览器访问的是远程 faro 时，浏览器中的 `localhost` 指向操作者电脑，无法直接到达服务器。保留跳转失败后的地址栏内容，将完整 callback URL 粘贴到登录对话框即可完成登录。
- Docker Compose 只把 `1455` 映射到宿主机 `127.0.0.1`，不会把回调监听器暴露到公网。
- 如果宿主机 `1455` 已被占用，可以删除 Compose 中的 `127.0.0.1:1455:1455` 映射并使用手工 callback；独立二进制监听失败时同样会保留手工提交能力。

OAuth pending 会话仅保存在内存中，服务重启后需要重新发起。Access Token、Refresh Token 和 ID Token 会沿用现有 `MASTER_KEY` 加密存储，不会写入日志或临时明文凭据文件。

完整的登录步骤、Docker/二进制配置、远程回调、管理 API 和故障排查见 [Codex OAuth 登录](docs/codex-oauth.md)。

### 2) Docker Compose 从源码构建（开发/自托管）

如果你就是在当前仓库目录里部署，并且希望按本地代码直接构建，可以使用仓库默认的 `docker-compose.yml`。

```bash
cp .env.example .env
npm --prefix frontend ci
bash scripts/docker-compose-up.sh -d --build
```

这条脚本会显式运行 `manual` stage，先执行前端 smoke tests、前端生产构建和 Rust tests，再调用 Docker Compose。`manual` stage 不会被 Git 自动触发，不能用普通的 `git commit` 或 `git push` 代替。

仓库内的 `Dockerfile` 还会在 Node 24 builder 中重新执行 `npm ci`、前端测试和生产构建；任一步失败都会终止镜像构建。因此即使直接执行 `docker compose up -d --build`，有问题的前端产物也不会进入运行时镜像。

---

### 3) 二进制发布包部署（Linux / Windows）

这条路径适合不能使用 Docker 的服务器。每个 tag 发布后，GitHub Actions 会生成：

- `faro-server-vX.Y.Z-linux-x86_64.tar.gz`
- `faro-server-vX.Y.Z-windows-x86_64.zip`
- `SHA256SUMS`，用于校验上述两个服务端压缩包

发布包内包含后端二进制、管理后台静态资源、二进制部署专用 `.env.example` 和启动脚本。应用本身不会自动读取 `.env` 文件；包内启动脚本会读取同目录 `.env` 并注入当前进程。

#### Linux

```bash
tar -xzf faro-server-vX.Y.Z-linux-x86_64.tar.gz
cd faro-server-vX.Y.Z-linux-x86_64
cp .env.example .env
```

编辑 `.env`，至少设置：

```bash
ADMIN_TOKEN=replace-with-strong-admin-token
MASTER_KEY=replace-with-strong-master-key
LISTEN_ADDR=0.0.0.0:8080
CODEX_OAUTH_CALLBACK_LISTEN_ADDR=127.0.0.1:1455
STATIC_DIR=./static
```

启动：

```bash
chmod +x ./faro-server ./run-faro.sh
./run-faro.sh
```

#### Windows

```powershell
Expand-Archive .\faro-server-vX.Y.Z-windows-x86_64.zip -DestinationPath .
Set-Location .\faro-server-vX.Y.Z-windows-x86_64
Copy-Item .env.example .env
```

编辑 `.env`，至少设置：

```powershell
ADMIN_TOKEN=replace-with-strong-admin-token
MASTER_KEY=replace-with-strong-master-key
LISTEN_ADDR=0.0.0.0:8080
CODEX_OAUTH_CALLBACK_LISTEN_ADDR=127.0.0.1:1455
STATIC_DIR=./static
```

启动：

```powershell
powershell -ExecutionPolicy Bypass -File .\run-faro.ps1
```

#### 验证

Linux：

```bash
curl -fsS http://127.0.0.1:8080/healthz
curl -fsS http://127.0.0.1:8080/readyz
```

Windows：

```powershell
Invoke-WebRequest http://127.0.0.1:8080/healthz
Invoke-WebRequest http://127.0.0.1:8080/readyz
```

Linux 生产环境可参考发布包中的 `faro.service` 配置 systemd；Windows 如需服务化运行，建议用 NSSM 或 WinSW 包装 `faro-server.exe`。更完整说明见 [docs/binary-deployment.md](docs/binary-deployment.md)。

### 4) 从源码构建二进制（开发/自托管）

前端要求 Node.js `>=22.22.0`，CI 和 Docker 统一使用 Node 24。`frontend/.npmrc` 已启用 `engine-strict`，Node 版本不满足时 `npm ci` 会直接失败，而不是只打印告警。构建机还需要 Rust stable，以及 `prek 0.3.9` 或可执行 `uvx` 的 uv 安装。

Linux/macOS：

```bash
npm --prefix frontend ci
bash scripts/run-prek-checks.sh pre-push
cargo build --release --locked --manifest-path backend/Cargo.toml
mkdir -p dist/faro-local/static
cp backend/target/release/backend dist/faro-local/faro-server
cp -R frontend/dist/* dist/faro-local/static/
cp deploy/binary.env.example dist/faro-local/.env.example
cp deploy/linux/run-faro.sh dist/faro-local/
```

Windows：

```powershell
npm --prefix frontend ci
uvx --from "prek==0.3.9" prek run --stage pre-push --all-files --show-diff-on-failure --fail-fast
cargo build --release --locked --manifest-path backend/Cargo.toml
New-Item -ItemType Directory -Force -Path dist\faro-local\static | Out-Null
Copy-Item backend\target\release\backend.exe dist\faro-local\faro-server.exe
Copy-Item frontend\dist\* dist\faro-local\static -Recurse
Copy-Item deploy\binary.env.example dist\faro-local\.env.example
Copy-Item deploy\windows\run-faro.ps1 dist\faro-local\
```

复制 `.env.example` 为 `.env`，设置 `ADMIN_TOKEN` 和 `MASTER_KEY` 后，按上面的 Linux/Windows 启动方式运行。

### 发布门禁

安装本地 Git hooks（需要 PATH 中已有 `prek`）：

```bash
bash scripts/install-prek-hooks.sh
```

安装脚本调用官方 `prek install --overwrite --prepare-hooks`，并尊重 Git 的有效 `core.hooksPath`。`default_install_hook_types` 只负责默认安装 `pre-commit` 和 `pre-push` shim；每个检查是否运行仍由 `prek.toml` 中的 `stages` 决定。

发布、创建 tag 或人工构建发布包时必须显式运行完整门禁：

```bash
bash scripts/run-prek-checks.sh pre-push
```

不要用未指定 stage 的 `prek run --all-files` 代替；它默认只运行 `pre-commit` stage，可能遗漏 Rust tests。`manual` stage 也永远不会自动运行，只能通过 `bash scripts/docker-compose-up.sh ...` 或显式指定 `--stage manual` 调用。

本地 hooks 可以被跳过，因此不是发布安全边界。`scripts/git-push-with-next-tag.sh` 只允许从 `main` 创建 tag，并会先要求 clean worktree、执行同一个 pre-push 门禁。统一的 `.github/workflows/release.yml` 还会在首个 job 中拒绝非 `main` 的手动运行，以及提交尚未进入 `main` 的 tag；校验通过后才会执行 `.github/workflows/quality-gate.yml`、构建二进制或发布 Docker 镜像。

### 上游 API Base URL

管理台中的服务地址表示完整的 API Base URL。网关会在这个前缀后追加 `/models`、`/chat/completions`、`/responses` 或 `/messages`：

| 配置值 | 模型列表地址 | Chat Completions 地址 | Messages 地址 |
| --- | --- | --- | --- |
| `https://api.openai.com` | `https://api.openai.com/v1/models` | `https://api.openai.com/v1/chat/completions` | `https://api.openai.com/v1/messages` |
| `https://api.openai.com/v1` | `https://api.openai.com/v1/models` | `https://api.openai.com/v1/chat/completions` | `https://api.openai.com/v1/messages` |
| `https://gateway.example.com/openai/v2` | `https://gateway.example.com/openai/v2/models` | `https://gateway.example.com/openai/v2/chat/completions` | `https://gateway.example.com/openai/v2/messages` |
| `https://ark.cn-beijing.volces.com/api/coding/v3` | `https://ark.cn-beijing.volces.com/api/coding/v3/models` | `https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions` | `https://ark.cn-beijing.volces.com/api/coding/v3/messages` |

只有裸域名会为了兼容自动补 `/v1`；只要配置值已有路径，网关就会完整保留该路径。Base URL 不接受查询参数，模型同步固定请求 API Base URL 下的纯 `/models`。

Anthropic 上游只有一个 Provider 类型 `anthropic`，且上游鉴权固定使用 `x-api-key`。网关客户端入站仍接受 `x-api-key` 或 `Authorization: Bearer`（Claude Code 的 `ANTHROPIC_AUTH_TOKEN` 走后者），两者是不同层次。网关支持原生 `/v1/messages`、原生 `/v1/messages/count_tokens` 透传，以及 `openai_compatible` 模型的 Chat → Messages 转换。`anthropic-version` / `anthropic-beta` 会透传，缺失版本时补 `2023-06-01`。

Google Gemini 上游使用 Provider 类型 `gemini`（默认地址 `https://generativelanguage.googleapis.com/v1beta`，裸域名自动补 `/v1beta`），上游鉴权固定使用 `x-goog-api-key`。客户端入站支持 `x-goog-api-key`、`?key=...`、`x-api-key` 或 `Authorization: Bearer`，网关转发上游前会自动剥离 Query 中的 `key`。支持原生 `/v1beta/models`、`/v1beta/models/{model}`、`:generateContent`、`:streamGenerateContent`（SSE 与 JSON 数组流）和 `:countTokens`，详见 [docs/gemini.md](docs/gemini.md)。

`Chat → Messages` 的含义与 `Chat → Responses` 一致：上游是 Chat Completions，本地客户端用 `/v1/messages`。在模型详情中勾选 `Chat → Messages` 后，Claude / Anthropic SDK 才能通过该 `openai_compatible` 模型使用 `/v1/messages`。该模型的 `/v1/messages/count_tokens` 由网关本地估算，不请求 Chat 上游。

排查 `Chat → Responses` 流式请求时，HTTP 200 只表示响应头已发出。正常结束看 `response.completed`；上游因长度或内容过滤截断时看 `response.incomplete` 和 `incomplete_details.reason`。收到上游读取错误、缺少 `[DONE]` 的 EOF、非法 JSON 或网关读取超时时，如果下游连接仍可写，网关发送 `response.failed`，不会重放已输出的工具调用。客户端不要执行失败或截断的工具参数；如果连终止事件都没收到，还需要核对反代及客户端链路。自定义工具的自由文本输入从 Chat 的 JSON 包装中解码后发送，普通函数参数仍逐片传输。

Prompt cache 的关键规则：

- 原生 Messages 请求不改写请求体，客户端 `system` / `tools` / 消息断点原样保留。
- Chat → Messages 保留客户端 `cache_control` 到对应的 OpenAI content part / tool，不额外合成断点；Chat 上游通常使用自动前缀缓存。
- 中途 system/developer 消息保留在消息原位，不提升到顶层，避免追加 reminder 时改变前缀。
- 转换不注入时间戳、随机 ID 或每轮变化的内容；同一 Messages 历史重复转换得到相同的 Chat 消息顺序和工具顺序。
- OpenAI usage 的 `prompt_tokens` 会拆成 Anthropic 的未缓存输入与 cache read/write，避免重复计量。
- 日志用量单元格右上角显示缓存率胶囊：`cache_read / (未缓存输入 + cache_read + cache_write)`，便于直接观察缓存命中情况。

### Provider 请求覆写

新建 Provider 的可选高级区和 Provider 详情页都提供“请求覆写”编辑器，可按 `all`、`chat_completions`、`responses`、`messages`、`gemini` 作用域对发往该上游的 Header 和 JSON Body 执行 `set` / `remove`。Body 路径使用点路径，例如 `client_metadata.x-codex-window-id`；不存在的中间对象会自动创建。匹配具体协议的规则会在 `all` 规则之后执行，因此可用于覆盖通用值。

覆写发生在模型改写、Responses→Chat 转换、Codex 请求规范化和 `include_usage` 注入之后，并在网关完成上游鉴权 Header 构造后执行，因此最终发送内容与管理台预览一致。HTTP Responses、Responses WebSocket 原生转发和 HTTP bridge 都会应用规则；`all` Header 规则也会用于普通兼容 Provider 的 `/models` 同步请求。

规则值支持 `{{request_id}}` 模板。同一客户端请求的 Header、Body、OAuth 重试和 Provider failover 会复用同一个动态 ID；WebSocket 会话内也保持一致。管理台内置“Codex 客户端兼容预设”，会加入与当前 Codex TUI 形态配套的 `User-Agent`、`originator`、`version`、`x-codex-window-id`、`session-id`、`thread-id`，以及 Responses `client_metadata` 指纹，适合处理启用了 `codex_cli_only` 一类客户端门禁的兼容中转站。预设只是可编辑起点；中转若配置了 Codex 最低或最高版本边界，应将 `User-Agent` 中的版本与 `version` 一并调整到允许范围内。

Codex 预设只解决客户端身份与引擎指纹门禁，不会强制覆盖 `instructions`，以免破坏 Code Agent 自己的系统提示词。如果中转通过门禁后改为返回 `instructions is required` 一类 400，应先确认客户端发送了非空 `instructions`，再按实际协议补充 Body 规则。

示例配置：

```json
{
  "headers": [
    {
      "scope": "all",
      "operation": "set",
      "name": "User-Agent",
      "value": "codex-tui/0.146.0 (Ubuntu 22.4.0; x86_64) xterm-256color"
    },
    {
      "scope": "all",
      "operation": "set",
      "name": "originator",
      "value": "codex-tui"
    },
    {
      "scope": "all",
      "operation": "set",
      "name": "version",
      "value": "0.146.0"
    },
    {
      "scope": "all",
      "operation": "set",
      "name": "x-codex-window-id",
      "value": "{{request_id}}"
    }
  ],
  "body": [
    {
      "scope": "responses",
      "operation": "set",
      "path": "client_metadata.x-codex-window-id",
      "value": "{{request_id}}"
    }
  ]
}
```

为避免破坏路由与安全边界，网关拒绝覆写鉴权、Cookie、Host、Content-Length、压缩/连接控制、WebSocket 握手、代理转发/来源以及方法/路径重写 Header，也拒绝覆写 Body 根字段 `model`、`stream`、`type`。配置上限为 64 条 Header 规则、128 条 Body 规则和 256 KiB。

覆写值按普通 Provider 配置持久化，不是密钥保险库；不要把真实 API Key、Access Token 或会话 Cookie 写入规则，鉴权应继续通过 Provider Key / Codex OAuth 配置管理。

## 环境变量说明

### `MASTER_KEY` vs `ADMIN_TOKEN`

- 项目里没有 `ADMIN_KEY` 这个变量；管理端鉴权使用的是 `ADMIN_TOKEN`。
- `ADMIN_TOKEN`：仅用于后台管理 API 鉴权（`/api/v1/*` 的 Bearer Token）。
- `MASTER_KEY`：用于加密/解密上游密钥、以及哈希用户 API Key 的主密钥（数据平面安全根）。

> 建议生产环境必须显式设置 `MASTER_KEY`，且不要与 `ADMIN_TOKEN` 相同。  
> 若直接修改已运行实例的 `MASTER_KEY`，历史密钥解密与 API Key 校验会受影响，需配套做密钥迁移。

### 核心与安全字段

| 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `ADMIN_TOKEN` | 无（必填） | 管理后台 API 鉴权令牌。 |
| `MASTER_KEY` | 空时回退 `ADMIN_TOKEN` | 加密上游密钥、哈希用户 API Key。 |
| `FARO_PORT` | `8080` | Docker 对外映射端口。 |
| `FARO_DATA_VOLUME` | `<项目名>_faro-data` | Compose 挂载到 `/app/data` 的完整卷名。 |
| `OUTBOUND_PROXY_URL` | 空 | 全局出站代理，支持 HTTP、HTTPS、SOCKS5 和 SOCKS5H。 |
| `LISTEN_ADDR` | `0.0.0.0:8080` | 网关监听地址。 |
| `CODEX_OAUTH_CALLBACK_LISTEN_ADDR` | 二进制 `127.0.0.1:1455`；容器 `0.0.0.0:1455` | Codex OAuth 本机回调监听地址；端口必须为 `1455`。 |
| `STATIC_DIR` | `/app/static`（容器） | 前端静态文件目录。 |
| `DB_DSN` | 自动识别 | 新实例使用 `./data/faro.sqlite`。该文件不存在时会沿用已有的 `./data/little_gate.sqlite`。可指定其他 SQLite 路径或 PostgreSQL 连接串。 |
| `DB_MAX_CONNECTIONS` | `2` | 数据库连接池上限。 |
| `RUST_LOG` | `info` | Rust 日志级别。 |

### 缓存与吞吐字段

| 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `INJECT_INCLUDE_USAGE` | `true` | 对流式请求补齐 `stream_options.include_usage=true`。 |
| `API_KEY_CACHE_TTL_MS` | `30000` | API Key 校验缓存 TTL。 |
| `API_KEY_CACHE_MAX_ENTRIES` | `2048` | API Key 缓存条目上限。 |
| `UPSTREAM_CACHE_TTL_MS` | `2000` | 上游快照缓存 TTL。 |
| `UPSTREAM_CACHE_STALE_GRACE_MS` | `30000` | 上游缓存过期后的容错窗口。 |
| `MAX_REQUEST_BYTES` | `4194304` | 单次请求体最大字节数（4MB）。 |
| `USAGE_CAPTURE_BYTES` | `65536` | 非流式响应用量采样窗口总字节数（64KB）。 |
| `USAGE_CAPTURE_TAIL_BYTES` | `16384` | 用量采样窗口中保留尾部的字节数（16KB）。 |
| `LOG_QUEUE_CAPACITY` | `256` | 异步日志/遥测队列容量。 |
| `STATS_FLUSH_INTERVAL_MS` | `5000` | 统计聚合刷新周期。 |

旧版 `MAX_RESPONSE_BYTES` 仍可作为 `USAGE_CAPTURE_BYTES` 的回退值，但新部署建议使用上面的用量采样字段。

### 选路、熔断与超时字段

| 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `ENDPOINT_SELECTOR_STRATEGY` | `weighted` | 弃用兼容字段；地址固定按健康状态及 priority、ID 顺序选择。 |
| `CIRCUIT_BREAKER_FAILURE_THRESHOLD` | `3` | 保留的地址 / Key 熔断阈值；首次故障仍立即进入至少 30 秒冷却。 |
| `CIRCUIT_BREAKER_OPEN_MS` | `30000` | 地址 / Key 熔断基础时长；重复失败指数递增，默认上限 5 分钟，保留更长的原配置。 |
| `UPSTREAM_CONNECT_TIMEOUT_MS` | `2000` | 上游连接超时。 |
| `UPSTREAM_POOL_IDLE_TIMEOUT_MS` | `30000` | 上游连接池空闲连接主动回收时间；最低 1000ms。 |
| `UPSTREAM_POOL_MAX_IDLE_PER_HOST` | `8` | 每个上游主机最多保留的空闲连接数；设为 `0` 可禁用连接复用。 |
| `UPSTREAM_REQUEST_TIMEOUT_MS` | `120000` | 上游请求总超时。 |
| `SESSION_AFFINITY_TTL_MS` | `1800000` | 会话到 Provider 亲和绑定的滑动 TTL（30 分钟）。 |
| `SESSION_AFFINITY_MAX_ENTRIES` | `10000` | 单进程最多保留的会话亲和条目数。 |
| `UPSTREAM_FIRST_EVENT_TIMEOUT_MS` | `60000` | SSE 首个有效事件到达前允许故障转移的等待上限。 |
| `UPSTREAM_FIRST_EVENT_MAX_BYTES` | `65536` | SSE 首个有效事件预检缓冲上限。 |
| `UPSTREAM_STREAM_MAX_MS` | `300000` | 单条流式响应的总时长上限；超时按网关策略结束，不计为上游故障。 |
| `UPSTREAM_RATE_LIMIT_FALLBACK_COOLDOWN_MS` | `30000` | 402/429 未返回 reset 信息时的 key 冷却基准时长。 |
| `CODEX_QUOTA_BLOCK_CAP_MS` | `60000` | Codex OAuth 额度耗尽后，路由最多被阻塞多久再向上游探测；避免窗口重置时间长达数天时无法自动恢复。 |

模型路由先按访问密钥允许的上游、模型库存、协议能力及启停状态筛选候选，再按模型路由目标的优先级与顺序 / 加权策略选择。未单独配置的模型使用默认路由；上游全局权重和组内优先级覆盖不再参与执行。路由级 Sticky 和跨上游 Failover 默认开启；会话绑定按“访问密钥 + 会话 + 请求模型”隔离，原请求缓存标识保持不变。

`GET /v1/models` 要求有效的客户端 Bearer Key，并按直接授权、模型路由、启停、库存、协议支持和 Key 模型限制过滤。Anthropic 客户端携带 `anthropic-version`（或仅用 `x-api-key`）时返回 Anthropic 的 `data / has_more / first_id / last_id` 模型列表结构。临时 Endpoint 健康、quota 和 circuit 不决定模型是否出现在列表中；实际可执行性由请求时的运行状态决定。旧组授权在升级时取上游并集迁移，直接编辑允许列表后不再跟随旧组变化。

网关在尚未请求上游时使用 OpenAI 风格结构化错误。常见 `error.code` 如下：

| HTTP | `error.code` | 含义 |
| ---: | --- | --- |
| `404` | `model_not_found` | 没有 Provider 注册该模型，且不存在未同步库存的兼容 Provider。 |
| `403` | `model_disabled` | Gateway 全局策略或模型别名禁用了模型。 |
| `403` | `model_not_authorized` | 模型已注册，但客户端 Key 未授权匹配的上游。 |
| `400` | `model_protocol_unsupported` | Provider 不支持客户端协议，或 Chat-only 模型未开启 Responses→Chat。 |
| `503` | `model_not_available` | 同步库存中存在模型，但库存已禁用或不可用。 |
| `503` | `model_route_unavailable` | 模型路由排除了所有匹配 Provider。 |
| `503` | `no_upstream_key_for_model` | 没有启用且允许该模型的上游 Key。 |
| `503` | `no_enabled_upstream_endpoint` | 没有启用的上游 Endpoint。 |
| `503` | `all_upstreams_temporarily_unavailable` | 候选因熔断、quota、健康、并发或亲和回避而暂时不可用。 |

一旦上游已经返回响应，网关不会使用上述本地错误包装它：上游状态码、正文和安全响应头直接透传；模型级 `model_not_found` 错误也不会累计 Provider 熔断。`/v1/messages` 的网关本地错误使用 Anthropic `{"type":"error","error":{"type","message"}}` 结构。

每个请求总共最多 **3 次目标尝试**，包含 HTTP、WebSocket 建连、HTTP 桥接和 OAuth 刷新后的重放。正式界面使用 `max_retries`（0–2，默认 1），原 `max_attempts` 在兼容层保留，均受这项总上限约束。第二次尝试前等待 500–750 毫秒，第三次前等待 1000–1250 毫秒；退避与首个响应共同受 `UPSTREAM_REQUEST_TIMEOUT_MS` 截止时间约束。已开始正常输出的长流继续使用原来的读取超时。

地址出现连接错误、超时或服务故障后立即冷却，默认按 **30 / 60 / 120 / 240 / 300 秒**递增。冷却结束只允许一个恢复探测，成功后恢复，失败继续延长。401/403 只冷却对应 Key；402/429 按 Key 隔离额度，支持秒数和 HTTP 日期形式的 `Retry-After`，上游要求超过 5 分钟时不会截短。404 和正文明确标识的模型错误可跨服务切换，不累计服务熔断。健康的备用地址和 Key 仍可使用。

所有候选暂时不可用时立即返回 `503 all_upstreams_temporarily_unavailable`、最早可重试时间与 `Retry-After`，不排队等恢复。客户端应遵守 `Retry-After`；客户端继续请求仍会产生访问日志，但冷却中的目标不会被转发。日志中的实际尝试次数可区分这两种情况。客户端断开后不再发起新重试；已经收到输出或用量的 HTTP/SSE/WS 请求不会重放。

一个上游代表一家服务，多个服务地址共享该服务的 Key。地址按优先级主备使用；Key 默认“按请求轮询”（即使在同一会话内也轮换 Key），也可切换为“按会话轮询（同会话复用）”或“主备顺序”，旧加权配置继续兼容。新建服务、地址和加密 Key 在一个数据库事务中保存；已有上游支持多行批量导入并自动去重、行内开关、脱敏尾号、单 Key 用量与鉴权测活。地址和 Key 排序也整批保存。手动“重置故障状态”会重置服务、地址和 Key 的健康状态，**仍保留上游限流 / 额度等待窗口**。

离线验证：`python3 scripts/run_resilience_regression.py`（先编译后端），覆盖真实请求数量、退避间隔、冷却期间并发拦截、长 Retry-After、地址 / Key 组合切换、流开始后不重放、WebSocket、OAuth 401 重放预算和断开取消。全部使用本地模拟上游与临时数据库。

会话亲和、Provider 并发、EWMA、熔断和 quota 冷却均为进程内内存状态：重启会清空，多副本之间不会自动共享。上游 / 访问密钥配置、直接授权、模型路由和请求决策链日志仍持久化到 SQLite/Postgres；旧调度组仅供过渡接口使用。多副本部署如需全局一致亲和，应在网关前配置稳定的会话级负载分配。

### 留存与归档字段

| 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `REQUEST_LOG_RETENTION_DAYS` | `30` | 请求日志保留天数。 |
| `STATS_DAILY_RETENTION_DAYS` | `400` | 日统计保留天数。 |
| `RETENTION_CLEANUP_INTERVAL_MS` | `21600000` | 留存清理任务执行周期。 |
| `RETENTION_DELETE_BATCH` | `2000` | 每轮清理删除批量大小。 |
| `REQUEST_LOG_ARCHIVE_ENABLED` | `false` | 是否启用请求日志归档。 |
| `REQUEST_LOG_ARCHIVE_DIR` | `/app/data/archive/request_logs` | 归档输出目录。 |
| `REQUEST_LOG_ARCHIVE_COMPRESS` | `true` | 是否压缩归档文件。 |

## `openai_compatible_responses` 本地链路验证

已提供一键脚本验证 responses 专用链路：

```bash
cargo build --manifest-path backend/Cargo.toml
MOCK_PORT=19130 GW_PORT=18130 scripts/test_openai_compatible_responses.sh
```

该脚本会自动验证以下行为：

- `/v1/responses` 正常返回（200）
- `/v1/chat/completions` 不选 responses-only provider，并返回 `400 model_protocol_unsupported`
- `/v1/models` 与 `/v1/models?api_format=responses` 返回相同的协议无关注册表
- responses-only 模型同时出现在两个模型列表入口中
- provider/key 的 models 同步链路可用

测试产物写入 `data/tmp/`，脚本末尾会输出结果 JSON 路径。

## 致谢

Codex OAuth 的客户端画像、installation id 和授权 surface 设计参考了 [zyycn/codex-proxy-rs](https://github.com/zyycn/codex-proxy-rs)（Apache-2.0）。

## 本地验证与回归

- **加密内容恢复（Beta）**：默认关闭，可在「设置 → 高级设置 → Beta 功能」开启。遇到 `invalid_encrypted_content` 时尝试清理加密历史并有限重试，支持 HTTP/SSE、WebSocket 及 Codex OAuth。清理加密压缩项可能丢失早期上下文，详见[恢复行为与边界](docs/encrypted-content-recovery.md)。
- `python3 scripts/run_encrypted_content_regression.py`：使用真实网关和 Python 模拟上游验证加密内容恢复，所有测试账号及数据库均为临时数据。
- `python3 scripts/run_messages_regression.py`：验证原生 `/v1/messages`、`/v1/messages/count_tokens` 与 Chat → Messages 转换、SSE、usage 和缓存断点
- `python3 scripts/run_gemini_regression.py`：验证原生 `/v1beta/models`、`:generateContent`、`:streamGenerateContent`（SSE 与 JSON 数组流）、`:countTokens`、别名路径改写与 `usageMetadata` 计量
- `python3 scripts/run_multikey_rotation_regression.py`：验证同会话内按请求轮询 Key、按会话固定 Key、批量导入与去重、脱敏尾号、单 Key 用量统计、单 Key 鉴权测活与跨上游 `round_robin` 路由
- `python3 scripts/run_model_fallback_regression.py`：验证同上游多模型链（如 `gpt-5.4 → gpt-5.3`）、跨模型自动回退手动开关（默认关闭 / 开启后 429·503·404 自动同上游回退及恢复）、主用一键切换与通配符路由匹配
- `python3 scripts/run_cli_auth_regression.py` 验证 Faro CLI 的 PKCE S256 登录审批、一次性授权码防重放、`/v1/faro/bootstrap` 引导和 Claude Code 双头模型发现。
- `python3 scripts/run_faro_cli_regression.py`：联合真实编译的 `faro` CLI 与 `faro-server` 网关，端到端验证登录、凭证管理、模型查询、`doctor`、`claude`/`codex`/`agy`/`opencode` 零配置启动计划与 `faro run` 实调代理链路
- `python3 scripts/mock_upstream.py`：本地模拟上游（支持带任意 API 前缀的 chat/responses/messages/gemini/models）
- `python3 scripts/bench_gateway.py ...`：基础并发 / 长压 / RSS 采样
- `python3 scripts/bench_failover.py ...`：endpoint / key failover 基线
- `python3 scripts/run_regression.py --archive-compress`：一键跑 build / 长压 / failover / archive 回归

排查“请求越多、容器内存越高”时，不要只比较冷启动与负载峰值。先在停止请求且
`faro_inflight_requests` 回到 `0` 后，连续比较多轮相同负载的稳定基线：

```bash
curl -fsSL http://127.0.0.1:8080/metrics \
  | grep -E 'faro_(process_resident_memory_bytes|system_memory|inflight_requests|telemetry_dropped_total)'
docker stats --no-stream faro
docker exec faro sh -c \
  'cat /sys/fs/cgroup/memory.current; grep -E "^(anon|file|inactive_file|active_file|slab) " /sys/fs/cgroup/memory.stat'
```

`faro_process_resident_memory_bytes` 是网关进程 RSS；
`faro_system_memory_working_set_bytes` 与管理台内存用量会排除可回收的
`inactive_file`；`faro_system_memory_current_bytes` 保留原始 cgroup charge，后者还包含
SQLite/WAL 文件页缓存。数据库随请求日志增长时，`current`、`file` 和 `inactive_file`
上升并不等同于 Rust 堆泄漏。真正需要继续分析的是：相同负载每轮结束、等待超过
`UPSTREAM_POOL_IDLE_TIMEOUT_MS` 后，RSS 与 working set 仍持续阶梯式增长，且没有进入平台。

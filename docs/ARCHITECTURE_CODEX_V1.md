# CLIProxyApi / vm2api 独立演进架构设计（v1：Codex 优先）

> 本文档记录自 `2599075af` 与上游 `dofastted/vm2api` 脱钩后的独立演进架构、防 429 并发/排队/限流设计、Codex 版本兼容策略以及分阶段落地计划。

## 1. 产品与架构定位

- **统一入口，三平台兼容**：以纯 Rust 单进程控制面与网关 `kin-gateway` + PostgreSQL 18 + Redis 8 为唯一核心底座，坚定长期支持 **Codex（OpenAI）、Claude、Gemini** 三大平台接入。
- **阶段聚焦**：v1 优先打透 **Codex** 链路与极简 Web 控制台，不改写任何官方客户端（用户直接配置原版 Codex CLI / Claude Code / Gemini CLI 接入）；后端保留 Claude / Gemini 扩展边界，待 Codex 跑稳后按同一套开源 UDS Kernel 模式补齐。
- **逐步去闭源化**：不再引入新的上游闭源依赖，停止使用闭源收费的 `CRAG` / `CRAGGemini` 商业授权流；后续以 `crates/` 内纯 Rust 开源内核逐步替代闭源预编译二进制。

## 2. 高并发少账号下的防 429 三层漏斗模型

```text
[原版官方客户端：Codex CLI / Claude Code / Gemini CLI]
                         │  标准 API (/v1/responses, /v1/messages, /v1beta)
                         ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 第 1 层：分组池物理隔离 + 需求侧防滥用（User / Key 硬上限）                │
│  • 按人群建池（VIP 池 / 普通共享池），Key 采用 strict_pool 强绑定          │
│  • 一用户一活跃 Key（DB 触发器保障）+ 模型白名单                           │
│  • 单用户并发 + RPM + 两阶段 TPM（入站保守预扣 + 结束按真实 usage 回补）    │
└────────────────────────────────────┬────────────────────────────────────┘
                                     ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 第 2 层：池级「有界用户公平排队」（PoolAdmissionQueue + SFQ 公平轮转）     │
│  • 按 user_id（退化 api_key_id）做 Start-Time Fair Queuing 轮转           │
│  • 忙时每人每轮 1 票，高并发大户不饿死普通用户                              │
│  • 闲时自动借位（Work-Conserving），不浪费空闲槽位                         │
│  • 保留 Continuing 续会话粘性优先（保 Prompt Cache）+ 5s 老化防饿死        │
│  • 有界 queue_max（满即快速 429 + Retry-After）+ 断连 RAII Drop 撤票       │
└────────────────────────────────────┬────────────────────────────────────┘
                                     ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 第 3 层：账号侧硬护栏（守住上游 429 底线，绝不超发）                        │
│  • 账号/槽位并发硬上限（按套餐保守配置）+ 同会话严格串行闸门                │
│  • 账号级 GCRA 平滑 RPM（消除跨分钟边界 2x 突发脉冲，并精准计算唤醒毫秒数） │
│  • 5h / 7d 官方额度水位避让（含 WS 流内 codex.rate_limits 旁路解析）        │
│  • 429 自动冷却切号 + 被动降智识别隔离                                     │
└────────────────────────────────────┬────────────────────────────────────┘
                                     ▼
             [开源 Rust Kernel：独立 SOCKS5 代理 + 持久化设备身份]
```

### 2.1 为什么采用 GCRA 平滑 RPM
传统 60 秒固定窗口允许在 `00:59` 与 `01:00` 分别打满一次配额，2 秒内向同一上游账号发出 2× RPM 突发脉冲。
本架构在 `crates/scheduler/scheduler-core/src/gcra.rs` 引入 **GCRA（Generic Cell Rate Algorithm）**：
- 每节点仅维护 1 个 64 位时间戳 `tat_ms`（理论最早可发车时间）；
- 按 `interval_ms = 60_000 / max_rpm` 匀速推进，仅允许可控的小突发窗口 `burst = max_concurrency.clamp(2, 5).min(max_rpm)`；
- 当账号被平滑限速挡住时，GCRA 直接返回精确的 `next_allowed_at_ms`，交由 `CooldownWakeupHeap` 到点毫秒级唤醒排队请求。

### 2.2 两阶段 TPM（预扣 + 后置回补）
- **入站阶段**：按 `input_tokens_est + min(max_output_tokens, 8192)` 预扣（避免客户端传入 `max_output_tokens=64000` 瞬间锁死分钟配额）。
- **回补/校准阶段**：
  - 请求在上游执行前被拒绝/失败时，全额退还本次预扣；
  - 推理完成后根据真实 `usage` 差额校准（多退少补），在 `GatewayAuthStore` 同时支持 Redis 状态面与进程内回退计数。

## 3. Codex 版本升级抗性设计

Codex 底层沿用**单进程多账号共享协议透传内核**（无需 VM/容器，每号独占 SOCKS5 代理与持久化 `installation_id`），通过 4 条规则最大限度降低官方更新带来的改动成本：
1. **1:1 原生透传**：保留 `try_build_native_responses_passthrough`，原样保留未知 JSON 字段、新工具结构与原始 SSE/WS 流帧。
2. **协议元数据热配置**：`codex.client_version`、`codex.websocket_beta` 与允许透传的 `x-codex-*` 头支持通过 `routing.json` 配置热更新，不再硬编码写死。
3. **旁路 Fail-Open**：额度解析、降智检测、错误码分类遇未知字段/事件时默认原样透传，避免误封健康账号。
4. **执行层开源可控**：Stage 3 以 `crates/codex-kernel` 纯 Rust 二进制替代闭源 `kin-codex-kernel`，兼容现有 ABI 2 UDS 契约（`/internal/health`、`/internal/v1/accounts`、`/internal/v1/codex/responses` HTTP/WS、`/internal/v1/cancel`、`/files`）。

## 4. 精简 Web 控制台边界（v1 Codex 优先）

- **管理员端**：聚焦 `总览`、`统计`、`日志`、`Codex 账号`、`导入账号`、`分组池`、`代理池`、`密钥`、`用户`、`系统设置`（默认落到 `openai-scheduler`）；隐藏 KVM/集群/规格/内核/CRAG 商城/插件/数据库等非核心入口（后端路由保留，便于后续按需恢复 Claude/Gemini）。
- **普通用户端**：仅开放 `接入与配额`（`/keys`，展示个人 Key 管理与原版 Codex CLI 接入指引 + 个人并发/RPM/TPM 配额）、`用量统计`（`/statistics`）、`请求日志`（`/logs`）。

## 5. 分阶段实施路线

- **Stage 1（本轮实现）**：清理托管 Windows Codex 客户端打包与同步热路径冗余 PG ticket 写入；恢复用户自助 `/keys` 权限与官方 Codex CLI 接入指引卡片；精简前端侧栏与默认设置页；修复全部历史冲突单测恢复 100% 绿灯。
- **Stage 2（本轮实现）**：将用户级 SFQ 公平轮转接入 `PoolAdmissionQueue`；落地 `GcraPacer` 平滑单号 RPM 并接入唤醒堆；实现 TPM 两阶段预扣+失败退款/真实用量校准；支持 `routing.json` 热配 Codex 版本与 WebSocket Beta 头。
- **Stage 3（下一阶段）**：新建 `crates/codex-kernel` 纯 Rust 开源内核替代闭源 `kin-codex-kernel`，内置纯 Rust 身份生成替代 `kin-computer`，改造 `Dockerfile` 实现 Codex 全链路零闭源纯源码构建。
- **Stage 4（后续扩展）**：按同一 UDS 契约补齐开源 `agy-kernel`（Gemini）与 `cc-kernel`（Claude），恢复多平台控制台入口并完成高并发压测验收。

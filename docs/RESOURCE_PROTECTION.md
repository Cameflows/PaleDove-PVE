# 资源滥用防护架构与运维指南

本文档说明 PaleDove-PVE 的 **CPU 滥用防护** 与 **网络滥用防护** 本地执行架构、计算口径、离线与重启恢复行为、执行权交接以及故障排查与安全卸载步骤。

> 硬盘 I/O 滥用防护目前仍由 Rust 面板端定时采样并通过 PVE KVM 磁盘参数执行，与宿主机 Agent 负责的 CPU / 网络防护严格隔离，互不覆盖。

---

## 1. 防护整体架构

```text
面板 Rust 后端（配置管理 / 参数校验 / HMAC 签名规则 / 历史审计 / 执行权交接）
        ↓ 签名下发完整规则与指令（GET /api/agent/nodes/protection）
宿主机 Go Agent（能力 resource-protection-v1，独立 goroutine，不依赖心跳）
        ↓ 本地周期批量采样（默认每 10 秒）
PVE 原生监控接口 / 宿主机 nftables 公网计数器
        ↓ Agent 本地状态机判断持续超限与到期恢复
PVE 原生配置 API（pvesh set ... --cpulimit / --net0 / --net1 --digest）
        ↓ 本地持久化状态（/var/lib/paledove/protection/）
向面板签名上报实际状态与事件（POST /api/agent/nodes/protection-state）
```

### 各组件职责边界

- **Rust 面板**：维护套餐与实例规则、校验参数合法性、持久化单调递增的规则版本并签名下发、接收并展示 Agent 上报状态与事件历史、管理节点执行权交接，并对旧版或未安装 Agent 的节点提供兼容执行模式。
- **宿主机 Go Agent**：保存最后一次签名有效的规则与运行状态，在独立 goroutine 中本地定时采样、判断持续超限、执行 PVE 原生限制与到期自动恢复，并在面板离线期间持续运行、面板重连后自动全量同步。
- **Proxmox VE**：提供实例原生监控指标，通过原生 `cpulimit` 与网卡 `rate` 参数实际执行硬限制并持久化实例配置。

### 强制安全约束

- 不在虚拟机或容器内部安装任何代理程序，不依赖 QEMU Guest Agent。
- 禁止 Agent 直接操作 cgroup、管理 QEMU systemd scope、直接编辑 `/etc/pve/` 配置文件，或通过杀进程 / 暂停进程方式限速。
- 所有资源限制最终均通过 PVE 原生 API 执行。

---

## 2. Agent 本地执行原理

- **独立生命周期**：Agent 在启动主循环时同步启动独立的防护 goroutine，先从本地磁盘加载状态并处理崩溃对账与已到期限制恢复，不等待也不绑定面板心跳成功。
- **零每实例常驻协程**：采用统一调度器按节点周期调度，无防护规则的宿主机不产生额外 `pvesh` 进程开销。
- **节点级批量采集**：每个周期最多执行一次 `qemu --full 1`、一次 `lxc` 及一次必要的 `netstat` 查询；仅在即将修改 / 恢复配置、规则变化或崩溃对账时读取单台实例的 `/config`。
- **串行与有限并发执行**：同一实例的 PVE 配置写入强制串行化，节点级写并发上限为 4；CPU 与网络同一周期均需变更时合并为单次 `pvesh set` 调用，并跳过无变化的重复写入。
- **实例身份严格校验**：每次写入或恢复 PVE 前重新读取 `/config`，校验本地节点、实例类型（`qemu`/`lxc`）、VMID、`description` 中的 `paledove-id` 与 `paledove-name`、非模板、无 PVE 锁定（`lock`）；携带 `digest` 并发保护并在冲突时重读重试；若返回异步 `UPID`，轮询任务结束并确认 `exitstatus` 为 `OK` 或 `WARNINGS:` 才提交成功。

---

## 3. PVE 原生限制机制

### CPU 限制（`cpulimit`）

- CPU 防护仅修改 `cpulimit`，绝不修改 `cores`、`sockets`、`cpuunits`、`memory`、`swap`、磁盘或网卡参数。`cpuunits` 继续由面板按 CPU 优先级正常管理。
- 换算公式（Rust 与 Go 完全一致）：
  $$\text{cpulimit} = \frac{\text{round}(\text{分配核数} \times \text{配额百分比})}{100}$$
  - `1 核 × 1% = 0.01`（不将低于 5% 的配额强行抬高为 5%）
  - `1 核 × 50% = 0.5`
  - `2 核 × 25% = 0.5`
  - `4 核 × 20% = 0.8`
  - `4 核 × 100% = 4`（100% 明确写入核数，不误处理为无限制）
  - 未配置基础配额 = `0`（PVE 无限制）
- KVM 的 `cpulimit` 不允许超过 128 核。

### 网络带宽限制（网卡 `rate`）

- PVE 网卡 `rate` 参数单位为 **MB/s**（浮点数），Rust 与 Go 统一按 3 位小数换算并去除尾随零：
  - `100 Mbps = 12.5 MB/s`
  - `50 Mbps = 6.25 MB/s`
  - `10 Mbps = 1.25 MB/s`
  - `2 Mbps = 0.25 MB/s`
  - `1 Mbps = 0.125 MB/s`
- 修改网卡限速时先读取现有 `net0` / `net1` 配置，仅替换或新增 `rate=` 字段，完整保留 MAC 地址、网卡型号、bridge、firewall、VLAN tag、mtu、queues、IP、网关及其他未知参数，绝不修改 `net2`（VPC）。
- **多网卡限制说明**：PVE 每张网卡仅支持单个对称 `rate` 参数（同时约束上下行），且 `net0` 与公网 IPv6 `net1` 分别限速，**并非多网卡合计硬上限**。

---

## 4. CPU 与网络计算公式及优先级

### CPU 触发占比

为避免配置了基础配额（如 4 核 50%）的实例永远无法触达 90% 阈值，触发比例按**实际可用 CPU 配额**计算：

$$\text{基础可用核心数} = \begin{cases} \text{分配核心数} \times \frac{\text{基础配额百分比}}{100}, & \text{已配置基础配额} \\ \text{分配核心数}, & \text{未配置基础配额} \end{cases}$$

$$\text{实际使用核心数} = \text{PVE 归一化 cpu} \times \text{PVE cpus}$$

$$\text{防护占用比例(\%)} = \frac{\text{实际使用核心数}}{\text{基础可用核心数}} \times 100\%$$

示例：分配 4 核、基础配额 50%（可用 2 核），实例实际消耗 1.8 核（PVE 返回 `cpu=0.45, cpus=4`），防护占用比例为 `1.8 / 2.0 × 100% = 90%`。

- 临时 `limit` 字段保持现有语义（按已分配核数的百分比计算硬上限）。
- 参数校验要求：临时 `limit` 必须严格低于原基础配额，且严格低于按可用配额换算的实际触发阈值（`limit < basePct` 且 `limit × 100 < basePct × threshold`），防止触发防护后反而提高 CPU 上限。

### 网络实际带宽与触发占比

- 基础带宽基准：PVE 单卡为对称限速，非对称套餐取上下行非零上限中的较小值（面板实际下发给 PVE 的有效带宽）；未设置基础带宽时禁止启用网络防护。
- 使用真实单调时钟间隔 $\Delta t$（秒）与 64 位无符号字节计数器计算速率：
  $$\text{Mbps} = \frac{(\text{当前累计字节} - \text{上次累计字节}) \times 8}{\Delta t \times 1{,}000{,}000}$$
- 入站与出站分别计算占比，取较高者作为判断依据。
- 缺少逐网卡数据、计数器回退/重置、代次变化、实例重启、网卡变更或采样间隔过长时，立即中断当前观察计时并重建基线，绝不回退整机总流量。

### 正常配额、滥用防护与流量超额限速优先级

最终生效值始终取所有有效限制中的**最严格值**：

- 示例：套餐带宽 `100 Mbps`，网络滥用防护临时限速 `10 Mbps`，流量超额限速 `5 Mbps` → 实际生效 `5 Mbps`。
- 网络防护到期后，仍保持流量超额限速 `5 Mbps`；流量周期重置后，恢复套餐 `100 Mbps`。
- 防护期间管理员若调整了基础配额或带宽（例如将套餐带宽从 100 Mbps 改为 50 Mbps），恢复时按**最新收到的有效基础配置**重新计算，绝不覆盖回旧快照。
- Agent 接管后，面板修改内存、磁盘等无关配置时不下发 `cpulimit` / 网卡 `rate`；基线漂移检查不将 Agent 正常施加的更严格临时限制误判为漂移，基线同步与网络修复同样保留当前更严格的临时限速。

---

## 5. VPC 内网排除规则

项目完整保留现有两种流量统计模式，不改变用户已有节点选择：

1. **PVE 原生逐网卡模式（`trafficSource = "pve"`）**：
   - 仅统计主网卡 `net0`（`tap<vmid>i0` / `veth<vmid>i0`）及存在时的公网 IPv6 网卡 `net1`（`tap<vmid>i1` / `veth<vmid>i1`）。
   - **完全排除 `net2`（VPC 专用网卡）及未知网卡**。
   - KVM 优先读取 `qemu --full 1` 中的逐网卡 `nics`；LXC 或缺少 `nics` 的 KVM 使用 `/nodes/{node}/netstat`（`in`/`out` 已是实例视角，按 `(vmid, dev)` 去重）。
   - `netstat` 权限不足或缺少逐网卡数据时，仅暂停对应实例的新超限判断，不影响已有临时限速到期恢复。
2. **Agent 公网地址过滤模式（`trafficSource = "agent"`）**：
   - 复用宿主机 Agent 已有的 `traffic.Collector` 与 `netdev paledove_traffic` nftables 表，不重复建表，不重置也不影响流量计费基线。
   - 规则同步时一并持久化最新的 `trafficTargets`（含所有私网、宿主机、同节点实例及 VPC 网段排除列表），面板离线期间继续按公网过滤流量触发防护。

---

## 6. 面板离线行为

面板停止运行、网络中断或升级服务不可用时：

- Agent 独立防护 goroutine 继续按最后一次签名有效的规则每 10 秒本地采样。
- CPU 防护、网络防护与 VPC / 私网排除全部继续正常工作。
- 离线期间可独立触发新限制，已生效的临时限制到期后自动恢复，无需访问面板数据库。
- 面板侧**不会**因 Agent 心跳超时而自动切回面板执行模式（避免产生双执行者冲突），管理界面会明确标注「数据已过期」与最后同步时间。
- 面板恢复连接后，Agent 自动全量同步当前运行状态与离线期间累积的事件历史（带幂等键去重与单调序号防乱序）。

---

## 7. Agent 重启恢复机制

- **先加载、先恢复，再同步**：Agent 启动后优先加载本地持久化文件，不等待面板心跳成功即恢复已过期的临时限制。
- **未到期限制**：完整保留原触发时间与预计恢复时间（绝对 UTC 时间戳），不丢失也不重复延长恢复时间。
- **已到期限制**：启动后立即尝试调用 PVE 恢复为最新已知基础配置；若恢复失败则保留待恢复状态并按退避策略重试，绝不提前删除限制记录。
- **未触发观察计时**：重启或采样中断后，此前未达到触发条件的 `OBSERVING` 计时会被清空并重新建立。
- **崩溃对账（写入 PVE 前先持久化意图）**：每次修改 PVE 前先将 `pendingIntent` 原子写入 `state.json`。若写入 PVE 成功但 Agent 紧接着崩溃，重启时会读取当前 PVE 实际配置与 `pendingIntent` 对账——已生效则直接提交状态而不重复写入或延长恢复时间，未生效则自动补执行。
- **跨面板/跨节点隔离**：本地状态绑定 `panelId`、`panelUrl` 与 `nodeId`，重新注册到其他面板或节点时自动隔离旧状态，不错误套用。
- **文件损坏保护**：检测到 `rules.json` / `state.json` 损坏时记录错误并上报面板，绝不盲目解除限制或覆盖实例配置。

---

## 8. 防护规则同步机制

- **轻量提示 + 按需拉取**：签名心跳回复仅附带 `{ mode, generation, version, interval }`，仅在代次/版本递增、首次启动无缓存、模式变更或每 5 分钟定期对账时拉取 `GET /api/agent/nodes/protection`。
- **强签名与防回滚**：仅接受 HMAC-SHA256 响应签名有效、响应完整、`nodeId` 一致且 `(generation, version)` 不低于本地记录的规则；网络错误、HTTP 非 200、签名错误、JSON 损坏或响应截断均绝不清空已有规则。
- **空列表与删除/迁移区分**：有效规则响应包含当前节点所有未删除实例。管理员禁用某实例规则时，该实例仍在列表中（`enabled: false`），Agent 会立即将其恢复为最新基础配置；实例被删除或迁往其他节点后不再出现在列表中，Agent 直接停止跟踪而不对其原 VMID 执行任何 PVE 修改。
- **版本刷新闭环**：实例创建、单项/批量配置修改、CPU/带宽调整、规则启停、流量统计模式切换、流量超额限速、流量重置、重装系统、快照恢复、迁移、机房切换、实例删除、VPC 变更及手动解除指令均会原子递增节点 `protectionRuleVersion`。

---

## 9. 执行权交接机制

每个节点持久化维护 `protectionMode`（`panel` / `agent`）、`protectionHandover`（`NONE` / `TO_AGENT` / `TO_PANEL`）与单调递增的 `protectionGeneration`：

- **单执行者保证**：仅当 `protectionMode == "panel"` 且 `protectionHandover == "NONE"` 时，面板才会执行 CPU / 网络防护判断；其余任何状态下面板均不再产生新的 CPU / 网络防护动作。
- **面板 → Agent（`TO_AGENT`）**：
  1. 确认宿主机 Agent 在线、已启用 HMAC 签名且上报能力 `resource-protection-v1`；
  2. 面板置为 `TO_AGENT`、递增 `generation` 与 `ruleVersion`，立即停止新的面板 CPU / 网络判定；
  3. Agent 拉取完整规则及面板当前已生效临时限制（`initialCaps` 与剩余恢复时间），本地持久化并完成 PVE 对账；
  4. Agent 回传 `handoverAck: TAKEOVER`；
  5. 面板核验代次一致后切为 `mode = "agent", handover = "NONE"`。
- **Agent → 面板（`TO_PANEL`）**：
  1. 管理员在宿主机详情页发起切换，面板置为 `TO_PANEL` 并递增 `generation`；
  2. Agent 收到 `mode = "release"` 后立即停止新判定与新写入，将所有当前生效限制与剩余恢复时间上报面板并附带 `handoverAck: RELEASE`；
  3. 面板验证代次后切为 `mode = "panel", handover = "NONE"` 并继续按剩余恢复时间接管。
- **交接中断与离线恢复**：若交接期间网络断开或进程重启，重连后 Agent 会按当前 `generation` 继续完成确认；若 Agent 永久失联无法确认，面板禁止静默切回，必须由管理员确认宿主机已彻底停止 `paledove-agent` 后通过「强制切回面板模式」并递增 `generation` 完成恢复。

---

## 10. 旧节点升级与兼容方案

- **无 Agent 或旧版 Agent 节点**：默认保持 `protectionMode = "panel"`，继续沿用 Rust 面板端防护逻辑，已有套餐、实例与数据 100% 兼容。
- **升级到支持 `resource-protection-v1` 的 Agent**：
  1. 先升级面板并完成数据库迁移（SQLite 启动自动补列，PostgreSQL 执行增量迁移 `20261219030000_agent_resource_protection`）；
  2. 升级宿主机 Agent；
  3. 宿主机 Agent 首次通过签名心跳上报 `resource-protection-v1` 且节点处于初始代次（`generation == 1`）时，面板自动发起平滑 `TO_AGENT` 接管流程；
  4. 若管理员后续手动将节点切回 `panel` 模式（`generation >= 3`），面板会尊重管理员选择，不再自动重新接管，可随时在「宿主机详情 → 概览 → 资源防护」中再次切换。

---

## 11. 本地状态文件位置

默认持久化目录：`/var/lib/paledove/protection/`（目录权限 `0700`，文件权限 `0600`）：

- `/var/lib/paledove/protection/rules.json`：最近一次经 HMAC 签名校验通过的节点防护规则与离线公网排除目标。
- `/var/lib/paledove/protection/state.json`：当前节点绑定信息、执行代次、单调上报序号、各实例已生效限额/恢复时间、写入前意图、待上报事件与已执行指令回执。

特性说明：
- 所有写入均通过同目录临时文件 + `fsync` + 原子 `rename` 完成，内容未变更时跳过写盘。
- 文件内**绝不保存** `AGENT_SECRET`、PVE API Token 或任何面板密钥。
- Agent 自动升级只替换 `/usr/local/bin/paledove-agent`，自动保留 `/var/lib/paledove/protection/` 中的状态文件。

---

## 12. PVE 版本及接口兼容性

- 推荐 **Proxmox VE 8.x**（亦兼容 PVE 7.x 对应接口），Agent 通过宿主机本地 `pvesh` 调用：
  - `pvesh get /nodes/{node}/qemu --full 1 --output-format json`（KVM 含逐网卡 `nics`；若低版本或参数不支持 `--full 1`，自动回退普通 `/qemu` 并依赖 `/netstat`）
  - `pvesh get /nodes/{node}/lxc --output-format json`
  - `pvesh get /nodes/{node}/netstat --output-format json`（LXC 及缺少 `nics` 的 KVM 逐网卡统计）
  - `pvesh get /nodes/{node}/{qemu|lxc}/{vmid}/config --output-format json`（获取 `digest`、归属描述与当前配置）
  - `pvesh set /nodes/{node}/{qemu|lxc}/{vmid}/config --cpulimit ... --net0 ... --digest ... --output-format json`
  - `pvesh get /nodes/{node}/tasks/{upid}/status --output-format json`（等待异步配置任务完成）
- Agent 以 `root` 运行在 PVE 宿主机本地，直接通过本机 `pvesh` 通信，无需在 Agent 中保存面板的 PVE API Token。
- 兼容 PVE API 中 VMID 与字节计数器以 JSON 数字或字符串形式返回的情况。

---

## 13. 故障排查与紧急解除限制

### 查看 Agent 日志与本地状态

```bash
systemctl status paledove-agent
journalctl -u paledove-agent -n 100 --no-pager
ls -la /var/lib/paledove/protection/
cat /var/lib/paledove/protection/state.json
```

### 正常在线解除临时限制

1. 进入面板「实例详情 → 管理 → 资源防护运行状态」。
2. 点击对应资源的「解除临时限制」，面板会向 Agent 下发签名指令并等待 PVE 确认完成后更新状态。

### 面板失联或紧急情况下在宿主机手动解除

先确认实例归属（核对 `description` 中的 `paledove-id` 与 `paledove-name`）：

```bash
# KVM 实例（示例 VMID=101）
qm config 101
# 恢复 CPU 配额（例如 4 核 50% = 2；无限制设为 0）
qm set 101 --cpulimit 2
# 恢复公网网卡限速（保留原有 MAC、bridge、tag、firewall 等全部参数，仅调整 rate，例如 100 Mbps = 12.5 MB/s）
qm set 101 --net0 virtio=AA:BB:CC:DD:EE:FF,bridge=vmbr0,firewall=1,rate=12.5

# LXC 实例（示例 VMID=102）
pct config 102
pct set 102 --cpulimit 0
pct set 102 --net0 name=eth0,bridge=vmbr0,hwaddr=BC:24:11:00:00:01,ip=10.10.0.2/24,gw=10.10.0.1,rate=12.5
```

> 若 Agent 仍在运行且规则仍开启，直接修改 PVE 参数后若实例继续超限仍会重新触发；如需暂停本地自动防护，请在面板禁用对应规则或先按下方步骤安全释放执行权。

---

## 14. Agent 永久卸载前如何安全释放执行权

卸载宿主机 Agent 前，**务必先优雅释放执行权**，避免残留已生效临时限额无法自动恢复或产生双执行者冲突：

1. 在宿主机 Agent 仍在线时，进入面板「宿主机详情 → 概览 → 资源防护」。
2. 将「防护执行方式」切换为 **「面板兼容模式」**。
3. 等待交接徽章消失、当前执行方式变为「面板兼容模式」（表明 Agent 已停止本地判定并把所有生效中的临时限制及剩余恢复时间安全交回面板）。
4. 在宿主机上停止并卸载 `paledove-agent`：
   ```bash
   systemctl disable --now paledove-agent
   rm -rf /var/lib/paledove/protection
   ```
5. 若宿主机上的 Agent 已因故障无法恢复而提前停止/卸载，请先在宿主机确认 `systemctl is-active paledove-agent` 非运行状态，再在面板「资源防护」中选择切回「面板兼容模式」并通过弹窗确认「强制切回面板模式」。

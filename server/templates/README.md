# 宿主机安装脚本

面板在每次下载请求中读取本目录的最新文件，再注入当前节点参数。模板内容不缓存在进程中，也不打包进 `dist/index.js`；修改这些文件后，下次下载立即使用新内容，无需重新构建或重启后端。

| 文件 | 用途 |
| --- | --- |
| `install.sh` | Proxmox VE 宿主机接入、存储与 NAT 网桥配置、创建 API Token、防火墙、Agent 安装及回调 |
| `install-ui.sh` | Proxmox VE 共用的终端交互菜单、存储检查与 RFW 规则参数生成，每次下载嵌入主脚本 |
| `node-uninstall.sh` | Agent / RFW 独立卸载、PaleDove 接入与托管实例清理与二次确认，共用于安装脚本与本地维护命令 |
| `node-manage.sh` | 不含令牌和证书的本地维护入口，保存至 `/usr/local/sbin/paledove-node`，通过 `/usr/local/bin/paledove` 快捷命令启动 |
| `caddy.sh` | Caddy 安装、面板证书认证与回调 |
| `agent-install.sh` | 独立 Agent 安装入口 |
| `agent-setup.sh` | 节点脚本与独立 Agent 共用的下载、校验、配置与 systemd 安装函数 |

Agent 安装脚本在校验下载文件后、兑换安装令牌前检查网络依赖，按系统包管理器补装 `iproute2`（RPM 系为 `iproute`）、`iptables`、`wireguard-tools`、`nftables`，并为 systemd 服务设置完整的系统命令 PATH。`nftables` 同时用于公网流量计费（`netdev paledove_traffic`）和 NAT 端口映射（`inet paledove_nat`）。

`@@PALEDOVE_变量名@@` 是面板注入的占位符，`${变量名}` 是 shell 表达式。不要直接执行原始模板，应执行面板生成的下载命令。参数转义和注入由 `src/services/agent/install-script.ts` 与 `src/install-template.ts` 负责；新增占位符时也要更新对应的参数映射。参数映射或后端逻辑发生变动时仍需构建并重启后端。

生产部署须将本目录与 `dist/` 一起部署，保持为 `server/templates/` 和 `server/dist/`。API 多副本部署时应同步更新各副本的模板文件。文件缺失或占位符未定义时下载请求失败，不回退到旧脚本。所有脚本下载接口禁止客户端和中间代理缓存。

刷新分为两种操作：

- **重新下载脚本**：读取最新模板。节点脚本每次下载还会签发新的 Agent 一次性安装令牌，支持在终端临时选择安装 Agent；之前未使用的 Agent 安装令牌作废。
- **重新生成命令**：节点脚本与 Caddy 签发新的 24 小时安装令牌，旧命令失效。Agent 每次生成命令都替换该节点之前的一次性令牌，30 分钟内有效且仅可兑换一次。刷新不会更换已运行 Agent 的密钥，实际兑换令牌时才轮换密钥。

Caddy 脚本使用面板客户端证书进行 mTLS 认证；客户端证书由开发者管理，文件位于 `server/certs/panel/`（可通过 `PANEL_CERT_DIR` 覆盖）。Proxmox VE 接入本身使用脚本自动创建的专用 API Token（`root@pam!paledove-xxxxxxxx`）与服务端 SSL 证书 SHA-256 指纹固定，不依赖客户端证书。

节点脚本使用行内彩色终端界面：标题、系统与组件状态、数字菜单、`y/n` 确认及分步配置摘要。通过 `/dev/tty` 读取输入，因此 `curl ... | bash` 也可交互。主菜单同时提供「单独卸载 RFW」「单独卸载 Agent」「卸载 PaleDove 接入及托管实例（保留 Proxmox VE）」。也可传入 `--uninstall-rfw`、`--uninstall-agent` 或 `--uninstall` 直接进入对应确认界面，`--install` 直接进入配置向导。卸载在安装依赖之前执行，`--yes`、`--non-interactive` 和 `PALEDOVE_NONINTERACTIVE=1` 均不能绕过卸载确认。

清理节点接入默认取消，需要选择确认并再次输入大写 `YES`。它会停止并删除本机**带有 `paledove-id:` 标记的**受管 LXC 容器与 KVM 虚拟机，撤销面板 API Token，清理 `inet paledove_nat` / `netdev paledove_traffic` nftables 表、Agent、RFW 与 NAT 网桥配置，**保留 Proxmox VE 系统本身、非受管实例、Caddy、UFW 规则与存储池**。

安装向导确认后会写入本地维护脚本 `/usr/local/sbin/paledove-node`，并创建 `/usr/local/bin/paledove` 快捷入口。执行 `paledove`（非 root 用户使用 `sudo paledove`）即可重新打开节点管理菜单，无需有效安装令牌或面板在线。

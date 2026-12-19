#!/usr/bin/env bash
# PaleDove Proxmox VE 节点接入与安装脚本 / PaleDove Proxmox VE node installer
# 节点：@@PALEDOVE_NODE_NAME@@
# 本脚本会检测本机 Proxmox VE，配置 NAT 网桥、存储与内核参数，创建专用 API Token，安装宿主机 Agent，并回调面板完成注册。
# 回调失败时可在面板点击「验证并连接」。
set -Eeuo pipefail

PANEL_URL=@@PALEDOVE_PANEL_URL@@
TOKEN=@@PALEDOVE_TOKEN@@
LOCALE=@@PALEDOVE_LOCALE@@
API_PORT=@@PALEDOVE_API_PORT@@
PVE_NODE=@@PALEDOVE_PVE_NODE@@
POOL_NAME=@@PALEDOVE_POOL_NAME@@
TEMPLATE_STORAGE=@@PALEDOVE_TEMPLATE_STORAGE@@
STORAGE_DRIVER=@@PALEDOVE_STORAGE_DRIVER@@
STORAGE_SOURCE=@@PALEDOVE_STORAGE_SOURCE@@
STORAGE_SIZE=@@PALEDOVE_STORAGE_SIZE@@
NAT_NETWORK=@@PALEDOVE_NAT_NETWORK@@
NAT_CIDR=@@PALEDOVE_NAT_CIDR@@
PORT_RANGE=@@PALEDOVE_PORT_RANGE@@
PUBLIC_IP=@@PALEDOVE_PUBLIC_IP@@
IPV6_ENABLED=@@PALEDOVE_IPV6_ENABLED@@
IPV6_PARENT=@@PALEDOVE_IPV6_PARENT@@
INSTALL_AGENT=@@PALEDOVE_INSTALL_AGENT@@
INSTALL_FIREWALL=@@PALEDOVE_INSTALL_FIREWALL@@
ENABLE_FIREWALL_RULES=@@PALEDOVE_ENABLE_FIREWALL_RULES@@
DEFAULT_FIREWALL_RULES=$ENABLE_FIREWALL_RULES
AGENT_AVAILABLE=@@PALEDOVE_AGENT_AVAILABLE@@

info() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[!]\033[0m %s\n' "$*" >&2; }
die() { printf '\033[1;31m[x]\033[0m %s\n' "$*" >&2; exit 1; }
trap 'die "安装失败（第 $LINENO 行）/ install failed at line $LINENO"' ERR

@@PALEDOVE_INSTALL_UI@@
@@PALEDOVE_NODE_UNINSTALL@@
prepare_install_ui "$@"

[ "$(id -u)" -eq 0 ] || die "请使用 root 运行 / run as root"
[ -r /etc/os-release ] || die "无法识别系统 / unknown OS"
. /etc/os-release
case "${ID:-}" in
  debian|ubuntu) ;;
  *) die "仅支持 Debian / Proxmox VE（当前 ${ID:-unknown}）/ only Debian / Proxmox VE is supported" ;;
esac
select_node_action
dispatch_node_action
export DEBIAN_FRONTEND=noninteractive

command -v pveversion >/dev/null 2>&1 || die "未检测到 Proxmox VE（缺少 pveversion），请先在宿主机安装 Proxmox VE 8+ / Proxmox VE not detected"
command -v pveum >/dev/null 2>&1 || die "缺少 pveum 命令，请确认 Proxmox VE 环境完整 / missing pveum"
command -v pvesm >/dev/null 2>&1 || die "缺少 pvesm 命令，请确认 Proxmox VE 环境完整 / missing pvesm"
systemctl is-active --quiet pvedaemon.service 2>/dev/null || systemctl enable --now pvedaemon.service pveproxy.service >/dev/null 2>&1 || true

# 自动识别本机 PVE 节点名（/etc/pve/local 软链接指向 nodes/<node>）
DETECTED_PVE_NODE=""
if [ -L /etc/pve/local ]; then
  DETECTED_PVE_NODE=$(basename "$(readlink /etc/pve/local)" 2>/dev/null || true)
fi
[ -n "$DETECTED_PVE_NODE" ] || DETECTED_PVE_NODE=$(hostname -s 2>/dev/null || hostname)
if [ -n "$DETECTED_PVE_NODE" ]; then
  PVE_NODE="$DETECTED_PVE_NODE"
fi

info "安装基础依赖 / installing base packages"
apt-get update -y -qq
apt-get install -y -qq curl ca-certificates jq openssl iproute2 util-linux nftables >/dev/null
configure_installation

# Persist a token-free maintenance entry even when this installer was piped to bash.
MANAGER_FILE=$(mktemp /usr/local/sbin/.paledove-node.XXXXXX)
cat > "$MANAGER_FILE" <<'PALEDOVE_NODE_MANAGEMENT'
@@PALEDOVE_NODE_MANAGEMENT@@
PALEDOVE_NODE_MANAGEMENT
chmod 755 "$MANAGER_FILE"
mv -f "$MANAGER_FILE" /usr/local/sbin/paledove-node
ln -sfnT -- /usr/local/sbin/paledove-node /usr/local/bin/paledove

[ -e /dev/kvm ] || warn "未检测到 /dev/kvm，该节点无法运行 KVM 虚拟机 / no /dev/kvm: KVM VMs unavailable"

# 检测公网 IPv6（开启转发之前，避免路由通告被忽略后丢失默认路由）
V6_IF=$(ip -6 route show default 2>/dev/null | awk '{for (i = 1; i < NF; i++) if ($i == "dev") {print $(i + 1); exit}}' || true)
if [ -n "$IPV6_PARENT" ]; then V6_IF="$IPV6_PARENT"; fi
V6_ADDR=""
if [ -n "$V6_IF" ]; then
  V6_ADDR=$(ip -6 -o addr show dev "$V6_IF" scope global 2>/dev/null | awk '!/temporary|deprecated/ {print $4; exit}' || true)
fi

info "配置内核参数 / tuning sysctl"
cat > /etc/sysctl.d/90-paledove.conf <<'EOF'
net.ipv4.ip_forward = 1
net.ipv6.conf.all.forwarding = 1
fs.inotify.max_user_instances = 1048576
fs.inotify.max_user_watches = 1048576
vm.max_map_count = 262144
kernel.keys.maxkeys = 2000
EOF
if [ -n "$V6_IF" ]; then
  V6_KEY=${V6_IF//./\/}
  printf 'net.ipv6.conf.%s.accept_ra = 2\n' "$V6_KEY" >> /etc/sysctl.d/90-paledove.conf
  if [ "$IPV6_ENABLED" = "1" ]; then
    printf 'net.ipv6.conf.%s.proxy_ndp = 1\n' "$V6_KEY" >> /etc/sysctl.d/90-paledove.conf
  fi
fi
if [ "$IPV6_ENABLED" = "1" ]; then
  printf 'net.ipv6.conf.all.proxy_ndp = 1\n' >> /etc/sysctl.d/90-paledove.conf
fi
sysctl --system >/dev/null 2>&1 || true

if [ "$IPV6_ENABLED" = "1" ]; then
  if [ -n "$V6_ADDR" ]; then
    info "检测到 IPv6：$V6_ADDR（网卡 $V6_IF）/ detected IPv6 $V6_ADDR on $V6_IF"
  else
    warn "未检测到公网 IPv6，请在面板编辑宿主机填写 IPv6 子网 / no public IPv6 detected, set the IPv6 subnet in the panel"
  fi
fi

# 检查/配置 PVE 存储池
if pvesm status --storage "$POOL_NAME" >/dev/null 2>&1; then
  info "复用已有 Proxmox VE 存储 $POOL_NAME / reusing existing PVE storage $POOL_NAME"
else
  info "配置 Proxmox VE 存储 $POOL_NAME（$STORAGE_DRIVER）/ configuring PVE storage"
  case "$STORAGE_DRIVER" in
    dir)
      DIR_PATH="${STORAGE_SOURCE:-/var/lib/paledove/storage/$POOL_NAME}"
      mkdir -p "$DIR_PATH"
      pvesm add dir "$POOL_NAME" --path "$DIR_PATH" --content images,rootdir
      ;;
    btrfs)
      DIR_PATH="${STORAGE_SOURCE:-/var/lib/paledove/storage/$POOL_NAME}"
      mkdir -p "$DIR_PATH"
      pvesm add btrfs "$POOL_NAME" --path "$DIR_PATH" --content images,rootdir
      ;;
    zfspool)
      [ -n "$STORAGE_SOURCE" ] || die "zfspool 存储需要填写已有 ZFS 池名 / zfspool requires an existing ZFS pool name"
      pvesm add zfspool "$POOL_NAME" --pool "$STORAGE_SOURCE" --content images,rootdir
      ;;
    lvm)
      [ -n "$STORAGE_SOURCE" ] || die "lvm 存储需要填写已有卷组名 / lvm requires an existing volume group"
      pvesm add lvm "$POOL_NAME" --vgname "$STORAGE_SOURCE" --content images,rootdir
      ;;
    lvmthin)
      if [[ "$STORAGE_SOURCE" == */* ]]; then
        pvesm add lvmthin "$POOL_NAME" --vgname "${STORAGE_SOURCE%%/*}" --thinpool "${STORAGE_SOURCE#*/}" --content images,rootdir
      elif [ -n "$STORAGE_SOURCE" ]; then
        pvesm add lvmthin "$POOL_NAME" --vgname pve --thinpool "$STORAGE_SOURCE" --content images,rootdir
      else
        die "lvmthin 存储需要填写 卷组/精简池（如 pve/data）/ lvmthin requires vg/thinpool"
      fi
      ;;
  esac
fi

# 确保模板存储支持 vztmpl / iso / snippets / import（云镜像导入与 cloud-init 片段需要）
if pvesm status --storage "$TEMPLATE_STORAGE" >/dev/null 2>&1; then
  info "更新模板存储 $TEMPLATE_STORAGE 的内容类型（支持 LXC 模板、Cloud-Init 片段与云镜像导入）"
  pvesm set "$TEMPLATE_STORAGE" --content iso,vztmpl,backup,snippets,import >/dev/null 2>&1 \
    || pvesm set "$TEMPLATE_STORAGE" --content iso,vztmpl,backup,snippets >/dev/null 2>&1 \
    || warn "未能自动更新 $TEMPLATE_STORAGE 的内容类型，请确认已启用 vztmpl / snippets / import"
fi

# 配置 NAT 网桥（默认 vmbr1）
if [ -n "$NAT_NETWORK" ] && [ -n "$NAT_CIDR" ]; then
  if ip link show dev "$NAT_NETWORK" >/dev/null 2>&1 && ip -4 addr show dev "$NAT_NETWORK" | grep -q 'inet '; then
    info "检测到已有 NAT 网桥 $NAT_NETWORK，保留现有网络配置 / reusing existing bridge $NAT_NETWORK"
  else
    info "配置 NAT 网桥 $NAT_NETWORK（$NAT_CIDR）/ configuring NAT bridge $NAT_NETWORK"
    mkdir -p /etc/network/interfaces.d
    if ! grep -Eq '^[[:space:]]*source[[:space:]]+/etc/network/interfaces\.d/\*' /etc/network/interfaces 2>/dev/null; then
      printf '\nsource /etc/network/interfaces.d/*\n' >> /etc/network/interfaces
    fi
    cat > /etc/network/interfaces.d/paledove-nat <<EOF
# Managed by PaleDove (NAT bridge for LXC / KVM instances)
auto ${NAT_NETWORK}
iface ${NAT_NETWORK} inet static
    address ${NAT_CIDR}
    bridge-ports none
    bridge-stp off
    bridge-fd 0
EOF
    if command -v ifreload >/dev/null 2>&1; then
      ifreload -a || ifup "$NAT_NETWORK" || warn "网桥热加载失败，请检查 /etc/network/interfaces"
    else
      ifup "$NAT_NETWORK" || warn "网桥启动失败，请检查 /etc/network/interfaces"
    fi
  fi
  # 初始化基础出站 NAT（Agent 启动后会按面板端口映射接管并原子刷新 inet paledove_nat 表）
  nft -f - <<EOF || true
table inet paledove_nat
delete table inet paledove_nat
table inet paledove_nat {
  chain prerouting {
    type nat hook prerouting priority dstnat; policy accept;
  }
  chain postrouting {
    type nat hook postrouting priority srcnat; policy accept;
    ip saddr ${NAT_CIDR} oifname != "${NAT_NETWORK}" masquerade
    ip saddr ${NAT_CIDR} ip daddr ${NAT_CIDR} masquerade
  }
}
EOF
fi

info "创建 Proxmox VE API Token / creating Proxmox VE API token"
TOKEN_NAME="paledove-$(openssl rand -hex 4)"
TOKEN_JSON=$(pveum user token add root@pam "$TOKEN_NAME" --privsep 0 --comment "Managed by PaleDove panel" --output-format json) \
  || die "创建 Proxmox VE API Token 失败 / failed to create PVE API token"
PVE_TOKEN_ID=$(jq -er '."full-tokenid" // empty' <<<"$TOKEN_JSON")
PVE_TOKEN_SECRET=$(jq -er '.value // empty' <<<"$TOKEN_JSON")
[ -n "$PVE_TOKEN_ID" ] && [ -n "$PVE_TOKEN_SECRET" ] || die "未能解析 Proxmox VE API Token / failed to parse PVE API token"
mkdir -p /etc/paledove
( umask 077; printf '%s\n' "$PVE_TOKEN_ID" > /etc/paledove/pve-token-id )

SERVER_CERT="/etc/pve/local/pve-ssl.pem"
[ -f "$SERVER_CERT" ] || SERVER_CERT="/etc/pve/nodes/${PVE_NODE}/pve-ssl.pem"
[ -f "$SERVER_CERT" ] || die "未找到 Proxmox VE 服务端证书 ($SERVER_CERT) / PVE SSL certificate not found"
SERVER_FP=$(openssl x509 -in "$SERVER_CERT" -noout -fingerprint -sha256 | cut -d= -f2 | tr -d ':' | tr 'A-F' 'a-f')

if [ -z "$PUBLIC_IP" ]; then
  PUBLIC_IP=$(curl -4 -fsS --max-time 8 https://api.ipify.org 2>/dev/null || curl -4 -fsS --max-time 8 https://ifconfig.me 2>/dev/null || true)
  [ -n "$PUBLIC_IP" ] || PUBLIC_IP=$(ip -4 route get 1.1.1.1 | awk '{for (i = 1; i < NF; i++) if ($i == "src") print $(i + 1)}' | head -n1)
fi
[ -n "$PUBLIC_IP" ] || die "无法探测公网 IPv4 / cannot detect public IPv4"

install_rfw() {
  [ "$INSTALL_FIREWALL" = "1" ] || return 0
  local suffix url iface args='' download
  case "$(uname -m)" in
    x86_64|amd64) suffix=x86_64 ;;
    aarch64|arm64) suffix=aarch64 ;;
    *) warn "RFW 不支持当前架构 $(uname -m)，跳过防火墙安装 / unsupported RFW architecture"; return 0 ;;
  esac
  mkdir -p /root/rfw
  url="https://github.com/0xdabiaoge/incudal-rfw/releases/latest/download/rfw-$suffix-unknown-linux-musl"
  if [ ! -x /root/rfw/rfw ]; then
    info "安装 RFW 防火墙 / installing RFW firewall"
    download=$(mktemp /root/rfw/.rfw.XXXXXX)
    if ! curl -fsSL --connect-timeout 15 --max-time 120 --retry 2 "$url" -o "$download"; then
      rm -f "$download"
      warn "RFW 下载失败，继续完成 Proxmox VE 节点配置 / RFW download failed"
      return 0
    fi
    chmod 755 "$download"
    mv -f "$download" /root/rfw/rfw
  else
    info "检测到已安装 RFW / RFW already installed"
  fi

  [ "$ENABLE_FIREWALL_RULES" = "1" ] || { info "RFW 已安装，保留现有规则与运行状态 / RFW installed, existing configuration preserved"; return 0; }
  iface=$RFW_INTERFACE
  [ -n "$iface" ] || iface=$(ip route get 1.1.1.1 2>/dev/null | awk '{for (i = 1; i < NF; i++) if ($i == "dev") {print $(i + 1); exit}}' || true)
  [[ "$iface" =~ ^[A-Za-z0-9_.:-]{1,15}$ ]] || { warn "无法检测 RFW 网卡，跳过规则启用 / cannot detect RFW interface"; return 0; }
  if [ "${#RFW_FLAGS[@]}" -gt 0 ]; then printf -v args ' %s' "${RFW_FLAGS[@]}"; fi
  cat > /etc/systemd/system/rfw.service <<EOF
[Unit]
Description=RFW Firewall Service (PaleDove)
After=network.target

[Service]
Type=simple
User=root
Environment=RUST_LOG=info
ExecStart=/root/rfw/rfw --iface $iface$args
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable rfw >/dev/null 2>&1 || true
  systemctl restart rfw >/dev/null 2>&1 || warn "RFW 服务启动失败，请检查 journalctl -u rfw / failed to start RFW"
  if systemctl is-active --quiet rfw 2>/dev/null; then
    info "RFW 规则已启用：$RFW_SUMMARY_RULES；$RFW_SUMMARY_GEO；端口日志=$RFW_LOG_PORT_ACCESS；网卡=$iface"
  else
    warn "RFW 未能运行，Proxmox VE 网络规则仍会继续配置 / RFW is not active"
  fi
}

if [ "$ENABLE_FIREWALL_RULES" = "1" ] && command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q "Status: active"; then
  info "配置 UFW Proxmox VE 网络规则 / configuring UFW Proxmox VE rules"
  SSH_PORT=${SSH_CONNECTION:-}
  SSH_PORT=${SSH_PORT##* }
  [[ "$SSH_PORT" =~ ^[0-9]{1,5}$ ]] || SSH_PORT=22
  ufw allow "${SSH_PORT}/tcp" >/dev/null 2>&1 || true
  ufw allow "${API_PORT}/tcp" >/dev/null
  ufw allow "${PORT_RANGE}/tcp" >/dev/null
  ufw allow "${PORT_RANGE}/udp" >/dev/null
  ufw allow in on "$NAT_NETWORK" >/dev/null
  ufw route allow in on "$NAT_NETWORK" >/dev/null
  ufw route allow out on "$NAT_NETWORK" >/dev/null
fi
install_rfw

@@PALEDOVE_AGENT_INSTALL@@PVE_VERSION=$(pveversion 2>/dev/null | awk -F/ '/pve-manager/ {print $2}')
AGENT_INSTALLED=false
FIREWALL_INSTALLED=false
FIREWALL_ACTIVE=false
if [ -x /usr/local/bin/paledove-agent ] && [ -f /etc/paledove/agent.env ]; then AGENT_INSTALLED=true; fi
if [ -x /root/rfw/rfw ]; then FIREWALL_INSTALLED=true; fi
if [ "$FIREWALL_INSTALLED" = true ] && systemctl is-active --quiet rfw; then FIREWALL_ACTIVE=true; fi
info "回调面板完成注册 / registering with the panel"
PAYLOAD=$(jq -n \
  --arg token "$TOKEN" \
  --arg fingerprint "$SERVER_FP" \
  --arg publicIp "$PUBLIC_IP" \
  --arg pveNode "$PVE_NODE" \
  --arg pveTokenId "$PVE_TOKEN_ID" \
  --arg pveTokenSecret "$PVE_TOKEN_SECRET" \
  --arg hostname "$(hostname)" \
  --arg version "$PVE_VERSION" \
  --arg ipv6Address "$V6_ADDR" \
  --arg ipv6Interface "$V6_IF" \
  --arg storagePool "$POOL_NAME" \
  --arg templateStorage "$TEMPLATE_STORAGE" \
  --arg storageDriver "$STORAGE_DRIVER" \
  --arg storageSource "$STORAGE_SOURCE" \
  --arg storageSize "$STORAGE_SIZE" \
  --argjson installAgent "$AGENT_INSTALLED" \
  --argjson installFirewall "$FIREWALL_INSTALLED" \
  --argjson enableFirewallRules "$FIREWALL_ACTIVE" \
  --argjson port "$API_PORT" \
  '{token: $token, fingerprint: $fingerprint, publicIp: $publicIp, port: $port, pveNode: $pveNode, pveTokenId: $pveTokenId, pveTokenSecret: $pveTokenSecret, hostname: $hostname, version: $version, ipv6Address: $ipv6Address, ipv6Interface: $ipv6Interface,
    storagePool: $storagePool, templateStorage: $templateStorage, storageDriver: $storageDriver, storageSource: $storageSource, storageSize: $storageSize,
    installAgent: $installAgent, installFirewall: $installFirewall, enableFirewallRules: $enableFirewallRules}')
info "Proxmox VE 节点：$PVE_NODE | 服务端证书指纹 / server fingerprint: $SERVER_FP"
if RESPONSE=$(curl -fsS --max-time 60 -X POST "$PANEL_URL/api/agent/nodes/register" -H 'content-type: application/json' -H "x-locale: $LOCALE" --data "$PAYLOAD"); then
  echo "$RESPONSE" | jq -r '.message // .'
else
  warn "无法回调面板（$PANEL_URL），请回到面板填写 API Token（$PVE_TOKEN_ID）并点击「验证并连接」/ could not reach the panel"
fi
info "安装完成，请确认面板可以访问本机 TCP $API_PORT 端口 / done, make sure the panel can reach TCP $API_PORT"
info '节点管理快捷命令：sudo paledove（兼容 paledove-node，不需要面板令牌）'

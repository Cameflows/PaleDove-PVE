# Uninstall helpers are also embedded in the local, token-free maintenance command.
confirm_node_removal() {
  local title=$1 details=$2 phrase=${3:-}
  [ "$NONINTERACTIVE" != 1 ] || die '卸载必须在交互终端确认，--yes 不适用于删除操作'
  ui_menu "$title"$'\n\n'"$details" no yes '确认卸载' no '取消并退出'
  if [ "$UI_VALUE" != yes ]; then info '已取消卸载'; exit 0; fi
  if [ -n "$phrase" ]; then
    ui_input "数据将永久删除。请输入大写 $phrase 再次确认" ''
    if [ "$UI_VALUE" != "$phrase" ]; then info '确认文字不匹配，已取消卸载'; exit 0; fi
  fi
}

stop_node_services() {
  systemctl stop "$@" >/dev/null 2>&1 || true
  systemctl disable "$@" >/dev/null 2>&1 || true
  if systemctl is-active --quiet "$@"; then die "服务仍在运行，停止清理：$*"; fi
}

remove_host_agent() {
  info '停止并卸载宿主机 Agent'
  stop_node_services paledove-agent.service
  rm -f -- /etc/systemd/system/paledove-agent.service /usr/local/bin/paledove-agent /usr/local/bin/paledove-agent.new /etc/paledove/agent.env
  rm -rf --one-file-system -- /var/lib/paledove/guest-known-hosts
  rmdir /var/lib/paledove 2>/dev/null || true
  systemctl daemon-reload
  info 'Agent 已卸载，Proxmox VE 实例继续保留'
}

remove_rfw() {
  info '停止并卸载 RFW 防火墙'
  stop_node_services rfw.service
  rm -f -- /etc/systemd/system/rfw.service /usr/lib/systemd/system/rfw.service /lib/systemd/system/rfw.service
  rm -rf --one-file-system -- /root/rfw
  systemctl daemon-reload
  info 'RFW 已卸载，保留 UFW 的现有配置'
}

remove_pve_managed_guests() {
  local conf vmid
  if [ -d /etc/pve/local/lxc ] && command -v pct >/dev/null 2>&1; then
    for conf in /etc/pve/local/lxc/*.conf; do
      [ -f "$conf" ] || continue
      if grep -qiE '^[#[:space:]]*paledove-id:[[:space:]]*[0-9]+' "$conf"; then
        vmid=$(basename "$conf" .conf)
        info "停止并删除受管 LXC 容器 $vmid"
        pct stop "$vmid" --skiplock 1 >/dev/null 2>&1 || true
        pct destroy "$vmid" --purge --force || die "LXC 容器 $vmid 删除失败，停止卸载"
      fi
    done
  fi
  if [ -d /etc/pve/local/qemu-server ] && command -v qm >/dev/null 2>&1; then
    for conf in /etc/pve/local/qemu-server/*.conf; do
      [ -f "$conf" ] || continue
      if grep -qiE '^[#[:space:]]*paledove-id:[[:space:]]*[0-9]+' "$conf"; then
        vmid=$(basename "$conf" .conf)
        info "停止并删除受管 KVM 虚拟机 $vmid"
        qm stop "$vmid" --skiplock 1 >/dev/null 2>&1 || true
        qm destroy "$vmid" --purge --destroy-unreferenced-disks || die "KVM 虚拟机 $vmid 删除失败，停止卸载"
      fi
    done
  fi
}

revoke_pve_token() {
  [ -f /etc/paledove/pve-token-id ] || return 0
  local full user token
  full=$(tr -d '[:space:]' < /etc/paledove/pve-token-id || true)
  if [[ "$full" == *"!"* ]] && command -v pveum >/dev/null 2>&1; then
    user=${full%%!*}
    token=${full#*!}
    info "撤销 Proxmox VE API Token：$full"
    pveum user token remove "$user" "$token" >/dev/null 2>&1 || true
  fi
  rm -f -- /etc/paledove/pve-token-id
}

remove_pve_node() {
  info '1 / 4 · 停止 Agent，清理 nftables NAT 与流量计费规则'
  remove_host_agent
  if command -v nft >/dev/null 2>&1; then
    nft delete table inet paledove_nat 2>/dev/null || true
    nft delete table netdev paledove_traffic 2>/dev/null || true
  fi
  info '2 / 4 · 删除本机带有 PaleDove 标记的受管 LXC / KVM 实例'
  remove_pve_managed_guests
  info '3 / 4 · 撤销面板 API Token 并清理网络与内核配置'
  revoke_pve_token
  rm -f -- /etc/sysctl.d/90-paledove.conf
  if [ -f /etc/network/interfaces.d/paledove-nat ]; then
    rm -f -- /etc/network/interfaces.d/paledove-nat
    command -v ifreload >/dev/null 2>&1 && ifreload -a >/dev/null 2>&1 || true
  fi
  rmdir /etc/paledove 2>/dev/null || true
  info '4 / 4 · 清理 RFW 防火墙'
  remove_rfw
  systemctl daemon-reload
  info 'PaleDove 节点接入与托管实例已清理。Proxmox VE 系统、非受管虚拟机/容器、Caddy、UFW 规则与存储池均保留。'
}

dispatch_node_action() {
  case "$NODE_ACTION" in
    install) return 0 ;;
    uninstall-rfw)
      confirm_node_removal '卸载 RFW 防火墙' '删除 RFW 服务、程序及其目录；Proxmox VE 实例和 Agent 保留。'
      remove_rfw ;;
    uninstall-agent)
      confirm_node_removal '卸载宿主机 Agent' '删除 Agent 服务、程序、密钥配置及 SSH 主机指纹缓存；Proxmox VE 实例保留。'
      remove_host_agent ;;
    uninstall)
      confirm_node_removal '卸载 PaleDove 节点接入与托管实例' $'永久删除本机带有 PaleDove 标记的 LXC 容器与 KVM 虚拟机，撤销面板 API Token，清理 NAT 转发规则、Agent 与 RFW。\nProxmox VE 系统本身及非 PaleDove 创建的虚拟机 / 容器不会被删除。\n请先在面板停用该节点并完成数据备份。' YES
      remove_pve_node ;;
    cancel) info '已退出，未执行安装或卸载' ;;
    *) die '无效的宿主机操作' ;;
  esac
  exit 0
}

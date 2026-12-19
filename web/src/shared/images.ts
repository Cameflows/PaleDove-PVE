/**
 * Proxmox VE 常用系统镜像预设：
 *  - alias：LXC 容器模板名（匹配 PVE 官方 aplinfo / 本地 vztmpl，或填写完整卷标识如 local:vztmpl/...）
 *  - vmSource：KVM 虚拟机镜像源（官方云镜像 .qcow2/.img 下载地址，也可在后台改为本地 PVE 虚拟机模板 VMID 如 9000）
 * 初始化数据（seed）与管理后台“添加常用镜像”共用这份列表。
 * arm64：aarch64 上的支持情况；不写时与 x86_64 相同，ct 表示仅容器镜像，false 表示暂不提供 arm64 预设。
 */
export interface ImagePreset {
  name: string;
  family: string;
  alias: string;
  vmSource?: string;
  vmSourceArm64?: string;
  forVm: boolean;
  arm64?: 'ct' | false;
}

export const IMAGE_PRESETS: ImagePreset[] = [
  {
    name: 'Alpine 3.21',
    family: 'alpine',
    alias: 'alpine-3.21-default',
    vmSource: 'https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/cloud/nocloud_alpine-3.21.3-x86_64-bios-cloudinit-r0.qcow2',
    vmSourceArm64: 'https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/cloud/nocloud_alpine-3.21.3-aarch64-uefi-cloudinit-r0.qcow2',
    forVm: true,
  },
  {
    name: 'Alpine 3.22',
    family: 'alpine',
    alias: 'alpine-3.22-default',
    vmSource: 'https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/cloud/nocloud_alpine-3.22.0-x86_64-bios-cloudinit-r0.qcow2',
    vmSourceArm64: 'https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/cloud/nocloud_alpine-3.22.0-aarch64-uefi-cloudinit-r0.qcow2',
    forVm: true,
  },
  {
    name: 'Debian 12',
    family: 'debian',
    alias: 'debian-12-standard',
    vmSource: 'https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-genericcloud-amd64.qcow2',
    vmSourceArm64: 'https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-genericcloud-arm64.qcow2',
    forVm: true,
  },
  {
    name: 'Debian 13',
    family: 'debian',
    alias: 'debian-13-standard',
    vmSource: 'https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2',
    vmSourceArm64: 'https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.qcow2',
    forVm: true,
  },
  {
    name: 'Devuan 5',
    family: 'devuan',
    alias: 'devuan-5.0-standard',
    forVm: false,
  },
  {
    name: 'Arch Linux',
    family: 'archlinux',
    alias: 'archlinux-base',
    vmSource: 'https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2',
    forVm: true,
    arm64: false,
  },
  {
    name: 'Ubuntu 22.04 LTS',
    family: 'ubuntu',
    alias: 'ubuntu-22.04-standard',
    vmSource: 'https://cloud-images.ubuntu.com/jammy/current/jammy-server-cloudimg-amd64.img',
    vmSourceArm64: 'https://cloud-images.ubuntu.com/jammy/current/jammy-server-cloudimg-arm64.img',
    forVm: true,
  },
  {
    name: 'Ubuntu 24.04 LTS',
    family: 'ubuntu',
    alias: 'ubuntu-24.04-standard',
    vmSource: 'https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img',
    vmSourceArm64: 'https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-arm64.img',
    forVm: true,
  },
  {
    name: 'Rocky Linux 8',
    family: 'rocky',
    alias: 'rockylinux-8-default',
    vmSource: 'https://dl.rockylinux.org/pub/rocky/8/images/x86_64/Rocky-8-GenericCloud-Base.latest.x86_64.qcow2',
    vmSourceArm64: 'https://dl.rockylinux.org/pub/rocky/8/images/aarch64/Rocky-8-GenericCloud-Base.latest.aarch64.qcow2',
    forVm: true,
  },
  {
    name: 'Rocky Linux 9',
    family: 'rocky',
    alias: 'rockylinux-9-default',
    vmSource: 'https://dl.rockylinux.org/pub/rocky/9/images/x86_64/Rocky-9-GenericCloud-Base.latest.x86_64.qcow2',
    vmSourceArm64: 'https://dl.rockylinux.org/pub/rocky/9/images/aarch64/Rocky-9-GenericCloud-Base.latest.aarch64.qcow2',
    forVm: true,
  },
  {
    name: 'AlmaLinux 8',
    family: 'almalinux',
    alias: 'almalinux-8-default',
    vmSource: 'https://repo.almalinux.org/almalinux/8/cloud/x86_64/images/AlmaLinux-8-GenericCloud-latest.x86_64.qcow2',
    vmSourceArm64: 'https://repo.almalinux.org/almalinux/8/cloud/aarch64/images/AlmaLinux-8-GenericCloud-latest.aarch64.qcow2',
    forVm: true,
  },
  {
    name: 'AlmaLinux 9',
    family: 'almalinux',
    alias: 'almalinux-9-default',
    vmSource: 'https://repo.almalinux.org/almalinux/9/cloud/x86_64/images/AlmaLinux-9-GenericCloud-latest.x86_64.qcow2',
    vmSourceArm64: 'https://repo.almalinux.org/almalinux/9/cloud/aarch64/images/AlmaLinux-9-GenericCloud-latest.aarch64.qcow2',
    forVm: true,
  },
  {
    name: 'CentOS Stream 9',
    family: 'centos',
    alias: 'centos-9-stream-default',
    vmSource: 'https://cloud.centos.org/centos/9-stream/x86_64/images/CentOS-Stream-GenericCloud-9-latest.x86_64.qcow2',
    vmSourceArm64: 'https://cloud.centos.org/centos/9-stream/aarch64/images/CentOS-Stream-GenericCloud-9-latest.aarch64.qcow2',
    forVm: true,
  },
  {
    name: 'Fedora 41',
    family: 'fedora',
    alias: 'fedora-41-default',
    vmSource: 'https://download.fedoraproject.org/pub/fedora/linux/releases/41/Cloud/x86_64/images/Fedora-Cloud-Base-Generic-41-1.4.x86_64.qcow2',
    vmSourceArm64: 'https://download.fedoraproject.org/pub/fedora/linux/releases/41/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-41-1.4.aarch64.qcow2',
    forVm: true,
  },
  {
    name: 'openSUSE 15.6',
    family: 'opensuse',
    alias: 'opensuse-15.6-default',
    vmSource: 'https://download.opensuse.org/distribution/leap/15.6/appliances/openSUSE-Leap-15.6-Minimal-VM.x86_64-Cloud.qcow2',
    vmSourceArm64: 'https://download.opensuse.org/distribution/leap/15.6/appliances/openSUSE-Leap-15.6-Minimal-VM.aarch64-Cloud.qcow2',
    forVm: true,
  },
];

/** 某个架构可用的常用镜像 */
export function presetsFor(arch: string): ImagePreset[] {
  if (arch !== 'aarch64') return IMAGE_PRESETS;
  return IMAGE_PRESETS.filter((p) => p.arm64 !== false).map((p) => ({
    ...p,
    vmSource: p.arm64 === 'ct' ? undefined : (p.vmSourceArm64 ?? p.vmSource),
    forVm: p.arm64 === 'ct' ? false : p.forVm,
  }));
}

/** 常用镜像的排序值（与列表顺序一致，间隔 10 方便在中间插入自定义镜像）；不是常用镜像时返回 null */
export function presetSortOrder(alias: string): number | null {
  const i = IMAGE_PRESETS.findIndex((p) => p.alias === alias);
  return i < 0 ? null : (i + 1) * 10;
}

/** 滚动更新或测试中的版本：不作为默认选择 */
export const isRollingImage = (name: string) => /\b(edge|testing|tumbleweed|rawhide|sid|unstable)\b/i.test(name);

/** 一组镜像（同一发行版或全部）里默认选中的：最新的稳定版本；全是滚动版时取最后一个 */
export function preferredImage<T extends { name: string }>(list: T[]): T | undefined {
  return [...list].reverse().find((i) => !isRollingImage(i.name)) ?? list[list.length - 1];
}

/** 宿主机保存的镜像列表（JSON）→ ID 数组；null / 无效值表示使用面板全部默认镜像 */
export function nodeImageIds(v: unknown): number[] | null {
  return Array.isArray(v) ? v.filter((x): x is number => Number.isInteger(x) && x > 0) : null;
}

/** Proxmox VE / 宿主机报告的架构名统一成镜像架构；无法识别的架构原样保留（不会匹配任何镜像） */
export function normalizeArch(v: string | null | undefined): string | null {
  const arch = v?.trim();
  if (!arch) return null;
  if (arch.toLowerCase() === 'x86_64' || arch.toLowerCase() === 'amd64') return 'x86_64';
  if (arch.toLowerCase() === 'aarch64' || arch.toLowerCase() === 'arm64') return 'aarch64';
  return arch;
}

/** 宿主机是否提供某个镜像：在宿主机勾选的镜像中（未勾选为全部镜像），且架构一致（宿主机架构尚未读取时不限制） */
export const nodeAllowsImage = (node: { imageIds?: unknown; arch?: string | null }, image: { id: number; arch: string }) => {
  const ids = nodeImageIds(node.imageIds);
  return (ids === null || ids.includes(image.id)) && (!node.arch || node.arch === image.arch);
};

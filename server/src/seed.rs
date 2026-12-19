use chrono::Utc;
use rust_decimal::Decimal;
use serde_json::json;

use crate::config::AppConfig;
use crate::crypto::hash_password;
use crate::db::Db;
use crate::db_params;
use crate::services::admin_init::initialize_admin;

pub struct ImagePreset {
    pub name: &'static str,
    pub family: &'static str,
    pub alias: &'static str,
    pub vm_source: Option<&'static str>,
    pub for_vm: bool,
}

pub const IMAGE_PRESETS: &[ImagePreset] = &[
    ImagePreset {
        name: "Alpine 3.21",
        family: "alpine",
        alias: "alpine-3.21-default",
        vm_source: Some("https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/cloud/nocloud_alpine-3.21.3-x86_64-bios-cloudinit-r0.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "Alpine 3.22",
        family: "alpine",
        alias: "alpine-3.22-default",
        vm_source: Some("https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/cloud/nocloud_alpine-3.22.0-x86_64-bios-cloudinit-r0.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "Debian 12",
        family: "debian",
        alias: "debian-12-standard",
        vm_source: Some("https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-genericcloud-amd64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "Debian 13",
        family: "debian",
        alias: "debian-13-standard",
        vm_source: Some("https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "Devuan 5",
        family: "devuan",
        alias: "devuan-5.0-standard",
        vm_source: None,
        for_vm: false,
    },
    ImagePreset {
        name: "Arch Linux",
        family: "archlinux",
        alias: "archlinux-base",
        vm_source: Some("https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "Ubuntu 22.04 LTS",
        family: "ubuntu",
        alias: "ubuntu-22.04-standard",
        vm_source: Some("https://cloud-images.ubuntu.com/jammy/current/jammy-server-cloudimg-amd64.img"),
        for_vm: true,
    },
    ImagePreset {
        name: "Ubuntu 24.04 LTS",
        family: "ubuntu",
        alias: "ubuntu-24.04-standard",
        vm_source: Some("https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img"),
        for_vm: true,
    },
    ImagePreset {
        name: "Rocky Linux 8",
        family: "rocky",
        alias: "rockylinux-8-default",
        vm_source: Some("https://dl.rockylinux.org/pub/rocky/8/images/x86_64/Rocky-8-GenericCloud-Base.latest.x86_64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "Rocky Linux 9",
        family: "rocky",
        alias: "rockylinux-9-default",
        vm_source: Some("https://dl.rockylinux.org/pub/rocky/9/images/x86_64/Rocky-9-GenericCloud-Base.latest.x86_64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "AlmaLinux 8",
        family: "almalinux",
        alias: "almalinux-8-default",
        vm_source: Some("https://repo.almalinux.org/almalinux/8/cloud/x86_64/images/AlmaLinux-8-GenericCloud-latest.x86_64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "AlmaLinux 9",
        family: "almalinux",
        alias: "almalinux-9-default",
        vm_source: Some("https://repo.almalinux.org/almalinux/9/cloud/x86_64/images/AlmaLinux-9-GenericCloud-latest.x86_64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "CentOS Stream 9",
        family: "centos",
        alias: "centos-9-stream-default",
        vm_source: Some("https://cloud.centos.org/centos/9-stream/x86_64/images/CentOS-Stream-GenericCloud-9-latest.x86_64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "Fedora 41",
        family: "fedora",
        alias: "fedora-41-default",
        vm_source: Some("https://download.fedoraproject.org/pub/fedora/linux/releases/41/Cloud/x86_64/images/Fedora-Cloud-Base-Generic-41-1.4.x86_64.qcow2"),
        for_vm: true,
    },
    ImagePreset {
        name: "openSUSE 15.6",
        family: "opensuse",
        alias: "opensuse-15.6-default",
        vm_source: Some("https://download.opensuse.org/distribution/leap/15.6/appliances/openSUSE-Leap-15.6-Minimal-VM.x86_64-Cloud.qcow2"),
        for_vm: true,
    },
];

pub async fn run_seed(db: &Db, cfg: &AppConfig) -> anyhow::Result<()> {
    let admin = initialize_admin(db, cfg).await?;
    if admin.created {
        println!("✔ 已创建管理员 {} / {}", admin.username, admin.email);
    } else {
        println!("• 数据库中已有管理员，跳过初始化");
    }

    let now = Utc::now();
    let img_count = db
        .query_one(r#"SELECT COUNT(*) AS "cnt" FROM "Image""#, db_params![])
        .await?
        .i64("cnt");
    if img_count == 0 {
        for (i, img) in IMAGE_PRESETS.iter().enumerate() {
            let sort_order = ((i + 1) * 10) as i32;
            db.execute(
                r#"INSERT INTO "Image"
                   ("name", "family", "alias", "vmSource", "server", "protocol", "forContainer", "forVm", "sortOrder", "createdAt", "updatedAt")
                   VALUES ($1, $2, $3, $4, 'https://images.proxmox.com', 'pve-auto', true, $5, $6, $7, $8)"#,
                db_params![
                    img.name,
                    img.family,
                    img.alias,
                    img.vm_source,
                    img.for_vm,
                    sort_order,
                    now,
                    now
                ],
            )
            .await?;
        }
        println!("✔ 已创建 {} 个系统镜像", IMAGE_PRESETS.len());
    }

    let node_count = db
        .query_one(r#"SELECT COUNT(*) AS "cnt" FROM "Node""#, db_params![])
        .await?
        .i64("cnt");
    if cfg.seed_demo && node_count == 0 {
        let hk_id = db
            .query_one(
                r#"INSERT INTO "Node"
                   ("name", "region", "country", "description", "networkMode", "endpoint", "pveNode",
                    "apiPort", "storagePool", "templateStorage", "natNetwork", "publicIp",
                    "portRangeStart", "portRangeEnd", "status", "createdAt", "updatedAt")
                   VALUES ('HK-Demo-01', '香港', 'HK', 'Hong Kong DC1', 'NAT', 'mock://hk1', 'pve',
                           8006, 'local-lvm', 'local', 'vmbr1', '203.0.113.10',
                           20000, 29999, 'ONLINE', $1, $2)
                   RETURNING "id""#,
                db_params![now, now],
            )
            .await?
            .i32("id");

        let jp_id = db
            .query_one(
                r#"INSERT INTO "Node"
                   ("name", "region", "country", "description", "networkMode", "endpoint", "pveNode",
                    "apiPort", "storagePool", "templateStorage", "natNetwork", "publicIp",
                    "portRangeStart", "portRangeEnd", "status", "createdAt", "updatedAt")
                   VALUES ('JP-Demo-01', '日本东京', 'JP', 'Tokyo DC2', 'IPV4', 'mock://jp1', 'pve',
                           8006, 'local-lvm', 'local', 'vmbr1', '198.51.100.20',
                           30000, 39999, 'ONLINE', $1, $2)
                   RETURNING "id""#,
                db_params![now, now],
            )
            .await?
            .i32("id");

        for i in 0..6 {
            let addr = format!("203.0.113.{}", 100 + i);
            db.execute(
                r#"INSERT INTO "IpAddress" ("nodeId", "address", "createdAt") VALUES ($1, $2, $3)"#,
                db_params![hk_id, addr, now],
            )
            .await?;
        }
        for i in 0..4 {
            let addr = format!("198.51.100.{}", 50 + i);
            db.execute(
                r#"INSERT INTO "IpAddress" ("nodeId", "address", "createdAt") VALUES ($1, $2, $3)"#,
                db_params![jp_id, addr, now],
            )
            .await?;
        }

        let lxc_id = db
            .query_one(
                r#"INSERT INTO "Product" ("name", "type", "description", "tags", "sortOrder", "createdAt", "updatedAt")
                   VALUES ('LXC 容器', 'LXC_NAT', '轻量容器，开通快、价格低，适合建站、代理与小工具', $1, 1, $2, $3)
                   RETURNING "id""#,
                db_params![json!(["NAT", "秒级开通"]), now, now],
            )
            .await?
            .i32("id");
        let kvm_id = db
            .query_one(
                r#"INSERT INTO "Product" ("name", "type", "description", "tags", "sortOrder", "createdAt", "updatedAt")
                   VALUES ('KVM 虚拟机', 'KVM_NAT', '独立内核，可运行 Docker / WireGuard', $1, 2, $2, $3)
                   RETURNING "id""#,
                db_params![json!(["独立内核"]), now, now],
            )
            .await?
            .i32("id");
        let ipv4_id = db
            .query_one(
                r#"INSERT INTO "Product" ("name", "type", "description", "tags", "sortOrder", "createdAt", "updatedAt")
                   VALUES ('KVM 独立 IPv4', 'KVM_IPV4', '独立公网 IPv4，无需端口映射', $1, 3, $2, $3)
                   RETURNING "id""#,
                db_params![json!(["独立 IPv4"]), now, now],
            )
            .await?
            .i32("id");

        for (nid, pid) in [(hk_id, lxc_id), (hk_id, kvm_id), (jp_id, ipv4_id)] {
            db.execute(
                r#"INSERT INTO "_NodeToProduct" ("A", "B") VALUES ($1, $2)"#,
                db_params![nid, pid],
            )
            .await?;
        }

        let d = |s: &str| s.parse::<Decimal>().unwrap_or(Decimal::ZERO);
        db.execute(
            r#"INSERT INTO "Plan"
               ("productId", "name", "type", "cpu", "cpuAllowance", "memory", "disk",
                "bandwidthIn", "bandwidthOut", "traffic", "trafficMode", "portLimit", "siteLimit", "snapshotLimit",
                "priceMonthly", "priceQuarterly", "priceAnnual", "description", "sortOrder", "createdAt", "updatedAt")
               VALUES ($1, 'LXC NAT 入门', 'LXC_NAT', 1, 50, 512, 5,
                       100, 50, 200, 'OUT', 10, 2, 1,
                       $2, $3, $4, '适合建站、代理、小工具', 1, $5, $6)"#,
            db_params![lxc_id, d("5"), d("14"), d("50"), now, now],
        )
        .await?;

        db.execute(
            r#"INSERT INTO "Plan"
               ("productId", "name", "type", "cpu", "memory", "disk",
                "bandwidthIn", "bandwidthOut", "traffic", "trafficMode", "portLimit", "siteLimit", "snapshotLimit",
                "priceMonthly", "priceQuarterly", "priceSemiannual", "priceAnnual", "sortOrder", "createdAt", "updatedAt")
               VALUES ($1, 'LXC NAT 标准', 'LXC_NAT', 2, 1024, 10,
                       200, 100, 500, 'OUT', 20, 5, 2,
                       $2, $3, $4, $5, 2, $6, $7)"#,
            db_params![lxc_id, d("9.9"), d("28"), d("54"), d("99"), now, now],
        )
        .await?;

        db.execute(
            r#"INSERT INTO "Plan"
               ("productId", "name", "type", "cpu", "memory", "disk",
                "bandwidthIn", "bandwidthOut", "traffic", "trafficMode", "overLimitAction", "throttleRate",
                "portLimit", "siteLimit", "snapshotLimit",
                "priceMonthly", "priceQuarterly", "priceAnnual", "description", "sortOrder", "createdAt", "updatedAt")
               VALUES ($1, 'KVM NAT 标准', 'KVM_NAT', 2, 2048, 20,
                       300, 100, 800, 'BOTH', 'THROTTLE', 2,
                       20, 5, 2,
                       $2, $3, $4, '独立内核，可运行 Docker / WireGuard', 3, $5, $6)"#,
            db_params![kvm_id, d("19"), d("54"), d("199"), now, now],
        )
        .await?;

        db.execute(
            r#"INSERT INTO "Plan"
               ("productId", "name", "type", "cpu", "memory", "disk",
                "bandwidthIn", "bandwidthOut", "traffic", "trafficMode", "overLimitAction",
                "portLimit", "siteLimit", "snapshotLimit",
                "priceMonthly", "priceQuarterly", "priceSemiannual", "priceAnnual", "stock", "sortOrder", "createdAt", "updatedAt")
               VALUES ($1, 'KVM 独立 IPv4', 'KVM_IPV4', 2, 4096, 40,
                       1000, 200, 2000, 'MAX', 'STOP',
                       0, 0, 3,
                       $2, $3, $4, $5, 10, 4, $6, $7)"#,
            db_params![ipv4_id, d("49"), d("139"), d("269"), d("499"), now, now],
        )
        .await?;

        let demo_hash = hash_password("demo123456")?;
        let demo_id = db
            .query_one(
                r#"INSERT INTO "User" ("email", "username", "passwordHash", "balance", "createdAt", "updatedAt")
                   VALUES ('demo@example.com', 'demo', $1, $2, $3, $4)
                   RETURNING "id""#,
                db_params![demo_hash, d("200"), now, now],
            )
            .await?
            .i32("id");

        db.execute(
            r#"INSERT INTO "BalanceLog" ("userId", "type", "amount", "balanceAfter", "description", "createdAt")
               VALUES ($1, 'ADJUST', $2, $3, '演示账户初始余额', $4)"#,
            db_params![demo_id, d("200"), d("200"), now],
        )
        .await?;

        db.execute(
            r#"INSERT INTO "Announcement" ("title", "content", "pinned", "published", "level", "createdAt", "updatedAt")
               VALUES ('欢迎使用 PaleDove', $1, true, true, 'INFO', $2, $3)"#,
            db_params![
                "这是一个演示环境，节点为模拟节点（mock://），实例数据与资源占用均为模拟值。\n演示账户：demo / demo123456",
                now,
                now
            ],
        )
        .await?;

        println!("✔ 已创建演示节点、套餐与用户 demo / demo123456");
    }

    Ok(())
}

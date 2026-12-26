-- CreateTable
CREATE TABLE IF NOT EXISTS "User" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "username" TEXT NOT NULL,
    "passwordHash" TEXT NOT NULL,
    "emailVerifiedAt" DATETIME,
    "announceEmail" BOOLEAN NOT NULL DEFAULT true,
    "balanceAlert" BOOLEAN NOT NULL DEFAULT true,
    "alertEmail" BOOLEAN NOT NULL DEFAULT true,
    "name" TEXT,
    "avatarStyle" TEXT NOT NULL DEFAULT 'bigSmile',
    "avatarVariant" INTEGER NOT NULL DEFAULT 0,
    "role" TEXT NOT NULL DEFAULT 'USER',
    "status" TEXT NOT NULL DEFAULT 'ACTIVE',
    "balance" DECIMAL NOT NULL DEFAULT 0,
    "remark" TEXT,
    "lastLoginAt" DATETIME,
    "lastLoginIp" TEXT,
    "locale" TEXT,
    "country" TEXT,
    "theme" TEXT,
    "totpSecretEnc" TEXT,
    "totpEnabledAt" DATETIME,
    "totpLastStep" INTEGER,
    "recoveryCodes" TEXT NOT NULL DEFAULT '[]',
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    "affCode" TEXT,
    "referrerId" INTEGER,
    "affBalance" DECIMAL NOT NULL DEFAULT 0,
    "affCredit" DECIMAL NOT NULL DEFAULT 0,
    CONSTRAINT "User_referrerId_fkey" FOREIGN KEY ("referrerId") REFERENCES "User" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "EmailVerificationToken" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "tokenHash" TEXT NOT NULL,
    "expiresAt" DATETIME NOT NULL,
    "usedAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "EmailVerificationToken_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "PasswordResetToken" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "tokenHash" TEXT NOT NULL,
    "expiresAt" DATETIME NOT NULL,
    "usedAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "PasswordResetToken_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Ticket" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "subject" TEXT NOT NULL,
    "category" TEXT NOT NULL DEFAULT 'other',
    "priority" TEXT NOT NULL DEFAULT 'NORMAL',
    "status" TEXT NOT NULL DEFAULT 'OPEN',
    "resourceRef" INTEGER,
    "resourceName" TEXT,
    "lastReplyAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "closedAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "Ticket_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "TicketMessage" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "ticketId" INTEGER NOT NULL,
    "authorId" INTEGER NOT NULL,
    "content" TEXT NOT NULL,
    "isAdmin" BOOLEAN NOT NULL DEFAULT false,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "TicketMessage_ticketId_fkey" FOREIGN KEY ("ticketId") REFERENCES "Ticket" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "TicketMessage_authorId_fkey" FOREIGN KEY ("authorId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "TicketAttachment" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "ticketId" INTEGER NOT NULL,
    "messageId" INTEGER NOT NULL,
    "fileName" TEXT NOT NULL,
    "mimeType" TEXT NOT NULL,
    "size" INTEGER NOT NULL,
    "storageKey" TEXT NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "TicketAttachment_ticketId_fkey" FOREIGN KEY ("ticketId") REFERENCES "Ticket" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "TicketAttachment_messageId_fkey" FOREIGN KEY ("messageId") REFERENCES "TicketMessage" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Node" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "name" TEXT NOT NULL,
    "region" TEXT NOT NULL,
    "country" TEXT NOT NULL DEFAULT '',
    "description" TEXT NOT NULL DEFAULT '',
    "announcement" TEXT NOT NULL DEFAULT '',
    "egressEnabled" BOOLEAN NOT NULL DEFAULT false,
    "networkMode" TEXT NOT NULL DEFAULT 'NAT',
    "endpoint" TEXT NOT NULL DEFAULT '',
    "serverFingerprint" TEXT,
    "pveNode" TEXT NOT NULL DEFAULT 'pve',
    "ksmMode" TEXT NOT NULL DEFAULT 'host',
    "trafficSource" TEXT NOT NULL DEFAULT 'agent',
    "pveTokenId" TEXT NOT NULL DEFAULT '',
    "pveTokenSecretEnc" TEXT,
    "storagePool" TEXT NOT NULL DEFAULT 'local-lvm',
    "templateStorage" TEXT NOT NULL DEFAULT 'local',
    "storageMeta" JSONB,
    "publicIp" TEXT NOT NULL DEFAULT '',
    "publicIpv6" TEXT NOT NULL DEFAULT '',
    "natNetwork" TEXT NOT NULL DEFAULT 'vmbr1',
    "natCidr" TEXT,
    "natListenAddress" TEXT NOT NULL DEFAULT '',
    "natListenAddressV6" TEXT NOT NULL DEFAULT '',
    "ipv6Subnet" TEXT NOT NULL DEFAULT '',
    "ipv6Parent" TEXT NOT NULL DEFAULT '',
    "ipv6PrefixLength" INTEGER NOT NULL DEFAULT 128,
    "portRangeStart" INTEGER NOT NULL DEFAULT 20000,
    "portRangeEnd" INTEGER NOT NULL DEFAULT 60000,
    "publicNicMode" TEXT NOT NULL DEFAULT 'ROUTED',
    "publicNicParent" TEXT,
    "dnsServers" TEXT NOT NULL DEFAULT '1.1.1.1,8.8.8.8',
    "apiPort" INTEGER NOT NULL DEFAULT 8006,
    "storageDriver" TEXT NOT NULL DEFAULT 'lvmthin',
    "storageSource" TEXT,
    "storageSize" TEXT NOT NULL DEFAULT '100GiB',
    "natCidrInstall" TEXT NOT NULL DEFAULT '10.88.0.1/16',
    "installTokenHash" TEXT,
    "installTokenExpires" DATETIME,
    "installTokenEnc" TEXT,
    "installedAt" DATETIME,
    "pveVersion" TEXT,
    "arch" TEXT,
    "agentTokenHash" TEXT,
    "agentTokenEnc" TEXT,
    "pingEnabled" BOOLEAN NOT NULL DEFAULT false,
    "installAgent" BOOLEAN NOT NULL DEFAULT true,
    "installFirewall" BOOLEAN NOT NULL DEFAULT false,
    "enableFirewallRules" BOOLEAN NOT NULL DEFAULT false,
    "caddyStatus" TEXT NOT NULL DEFAULT 'NONE',
    "caddyAdminPort" INTEGER NOT NULL DEFAULT 2021,
    "caddyCaCert" TEXT,
    "caddyError" TEXT,
    "caddyTokenHash" TEXT,
    "caddyTokenExpires" DATETIME,
    "caddyTokenEnc" TEXT,
    "caddyVersion" TEXT,
    "trafficLimit" INTEGER NOT NULL DEFAULT 0,
    "trafficResetDay" INTEGER NOT NULL DEFAULT 1,
    "trafficMode" TEXT NOT NULL DEFAULT 'BOTH',
    "maxInstances" INTEGER NOT NULL DEFAULT 100,
    "requireRealName" BOOLEAN NOT NULL DEFAULT false,
    "imageIds" JSONB,
    "enabled" BOOLEAN NOT NULL DEFAULT true,
    "status" TEXT NOT NULL DEFAULT 'UNKNOWN',
    "protectionMode" TEXT NOT NULL DEFAULT 'panel',
    "protectionDiskAgent" BOOLEAN NOT NULL DEFAULT FALSE,
    "protectionHandover" TEXT NOT NULL DEFAULT 'NONE',
    "protectionGeneration" BIGINT NOT NULL DEFAULT 1,
    "protectionRuleVersion" BIGINT NOT NULL DEFAULT 1,
    "protectionSyncedVersion" BIGINT,
    "protectionSyncedAt" DATETIME,
    "protectionReportedAt" DATETIME,
    "protectionError" TEXT,
    "lastCheckedAt" DATETIME,
    "lastError" TEXT,
    "sortOrder" INTEGER NOT NULL DEFAULT 0,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "NodeEgress" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "nodeId" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    "type" TEXT NOT NULL,
    "country" TEXT,
    "tags" JSONB,
    "services" JSONB,
    "configEnc" TEXT NOT NULL,
    "enabled" BOOLEAN NOT NULL DEFAULT true,
    "sortOrder" INTEGER NOT NULL DEFAULT 0,
    "remark" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "NodeEgress_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "InstanceAuditRule" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "ruleKey" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "category" TEXT NOT NULL,
    "risk" TEXT NOT NULL,
    "matches" JSONB NOT NULL,
    "enabled" BOOLEAN NOT NULL DEFAULT true,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "IpAddress" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "nodeId" INTEGER NOT NULL,
    "address" TEXT NOT NULL,
    "prefix" INTEGER NOT NULL DEFAULT 32,
    "gateway" TEXT,
    "instanceId" INTEGER,
    "disabled" BOOLEAN NOT NULL DEFAULT false,
    "remark" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "IpAddress_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "IpAddress_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Image" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "name" TEXT NOT NULL,
    "family" TEXT NOT NULL DEFAULT 'linux',
    "alias" TEXT NOT NULL,
    "vmSource" TEXT,
    "server" TEXT NOT NULL DEFAULT 'https://images.proxmox.com',
    "protocol" TEXT NOT NULL DEFAULT 'pve-auto',
    "forContainer" BOOLEAN NOT NULL DEFAULT true,
    "forVm" BOOLEAN NOT NULL DEFAULT true,
    "arch" TEXT NOT NULL DEFAULT 'x86_64',
    "cloudInit" TEXT,
    "enabled" BOOLEAN NOT NULL DEFAULT true,
    "sortOrder" INTEGER NOT NULL DEFAULT 0,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Product" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "name" TEXT NOT NULL,
    "type" TEXT NOT NULL DEFAULT 'LXC_NAT',
    "description" TEXT,
    "tags" JSONB,
    "privileged" BOOLEAN NOT NULL DEFAULT false,
    "nesting" BOOLEAN NOT NULL DEFAULT true,
    "boot" JSONB,
    "nodeOptions" JSONB,
    "enabled" BOOLEAN NOT NULL DEFAULT true,
    "sortOrder" INTEGER NOT NULL DEFAULT 0,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Plan" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "productId" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    "description" TEXT,
    "type" TEXT NOT NULL,
    "cpu" INTEGER NOT NULL,
    "cpuAllowance" INTEGER,
    "cpuPriority" INTEGER,
    "processLimit" INTEGER,
    "memory" INTEGER NOT NULL,
    "swap" INTEGER NOT NULL DEFAULT 0,
    "disk" INTEGER NOT NULL,
    "diskRead" INTEGER NOT NULL DEFAULT 0,
    "diskWrite" INTEGER NOT NULL DEFAULT 0,
    "diskReadIops" INTEGER NOT NULL DEFAULT 0,
    "diskWriteIops" INTEGER NOT NULL DEFAULT 0,
    "resourceProtection" TEXT,
    "bandwidthIn" INTEGER NOT NULL,
    "bandwidthOut" INTEGER NOT NULL,
    "traffic" INTEGER NOT NULL DEFAULT 0,
    "trafficMode" TEXT NOT NULL DEFAULT 'OUT',
    "overLimitAction" TEXT NOT NULL DEFAULT 'THROTTLE',
    "throttleRate" INTEGER NOT NULL DEFAULT 1,
    "trafficResetPrice" DECIMAL,
    "portLimit" INTEGER NOT NULL DEFAULT 10,
    "siteLimit" INTEGER NOT NULL DEFAULT 0,
    "snapshotLimit" INTEGER NOT NULL DEFAULT 1,
    "ipv6Count" INTEGER NOT NULL DEFAULT 0,
    "storagePool" TEXT,
    "priceMonthly" DECIMAL,
    "priceQuarterly" DECIMAL,
    "priceSemiannual" DECIMAL,
    "priceAnnual" DECIMAL,
    "stock" INTEGER,
    "enabled" BOOLEAN NOT NULL DEFAULT true,
    "sortOrder" INTEGER NOT NULL DEFAULT 0,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "Plan_productId_fkey" FOREIGN KEY ("productId") REFERENCES "Product" ("id") ON DELETE RESTRICT ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Instance" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "name" TEXT NOT NULL,
    "vmid" INTEGER,
    "protectionState" TEXT,
    "protectionRuntime" TEXT,
    "hostname" TEXT NOT NULL,
    "userId" INTEGER NOT NULL,
    "planId" INTEGER,
    "nodeId" INTEGER NOT NULL,
    "imageId" INTEGER,
    "type" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'CREATING',
    "suspendReason" TEXT,
    "suspendNote" TEXT,
    "cpu" INTEGER NOT NULL,
    "cpuAllowance" INTEGER,
    "cpuPriority" INTEGER,
    "processLimit" INTEGER,
    "memory" INTEGER NOT NULL,
    "swap" INTEGER NOT NULL DEFAULT 0,
    "swapEnabled" BOOLEAN NOT NULL DEFAULT false,
    "egressId" INTEGER,
    "disk" INTEGER NOT NULL,
    "diskRead" INTEGER NOT NULL DEFAULT 0,
    "diskWrite" INTEGER NOT NULL DEFAULT 0,
    "diskReadIops" INTEGER NOT NULL DEFAULT 0,
    "diskWriteIops" INTEGER NOT NULL DEFAULT 0,
    "resourceProtection" TEXT,
    "bandwidthIn" INTEGER NOT NULL,
    "bandwidthOut" INTEGER NOT NULL,
    "traffic" INTEGER NOT NULL,
    "trafficMode" TEXT NOT NULL,
    "overLimitAction" TEXT NOT NULL,
    "throttleRate" INTEGER NOT NULL,
    "trafficResetPrice" DECIMAL,
    "portLimit" INTEGER NOT NULL,
    "siteLimit" INTEGER NOT NULL,
    "snapshotLimit" INTEGER NOT NULL,
    "storagePool" TEXT,
    "privileged" BOOLEAN NOT NULL DEFAULT false,
    "nesting" BOOLEAN NOT NULL DEFAULT true,
    "boot" JSONB,
    "privateIp" TEXT,
    "ipv6" TEXT,
    "publicIpv6" TEXT,
    "ipv6Prefixes" TEXT,
    "macAddress" TEXT,
    "sshPort" INTEGER,
    "rootPassword" TEXT,
    "trafficIn" BIGINT NOT NULL DEFAULT 0,
    "trafficOut" BIGINT NOT NULL DEFAULT 0,
    "trafficThrottled" BOOLEAN NOT NULL DEFAULT false,
    "lastRxCounter" BIGINT NOT NULL DEFAULT 0,
    "lastTxCounter" BIGINT NOT NULL DEFAULT 0,
    "trafficCounters" JSONB,
    "trafficAnchorDay" INTEGER NOT NULL,
    "trafficResetAt" DATETIME NOT NULL,
    "billingCycle" TEXT NOT NULL,
    "price" DECIMAL NOT NULL,
    "nightRenewPrice" DECIMAL,
    "expiresAt" DATETIME NOT NULL,
    "autoRenew" BOOLEAN NOT NULL DEFAULT false,
    "vpcId" INTEGER,
    "vpcIp" TEXT,
    "couponId" INTEGER,
    "remark" TEXT,
    "lastError" TEXT,
    "provisionedAt" DATETIME,
    "lastReinstallAt" DATETIME,
    "freeSwitchAt" DATETIME,
    "nodeSwitchedAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    "deletedAt" DATETIME,
    CONSTRAINT "Instance_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE RESTRICT ON UPDATE CASCADE,
    CONSTRAINT "Instance_planId_fkey" FOREIGN KEY ("planId") REFERENCES "Plan" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "Instance_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node" ("id") ON DELETE RESTRICT ON UPDATE CASCADE,
    CONSTRAINT "Instance_imageId_fkey" FOREIGN KEY ("imageId") REFERENCES "Image" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "Instance_egressId_fkey" FOREIGN KEY ("egressId") REFERENCES "NodeEgress" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "Instance_vpcId_fkey" FOREIGN KEY ("vpcId") REFERENCES "Vpc" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "Instance_couponId_fkey" FOREIGN KEY ("couponId") REFERENCES "Coupon" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "PortMapping" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "instanceId" INTEGER NOT NULL,
    "nodeId" INTEGER NOT NULL,
    "protocol" TEXT NOT NULL DEFAULT 'TCP_UDP',
    "publicPort" INTEGER NOT NULL,
    "privatePort" INTEGER NOT NULL,
    "description" TEXT,
    "system" BOOLEAN NOT NULL DEFAULT false,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "PortMapping_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "SiteBinding" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "instanceId" INTEGER NOT NULL,
    "domain" TEXT NOT NULL,
    "targetPort" INTEGER NOT NULL DEFAULT 80,
    "https" BOOLEAN NOT NULL DEFAULT true,
    "status" TEXT NOT NULL DEFAULT 'PENDING',
    "lastError" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "SiteBinding_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "InstanceTransfer" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "instanceId" INTEGER NOT NULL,
    "hostname" TEXT NOT NULL,
    "fromUserId" INTEGER NOT NULL,
    "toUserId" INTEGER NOT NULL,
    "mode" TEXT NOT NULL,
    "byAdmin" BOOLEAN NOT NULL DEFAULT false,
    "remark" TEXT,
    "fee" DECIMAL NOT NULL DEFAULT 0,
    "spec" JSONB,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "InstanceTransfer_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "InstanceTransfer_fromUserId_fkey" FOREIGN KEY ("fromUserId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "InstanceTransfer_toUserId_fkey" FOREIGN KEY ("toUserId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "ProxySite" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "nodeId" INTEGER NOT NULL,
    "domain" TEXT NOT NULL,
    "upstream" TEXT NOT NULL,
    "https" BOOLEAN NOT NULL DEFAULT true,
    "remark" TEXT,
    "status" TEXT NOT NULL DEFAULT 'PENDING',
    "lastError" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "ProxySite_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Snapshot" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "instanceId" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    "description" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "Snapshot_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Volume" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "instanceId" INTEGER NOT NULL,
    "pool" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "slot" TEXT,
    "size" INTEGER NOT NULL,
    "path" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "Volume_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "TrafficDaily" (
    "instanceId" INTEGER NOT NULL,
    "date" DATETIME NOT NULL,
    "rx" BIGINT NOT NULL DEFAULT 0,
    "tx" BIGINT NOT NULL DEFAULT 0,

    PRIMARY KEY ("instanceId", "date"),
    CONSTRAINT "TrafficDaily_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Task" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "instanceId" INTEGER,
    "userId" INTEGER,
    "type" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'QUEUED',
    "payload" JSONB,
    "error" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "startedAt" DATETIME,
    "finishedAt" DATETIME,
    CONSTRAINT "Task_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "Task_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Invoice" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "no" TEXT NOT NULL,
    "userId" INTEGER NOT NULL,
    "type" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'PENDING',
    "amount" DECIMAL NOT NULL,
    "discount" DECIMAL NOT NULL DEFAULT 0,
    "discountSource" TEXT,
    "description" TEXT NOT NULL,
    "payload" JSONB NOT NULL,
    "instanceId" INTEGER,
    "planId" INTEGER,
    "expiresAt" DATETIME,
    "paidAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "Invoice_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "Invoice_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "Invoice_planId_fkey" FOREIGN KEY ("planId") REFERENCES "Plan" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Order" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "no" TEXT NOT NULL,
    "userId" INTEGER NOT NULL,
    "instanceId" INTEGER,
    "planId" INTEGER,
    "type" TEXT NOT NULL,
    "cycle" TEXT NOT NULL,
    "amount" DECIMAL NOT NULL,
    "discount" DECIMAL NOT NULL DEFAULT 0,
    "discountSource" TEXT,
    "couponCode" TEXT,
    "couponId" INTEGER,
    "status" TEXT NOT NULL DEFAULT 'PAID',
    "description" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "Order_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "Order_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "Order_planId_fkey" FOREIGN KEY ("planId") REFERENCES "Plan" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "Order_couponId_fkey" FOREIGN KEY ("couponId") REFERENCES "Coupon" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "NightMarketPeriod" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "number" INTEGER NOT NULL DEFAULT 1,
    "startsAt" DATETIME NOT NULL,
    "closesAt" DATETIME NOT NULL,
    "refreshAt" DATETIME NOT NULL,
    "currentAct" INTEGER NOT NULL DEFAULT 2,
    "catalog" JSONB NOT NULL,
    "drawRules" JSONB
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "NightMarketPool" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "periodId" INTEGER NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "NightMarketPool_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "NightMarketPool_periodId_fkey" FOREIGN KEY ("periodId") REFERENCES "NightMarketPeriod" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "NightMarketOffer" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "poolId" INTEGER NOT NULL,
    "position" INTEGER NOT NULL,
    "snapshot" JSONB NOT NULL,
    "discountPercent" INTEGER NOT NULL,
    "originalPrice" DECIMAL NOT NULL,
    "amount" DECIMAL NOT NULL,
    "revealedAt" DATETIME,
    "purchasedAt" DATETIME,
    "invoiceId" INTEGER,
    "orderId" INTEGER,
    CONSTRAINT "NightMarketOffer_poolId_fkey" FOREIGN KEY ("poolId") REFERENCES "NightMarketPool" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "NightMarketOffer_invoiceId_fkey" FOREIGN KEY ("invoiceId") REFERENCES "Invoice" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "NightMarketOffer_orderId_fkey" FOREIGN KEY ("orderId") REFERENCES "Order" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "BalanceLog" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "type" TEXT NOT NULL,
    "amount" DECIMAL NOT NULL,
    "balanceAfter" DECIMAL NOT NULL,
    "description" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "BalanceLog_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Payment" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "no" TEXT NOT NULL,
    "userId" INTEGER NOT NULL,
    "gateway" TEXT NOT NULL,
    "channel" TEXT,
    "channelId" TEXT,
    "amount" DECIMAL NOT NULL,
    "fee" DECIMAL NOT NULL DEFAULT 0,
    "payAmount" DECIMAL NOT NULL,
    "currency" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'PENDING',
    "externalId" TEXT,
    "payUrl" TEXT,
    "paidAt" DATETIME,
    "raw" JSONB,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "Payment_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "RedeemCode" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "code" TEXT NOT NULL,
    "amount" DECIMAL NOT NULL,
    "maxUses" INTEGER NOT NULL DEFAULT 1,
    "usedCount" INTEGER NOT NULL DEFAULT 0,
    "usedById" INTEGER,
    "usedAt" DATETIME,
    "expiresAt" DATETIME,
    "remark" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "RedeemCode_usedById_fkey" FOREIGN KEY ("usedById") REFERENCES "User" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "RedeemUsage" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "codeId" INTEGER NOT NULL,
    "userId" INTEGER NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "RedeemUsage_codeId_fkey" FOREIGN KEY ("codeId") REFERENCES "RedeemCode" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "RedeemUsage_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Vpc" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "nodeId" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    "cidr" TEXT NOT NULL,
    "network" TEXT NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "Vpc_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "Vpc_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Coupon" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "code" TEXT NOT NULL,
    "name" TEXT,
    "type" TEXT NOT NULL,
    "value" DECIMAL NOT NULL,
    "scope" TEXT NOT NULL DEFAULT 'NEW',
    "productIds" JSONB,
    "planIds" JSONB,
    "cycles" JSONB,
    "minAmount" DECIMAL,
    "maxDiscount" DECIMAL,
    "maxUses" INTEGER,
    "perUser" INTEGER DEFAULT 1,
    "mode" TEXT NOT NULL DEFAULT 'ONCE',
    "newUserOnly" BOOLEAN NOT NULL DEFAULT false,
    "usedCount" INTEGER NOT NULL DEFAULT 0,
    "startsAt" DATETIME,
    "expiresAt" DATETIME,
    "enabled" BOOLEAN NOT NULL DEFAULT true,
    "remark" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "CouponUsage" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "couponId" INTEGER NOT NULL,
    "userId" INTEGER NOT NULL,
    "orderId" INTEGER NOT NULL,
    "amount" DECIMAL NOT NULL,
    "discount" DECIMAL NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "CouponUsage_couponId_fkey" FOREIGN KEY ("couponId") REFERENCES "Coupon" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "CouponUsage_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "CouponUsage_orderId_fkey" FOREIGN KEY ("orderId") REFERENCES "Order" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Message" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "title" TEXT NOT NULL,
    "content" TEXT NOT NULL,
    "readAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "Message_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Announcement" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "title" TEXT NOT NULL,
    "content" TEXT NOT NULL,
    "pinned" BOOLEAN NOT NULL DEFAULT false,
    "published" BOOLEAN NOT NULL DEFAULT true,
    "level" TEXT NOT NULL DEFAULT 'INFO',
    "expiresAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "AnnouncementRead" (
    "userId" INTEGER NOT NULL,
    "announcementId" INTEGER NOT NULL,
    "readAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,

    PRIMARY KEY ("userId", "announcementId"),
    CONSTRAINT "AnnouncementRead_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "AnnouncementRead_announcementId_fkey" FOREIGN KEY ("announcementId") REFERENCES "Announcement" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Setting" (
    "key" TEXT NOT NULL PRIMARY KEY,
    "value" JSONB NOT NULL,
    "updatedAt" DATETIME NOT NULL
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "ActivityLog" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER,
    "action" TEXT NOT NULL,
    "detail" TEXT,
    "ip" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "ActivityLog_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OAuthAccount" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "provider" TEXT NOT NULL,
    "providerId" TEXT NOT NULL,
    "email" TEXT,
    "name" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "OAuthAccount_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "Passkey" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "credentialId" TEXT NOT NULL,
    "publicKey" TEXT NOT NULL,
    "counter" BIGINT NOT NULL DEFAULT 0,
    "transports" TEXT NOT NULL DEFAULT '[]',
    "deviceType" TEXT NOT NULL,
    "backedUp" BOOLEAN NOT NULL DEFAULT false,
    "name" TEXT NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "lastUsedAt" DATETIME,
    CONSTRAINT "Passkey_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "RealNameVerification" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "realNameEnc" TEXT NOT NULL,
    "idNumberEnc" TEXT NOT NULL,
    "nameMasked" TEXT NOT NULL,
    "idNumberMasked" TEXT NOT NULL,
    "idNumberHash" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'PENDING',
    "certifyId" TEXT,
    "reason" TEXT,
    "submittedAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "reviewedAt" DATETIME,
    "reviewerId" INTEGER,
    CONSTRAINT "RealNameVerification_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "ApiToken" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    "tokenHash" TEXT NOT NULL,
    "prefix" TEXT NOT NULL,
    "lastUsedAt" DATETIME,
    "lastUsedIp" TEXT,
    "expiresAt" DATETIME,
    "readOnly" BOOLEAN NOT NULL DEFAULT false,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "ApiToken_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "AffLog" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "type" TEXT NOT NULL,
    "amount" DECIMAL NOT NULL,
    "balanceAfter" DECIMAL NOT NULL,
    "inviteeId" INTEGER,
    "orderId" INTEGER,
    "orderAmount" DECIMAL,
    "rate" DECIMAL,
    "status" TEXT NOT NULL DEFAULT 'SETTLED',
    "effectiveAt" DATETIME,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "AffLog_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "AffLog_inviteeId_fkey" FOREIGN KEY ("inviteeId") REFERENCES "User" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "AffLog_orderId_fkey" FOREIGN KEY ("orderId") REFERENCES "Order" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "SshKey" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "userId" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    "publicKey" TEXT NOT NULL,
    "type" TEXT NOT NULL,
    "fingerprint" TEXT NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "SshKey_userId_fkey" FOREIGN KEY ("userId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "MarketListing" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "instanceId" INTEGER NOT NULL,
    "sellerId" INTEGER NOT NULL,
    "planId" INTEGER,
    "price" DECIMAL NOT NULL,
    "mode" TEXT NOT NULL DEFAULT 'KEEP',
    "targetUserId" INTEGER,
    "remark" TEXT,
    "status" TEXT NOT NULL DEFAULT 'ACTIVE',
    "buyerId" INTEGER,
    "fee" DECIMAL NOT NULL DEFAULT 0,
    "soldAt" DATETIME,
    "snapshot" JSONB,
    "ping" JSONB,
    "published" BOOLEAN NOT NULL DEFAULT true,
    "endReason" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" DATETIME NOT NULL,
    CONSTRAINT "MarketListing_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "MarketListing_sellerId_fkey" FOREIGN KEY ("sellerId") REFERENCES "User" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "MarketListing_targetUserId_fkey" FOREIGN KEY ("targetUserId") REFERENCES "User" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    CONSTRAINT "MarketListing_buyerId_fkey" FOREIGN KEY ("buyerId") REFERENCES "User" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "_NodeToProduct" (
    "A" INTEGER NOT NULL,
    "B" INTEGER NOT NULL,
    CONSTRAINT "_NodeToProduct_A_fkey" FOREIGN KEY ("A") REFERENCES "Node" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "_NodeToProduct_B_fkey" FOREIGN KEY ("B") REFERENCES "Product" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "ProtectionCommand" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "nodeId" INTEGER NOT NULL,
    "instanceId" INTEGER NOT NULL,
    "vmid" INTEGER,
    "instanceName" TEXT NOT NULL,
    "kind" TEXT NOT NULL,
    "action" TEXT NOT NULL DEFAULT 'RELEASE',
    "status" TEXT NOT NULL DEFAULT 'PENDING',
    "requestedBy" INTEGER,
    "error" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "completedAt" DATETIME,
    CONSTRAINT "ProtectionCommand_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "ProtectionCommand_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "ProtectionEvent" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "nodeId" INTEGER NOT NULL,
    "instanceId" INTEGER,
    "instanceName" TEXT,
    "vmid" INTEGER,
    "kind" TEXT NOT NULL,
    "action" TEXT NOT NULL,
    "source" TEXT NOT NULL,
    "limitValue" INTEGER,
    "usagePercent" REAL,
    "reason" TEXT,
    "error" TEXT,
    "eventKey" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "ProtectionEvent_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "ProtectionEvent_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance" ("id") ON DELETE SET NULL ON UPDATE CASCADE
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "User_email_key" ON "User"("email");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "User_username_key" ON "User"("username");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "User_affCode_key" ON "User"("affCode");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "EmailVerificationToken_tokenHash_key" ON "EmailVerificationToken"("tokenHash");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "EmailVerificationToken_userId_createdAt_idx" ON "EmailVerificationToken"("userId", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "PasswordResetToken_tokenHash_key" ON "PasswordResetToken"("tokenHash");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "PasswordResetToken_userId_createdAt_idx" ON "PasswordResetToken"("userId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Ticket_userId_updatedAt_idx" ON "Ticket"("userId", "updatedAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Ticket_status_lastReplyAt_idx" ON "Ticket"("status", "lastReplyAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "TicketMessage_ticketId_id_idx" ON "TicketMessage"("ticketId", "id");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "TicketAttachment_storageKey_key" ON "TicketAttachment"("storageKey");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "TicketAttachment_ticketId_idx" ON "TicketAttachment"("ticketId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "TicketAttachment_messageId_idx" ON "TicketAttachment"("messageId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Node_installTokenHash_key" ON "Node"("installTokenHash");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Node_caddyTokenHash_key" ON "Node"("caddyTokenHash");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "NodeEgress_nodeId_idx" ON "NodeEgress"("nodeId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "InstanceAuditRule_ruleKey_key" ON "InstanceAuditRule"("ruleKey");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "InstanceAuditRule_enabled_idx" ON "InstanceAuditRule"("enabled");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "IpAddress_address_key" ON "IpAddress"("address");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "IpAddress_instanceId_key" ON "IpAddress"("instanceId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "IpAddress_nodeId_idx" ON "IpAddress"("nodeId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Plan_productId_idx" ON "Plan"("productId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Instance_name_key" ON "Instance"("name");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Instance_userId_idx" ON "Instance"("userId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Instance_status_idx" ON "Instance"("status");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Instance_expiresAt_idx" ON "Instance"("expiresAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Instance_nodeId_privateIp_key" ON "Instance"("nodeId", "privateIp");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Instance_nodeId_vmid_key" ON "Instance"("nodeId", "vmid");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "PortMapping_instanceId_idx" ON "PortMapping"("instanceId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "PortMapping_nodeId_publicPort_key" ON "PortMapping"("nodeId", "publicPort");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "SiteBinding_domain_key" ON "SiteBinding"("domain");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "SiteBinding_instanceId_idx" ON "SiteBinding"("instanceId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "InstanceTransfer_fromUserId_idx" ON "InstanceTransfer"("fromUserId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "InstanceTransfer_toUserId_idx" ON "InstanceTransfer"("toUserId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "InstanceTransfer_instanceId_idx" ON "InstanceTransfer"("instanceId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "ProxySite_domain_key" ON "ProxySite"("domain");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ProxySite_nodeId_idx" ON "ProxySite"("nodeId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Snapshot_instanceId_name_key" ON "Snapshot"("instanceId", "name");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Volume_instanceId_idx" ON "Volume"("instanceId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Task_instanceId_createdAt_idx" ON "Task"("instanceId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Task_status_idx" ON "Task"("status");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Invoice_no_key" ON "Invoice"("no");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Invoice_userId_status_createdAt_idx" ON "Invoice"("userId", "status", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Invoice_instanceId_status_idx" ON "Invoice"("instanceId", "status");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Invoice_status_createdAt_idx" ON "Invoice"("status", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Order_no_key" ON "Order"("no");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Order_userId_createdAt_idx" ON "Order"("userId", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "NightMarketPeriod_number_key" ON "NightMarketPeriod"("number");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "NightMarketPeriod_startsAt_key" ON "NightMarketPeriod"("startsAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "NightMarketPool_userId_periodId_key" ON "NightMarketPool"("userId", "periodId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "NightMarketOffer_invoiceId_key" ON "NightMarketOffer"("invoiceId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "NightMarketOffer_orderId_key" ON "NightMarketOffer"("orderId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "NightMarketOffer_poolId_position_key" ON "NightMarketOffer"("poolId", "position");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "BalanceLog_userId_createdAt_idx" ON "BalanceLog"("userId", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Payment_no_key" ON "Payment"("no");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Payment_userId_createdAt_idx" ON "Payment"("userId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Payment_status_idx" ON "Payment"("status");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "RedeemCode_code_key" ON "RedeemCode"("code");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "RedeemUsage_userId_idx" ON "RedeemUsage"("userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "RedeemUsage_codeId_userId_key" ON "RedeemUsage"("codeId", "userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Vpc_network_key" ON "Vpc"("network");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Vpc_userId_idx" ON "Vpc"("userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Coupon_code_key" ON "Coupon"("code");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "CouponUsage_orderId_key" ON "CouponUsage"("orderId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "CouponUsage_couponId_createdAt_idx" ON "CouponUsage"("couponId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "CouponUsage_userId_couponId_idx" ON "CouponUsage"("userId", "couponId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Message_userId_readAt_idx" ON "Message"("userId", "readAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "AnnouncementRead_announcementId_idx" ON "AnnouncementRead"("announcementId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ActivityLog_userId_createdAt_idx" ON "ActivityLog"("userId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ActivityLog_createdAt_idx" ON "ActivityLog"("createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OAuthAccount_userId_idx" ON "OAuthAccount"("userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OAuthAccount_provider_providerId_key" ON "OAuthAccount"("provider", "providerId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "Passkey_credentialId_key" ON "Passkey"("credentialId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "Passkey_userId_idx" ON "Passkey"("userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "RealNameVerification_userId_key" ON "RealNameVerification"("userId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "RealNameVerification_status_idx" ON "RealNameVerification"("status");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "RealNameVerification_idNumberHash_idx" ON "RealNameVerification"("idNumberHash");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "ApiToken_tokenHash_key" ON "ApiToken"("tokenHash");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ApiToken_userId_idx" ON "ApiToken"("userId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "AffLog_userId_createdAt_idx" ON "AffLog"("userId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "AffLog_orderId_idx" ON "AffLog"("orderId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "AffLog_status_effectiveAt_idx" ON "AffLog"("status", "effectiveAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "SshKey_userId_fingerprint_key" ON "SshKey"("userId", "fingerprint");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "MarketListing_status_createdAt_idx" ON "MarketListing"("status", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "MarketListing_instanceId_status_idx" ON "MarketListing"("instanceId", "status");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "MarketListing_planId_status_soldAt_idx" ON "MarketListing"("planId", "status", "soldAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "MarketListing_sellerId_status_idx" ON "MarketListing"("sellerId", "status");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "_NodeToProduct_AB_unique" ON "_NodeToProduct"("A", "B");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "_NodeToProduct_B_index" ON "_NodeToProduct"("B");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ProtectionCommand_nodeId_status_idx" ON "ProtectionCommand"("nodeId", "status");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ProtectionCommand_instanceId_createdAt_idx" ON "ProtectionCommand"("instanceId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ProtectionEvent_instanceId_createdAt_idx" ON "ProtectionEvent"("instanceId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "ProtectionEvent_nodeId_createdAt_idx" ON "ProtectionEvent"("nodeId", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "ProtectionEvent_nodeId_eventKey_key" ON "ProtectionEvent"("nodeId", "eventKey");


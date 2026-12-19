-- Migrate PaleDove from Incus to Proxmox VE (PVE)

-- Node: add PVE connection fields, update defaults, replace Incus-specific columns
ALTER TABLE "Node"
  ADD COLUMN IF NOT EXISTS "pveNode" TEXT NOT NULL DEFAULT 'pve',
  ADD COLUMN IF NOT EXISTS "pveTokenId" TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS "pveTokenSecretEnc" TEXT,
  ADD COLUMN IF NOT EXISTS "templateStorage" TEXT NOT NULL DEFAULT 'local',
  ADD COLUMN IF NOT EXISTS "storageMeta" JSONB,
  ADD COLUMN IF NOT EXISTS "pveVersion" TEXT;

UPDATE "Node"
SET
  "pveVersion" = COALESCE("pveVersion", "incusVersion"),
  "apiPort" = CASE WHEN "apiPort" = 8443 THEN 8006 ELSE "apiPort" END,
  "natNetwork" = CASE WHEN "natNetwork" = 'incusbr0' THEN 'vmbr1' ELSE "natNetwork" END,
  "storagePool" = CASE WHEN "storagePool" = 'default' THEN 'local-lvm' ELSE "storagePool" END,
  "storageDriver" = CASE WHEN "storageDriver" = 'zfs' THEN 'zfspool' ELSE "storageDriver" END;

ALTER TABLE "Node"
  ALTER COLUMN "apiPort" SET DEFAULT 8006,
  ALTER COLUMN "natNetwork" SET DEFAULT 'vmbr1',
  ALTER COLUMN "storagePool" SET DEFAULT 'local-lvm',
  ALTER COLUMN "storageDriver" SET DEFAULT 'lvmthin',
  DROP COLUMN IF EXISTS "project",
  DROP COLUMN IF EXISTS "profile",
  DROP COLUMN IF EXISTS "incusVersion";

-- Image: add KVM source field and update defaults to PVE
ALTER TABLE "Image"
  ADD COLUMN IF NOT EXISTS "vmSource" TEXT;

ALTER TABLE "Image"
  ALTER COLUMN "server" SET DEFAULT 'https://images.proxmox.com',
  ALTER COLUMN "protocol" SET DEFAULT 'pve-auto';

-- Instance: add PVE VMID unique per node
ALTER TABLE "Instance"
  ADD COLUMN IF NOT EXISTS "vmid" INTEGER;

CREATE UNIQUE INDEX IF NOT EXISTS "Instance_nodeId_vmid_key" ON "Instance"("nodeId", "vmid");

-- Volume: add PVE device slot (mp0 / scsi1)
ALTER TABLE "Volume"
  ADD COLUMN IF NOT EXISTS "slot" TEXT;

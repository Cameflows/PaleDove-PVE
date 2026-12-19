-- AlterTable
ALTER TABLE "Node"
    ADD COLUMN IF NOT EXISTS "protectionMode" TEXT NOT NULL DEFAULT 'panel',
    ADD COLUMN IF NOT EXISTS "protectionHandover" TEXT NOT NULL DEFAULT 'NONE',
    ADD COLUMN IF NOT EXISTS "protectionGeneration" BIGINT NOT NULL DEFAULT 1,
    ADD COLUMN IF NOT EXISTS "protectionRuleVersion" BIGINT NOT NULL DEFAULT 1,
    ADD COLUMN IF NOT EXISTS "protectionSyncedVersion" BIGINT,
    ADD COLUMN IF NOT EXISTS "protectionSyncedAt" TIMESTAMP(3),
    ADD COLUMN IF NOT EXISTS "protectionReportedAt" TIMESTAMP(3),
    ADD COLUMN IF NOT EXISTS "protectionError" TEXT;

-- AlterTable
ALTER TABLE "Instance"
    ADD COLUMN IF NOT EXISTS "protectionRuntime" JSONB;

-- CreateTable
CREATE TABLE IF NOT EXISTS "ProtectionCommand" (
    "id" TEXT NOT NULL,
    "nodeId" INTEGER NOT NULL,
    "instanceId" INTEGER NOT NULL,
    "vmid" INTEGER,
    "instanceName" TEXT NOT NULL,
    "kind" TEXT NOT NULL,
    "action" TEXT NOT NULL DEFAULT 'RELEASE',
    "status" TEXT NOT NULL DEFAULT 'PENDING',
    "requestedBy" INTEGER,
    "error" TEXT,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "completedAt" TIMESTAMP(3),

    CONSTRAINT "ProtectionCommand_pkey" PRIMARY KEY ("id"),
    CONSTRAINT "ProtectionCommand_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node"("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "ProtectionCommand_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance"("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "ProtectionEvent" (
    "id" SERIAL NOT NULL,
    "nodeId" INTEGER NOT NULL,
    "instanceId" INTEGER,
    "instanceName" TEXT,
    "vmid" INTEGER,
    "kind" TEXT NOT NULL,
    "action" TEXT NOT NULL,
    "source" TEXT NOT NULL,
    "limitValue" INTEGER,
    "usagePercent" DOUBLE PRECISION,
    "reason" TEXT,
    "error" TEXT,
    "eventKey" TEXT,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "ProtectionEvent_pkey" PRIMARY KEY ("id"),
    CONSTRAINT "ProtectionEvent_nodeId_fkey" FOREIGN KEY ("nodeId") REFERENCES "Node"("id") ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT "ProtectionEvent_instanceId_fkey" FOREIGN KEY ("instanceId") REFERENCES "Instance"("id") ON DELETE SET NULL ON UPDATE CASCADE
);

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

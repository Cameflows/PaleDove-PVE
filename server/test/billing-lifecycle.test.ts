import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, resolve } from 'node:path';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import type { FastifyInstance } from 'fastify';
import type { AdminBillingOverviewDTO, AdminInvoiceDTO, AdminPaymentsDTO, BillingSummaryDTO, InvoiceDTO, UserInvoicesDTO } from '../src/shared/index.ts';

describe('billing lifecycle, auto-renew settlement and admin invoice operations', () => {
  let app: FastifyInstance;
  let db: typeof import('../src/lib/prisma.ts').prisma;
  let redis: typeof import('../src/lib/redis.ts').redis;
  let directory: string;
  let adminCookie: string;
  let userCookie: string;
  let userId: number;
  let nodeId: number;
  let planId: number;
  let imageId: number;

  const inject = (method: 'GET' | 'POST', url: string, cookie: string, payload?: object) =>
    app.inject({ method, url, payload, headers: { cookie, 'x-requested-with': 'XMLHttpRequest' } });

  const baseInstanceSpec = () => ({
    userId,
    nodeId,
    planId,
    imageId,
    type: 'LXC_NAT' as const,
    status: 'RUNNING' as const,
    provisionedAt: new Date(Date.now() - 86400_000),
    cpu: 1,
    memory: 512,
    disk: 10,
    bandwidthIn: 100,
    bandwidthOut: 100,
    traffic: 500,
    trafficMode: 'OUT' as const,
    overLimitAction: 'THROTTLE' as const,
    throttleRate: 1,
    portLimit: 10,
    siteLimit: 2,
    snapshotLimit: 1,
    trafficAnchorDay: 1,
    trafficResetAt: new Date(Date.now() + 10 * 86400_000),
    billingCycle: 'MONTHLY' as const,
  });

  beforeAll(async () => {
    directory = mkdtempSync(resolve(tmpdir(), 'paledove-billing-lifecycle-test-'));
    Object.assign(process.env, {
      NODE_ENV: 'test',
      DATABASE_URL: `file:${resolve(directory, 'test.db')}`,
      REDIS_URL: 'memory://',
      APP_SECRET: 'test-billing-lifecycle-secret-123456',
      LOG_LEVEL: 'error',
      COOKIE_SECURE: 'false',
    });
    const require = createRequire(import.meta.resolve('@prisma/adapter-better-sqlite3'));
    const Database = require('better-sqlite3');
    new Database(resolve(directory, 'test.db')).close();
    execFileSync(process.execPath, [resolve('node_modules/prisma/build/index.js'), 'db', 'push', '--config', 'prisma.sqlite.config.ts'], {
      env: process.env,
      stdio: 'pipe',
    });
    ({ prisma: db } = await import('../src/lib/prisma.ts'));
    ({ redis } = await import('../src/lib/redis.ts'));
    const password = 'test-lifecycle-password-1';
    const hash = await (await import('../src/lib/crypto.ts')).hashPassword(password);
    await db.user.create({
      data: { username: 'lc-admin', email: 'lc-admin@example.com', role: 'ADMIN', passwordHash: hash, emailVerifiedAt: new Date() },
    });
    const user = await db.user.create({
      data: { username: 'lc-user', email: 'lc-user@example.com', passwordHash: hash, emailVerifiedAt: new Date(), balance: 100 },
    });
    userId = user.id;
    const node = await db.node.create({
      data: { name: 'Mock LC Node', region: 'HK', status: 'ONLINE', endpoint: 'mock://lc-node', networkMode: 'NAT_IPV6', publicIp: '203.0.113.88' },
    });
    nodeId = node.id;
    const product = await db.product.create({
      data: { name: 'CloudHK', type: 'LXC_NAT', nodes: { connect: [{ id: node.id }] } },
    });
    const plan = await db.plan.create({
      data: {
        productId: product.id,
        name: 'StarterHK',
        type: 'LXC_NAT',
        cpu: 1,
        memory: 512,
        disk: 10,
        bandwidthIn: 100,
        bandwidthOut: 100,
        traffic: 500,
        trafficResetPrice: 5,
        priceMonthly: 15,
      },
    });
    planId = plan.id;
    const image = await db.image.create({ data: { name: 'Debian 12', family: 'debian', alias: 'debian/12/cloud' } });
    imageId = image.id;

    app = await (await import('../src/app.ts')).buildApp();
    const adminLogin = await inject('POST', '/api/auth/login', '', { account: 'lc-admin', password });
    adminCookie = adminLogin.cookies.map((c) => `${c.name}=${c.value}`).join('; ');
    const userLogin = await inject('POST', '/api/auth/login', '', { account: 'lc-user', password });
    userCookie = userLogin.cookies.map((c) => `${c.name}=${c.value}`).join('; ');
  }, 90_000);

  afterAll(async () => {
    await app?.close();
    await (await import('../src/jobs/queue.ts')).closeQueues();
    await db?.$disconnect();
    if (directory && dirname(directory) === resolve(tmpdir()) && basename(directory).startsWith('paledove-billing-lifecycle-test-')) {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it('auto-renews expiring instances by paying the invoice, and leaves a pending invoice on low balance', async () => {
    const { runExpiryChecks } = await import('../src/services/lifecycle.ts');
    const log = { info: () => {}, warn: () => {} };

    const originalExpiry = new Date(Date.now() + 2 * 3600_000);
    const inst = await db.instance.create({
      data: {
        ...baseInstanceSpec(),
        name: 'pd-lc-auto-1',
        hostname: 'auto-renew-ok',
        price: 15,
        autoRenew: true,
        expiresAt: originalExpiry,
      },
    });

    await db.user.update({ where: { id: userId }, data: { balance: 40 } });
    await runExpiryChecks(log);

    const renewed = await db.instance.findUniqueOrThrow({ where: { id: inst.id } });
    expect(renewed.expiresAt.getTime()).toBeGreaterThan(originalExpiry.getTime() + 25 * 86400_000);
    expect((await db.user.findUniqueOrThrow({ where: { id: userId } })).balance.toFixed(2)).toBe('25.00');

    const paidInvoice = await db.invoice.findFirstOrThrow({ where: { instanceId: inst.id, type: 'RENEW' } });
    expect(paidInvoice.status).toBe('PAID');
    const detail = (await inject('GET', `/api/invoices/${paidInvoice.id}`, userCookie)).json<InvoiceDTO>();
    expect(detail.orderNo).toBeTruthy();
    expect(detail.periods).toBe(1);
    expect(detail.cycle).toBe('MONTHLY');

    // Insufficient balance case: creates and preserves a PENDING invoice without charging
    const lowInst = await db.instance.create({
      data: {
        ...baseInstanceSpec(),
        name: 'pd-lc-auto-2',
        hostname: 'auto-renew-low',
        price: 30,
        autoRenew: true,
        expiresAt: new Date(Date.now() + 2 * 3600_000),
      },
    });
    await redis.del(`autorenew:${lowInst.id}`);
    await db.user.update({ where: { id: userId }, data: { balance: 10 } });
    await runExpiryChecks(log);

    expect((await db.user.findUniqueOrThrow({ where: { id: userId } })).balance.toFixed(2)).toBe('10.00');
    const pendingInvoice = await db.invoice.findFirstOrThrow({ where: { instanceId: lowInst.id, type: 'RENEW' } });
    expect(pendingInvoice.status).toBe('PENDING');

    const summary = (await inject('GET', '/api/billing/summary', userCookie)).json<BillingSummaryDTO>();
    expect(summary.pendingInvoicesCount).toBeGreaterThanOrEqual(1);
    expect(Number(summary.pendingInvoicesAmount)).toBeGreaterThanOrEqual(30);
  });

  it('refreshes renewal invoices when periods change, expires overdue invoices, and cancels pending invoices on delete', async () => {
    const { createRenewInvoice, createTrafficResetInvoice, cancelInstancePendingInvoices } = await import('../src/services/invoices.ts');
    const inst = await db.instance.create({
      data: {
        ...baseInstanceSpec(),
        name: 'pd-lc-renew-quote',
        hostname: 'quote-refresh-host',
        trafficResetPrice: 5,
        price: 12,
        expiresAt: new Date(Date.now() + 15 * 86400_000),
      },
    });

    const oneMonth = await createRenewInvoice(userId, inst.id, 1);
    const oneMonthAgain = await createRenewInvoice(userId, inst.id, 1);
    expect(oneMonthAgain.id).toBe(oneMonth.id);
    expect(oneMonth.amount.toFixed(2)).toBe('12.00');

    // Changing periods replaces the stale 1-month invoice with a fresh 3-month quote
    const threeMonths = await createRenewInvoice(userId, inst.id, 3);
    expect(threeMonths.id).not.toBe(oneMonth.id);
    expect(threeMonths.amount.toFixed(2)).toBe('36.00');
    expect((await db.invoice.findUniqueOrThrow({ where: { id: oneMonth.id } })).status).toBe('CANCELED');

    // Traffic reset deduplicates active pending invoice
    const tr1 = await createTrafficResetInvoice(userId, inst.id);
    const tr2 = await createTrafficResetInvoice(userId, inst.id);
    expect(tr2.id).toBe(tr1.id);

    // Search by hostname works in user invoice list
    const searched = (await inject('GET', '/api/invoices?q=quote-refresh-host', userCookie)).json<UserInvoicesDTO>();
    expect(searched.items.some((i) => i.id === threeMonths.id)).toBe(true);

    // Overdue invoice transitions to EXPIRED automatically on detail access
    await db.invoice.update({ where: { id: threeMonths.id }, data: { expiresAt: new Date(Date.now() - 5_000) } });
    const expiredDetail = (await inject('GET', `/api/invoices/${threeMonths.id}`, userCookie)).json<InvoiceDTO>();
    expect(expiredDetail.status).toBe('EXPIRED');

    // Deleting instance cancels remaining pending invoices
    await cancelInstancePendingInvoices(db, inst.id);
    expect((await db.invoice.findUniqueOrThrow({ where: { id: tr1.id } })).status).toBe('CANCELED');
  });

  it('supports admin invoice settlement, admin cancellation, 30-day overview trend, and payment aggregates', async () => {
    await db.user.update({ where: { id: userId }, data: { balance: 5 } });
    const created = await inject('POST', '/api/store/orders', userCookie, {
      planId,
      region: 'HK',
      imageId,
      cycle: 'MONTHLY',
      hostname: 'admin-settle-vps',
      nodeId,
    });
    expect(created.statusCode, created.body).toBe(200);
    const inv = created.json<{ invoice: InvoiceDTO }>().invoice;

    // Non-admin forbidden
    expect((await inject('POST', `/api/admin/billing/invoices/${inv.id}/pay`, userCookie)).statusCode).toBe(403);
    expect((await inject('POST', `/api/admin/billing/invoices/${inv.id}/cancel`, userCookie)).statusCode).toBe(403);

    // Insufficient customer balance returns 402 and keeps invoice PENDING
    expect((await inject('POST', `/api/admin/billing/invoices/${inv.id}/pay`, adminCookie)).statusCode).toBe(402);
    const adminDetailBefore = (await inject('GET', `/api/admin/billing/invoices/${inv.id}`, adminCookie)).json<AdminInvoiceDTO>();
    expect(adminDetailBefore.status).toBe('PENDING');
    expect(adminDetailBefore.user.balance).toBe('5.00');

    // Top up customer balance and settle as admin
    await db.user.update({ where: { id: userId }, data: { balance: 50 } });
    const settledRes = await inject('POST', `/api/admin/billing/invoices/${inv.id}/pay`, adminCookie);
    expect(settledRes.statusCode, settledRes.body).toBe(200);
    const settled = settledRes.json<AdminInvoiceDTO>();
    expect(settled.status).toBe('PAID');
    expect(settled.orderNo).toBeTruthy();
    expect(settled.instanceId).toBeTruthy();
    expect(settled.user.balance).toBe('35.00');

    // Admin cancel on another pending invoice
    const second = (
      await inject('POST', '/api/store/orders', userCookie, {
        planId,
        region: 'HK',
        imageId,
        cycle: 'MONTHLY',
        hostname: 'admin-cancel-vps',
        nodeId,
      })
    ).json<{ invoice: InvoiceDTO }>().invoice;
    const canceledRes = await inject('POST', `/api/admin/billing/invoices/${second.id}/cancel`, adminCookie);
    expect(canceledRes.statusCode, canceledRes.body).toBe(200);
    expect(canceledRes.json<AdminInvoiceDTO>().status).toBe('CANCELED');

    // Overview dailyTrend & pending counts
    await db.payment.createMany({
      data: [
        { no: 'P-LC-PAID', userId, gateway: 'stripe', channel: 'stripe', externalId: 'cs_live_123', amount: '100.00', fee: '3.00', payAmount: '103.00', currency: 'CNY', status: 'PAID', paidAt: new Date() },
        { no: 'P-LC-PEND', userId, gateway: 'epay', channel: 'alipay', amount: '25.00', fee: '0.50', payAmount: '25.50', currency: 'CNY', status: 'PENDING' },
      ],
    });
    const overview = (await inject('GET', '/api/admin/billing/overview', adminCookie)).json<AdminBillingOverviewDTO>();
    expect(overview.dailyTrend).toHaveLength(30);
    expect(overview.pendingPayments.count).toBeGreaterThanOrEqual(1);

    const payments = (await inject('GET', '/api/admin/payments?q=P-LC-', adminCookie)).json<AdminPaymentsDTO>();
    expect(payments).toMatchObject({
      total: 2,
      paidAmount: '100.00',
      feeAmount: '3.00',
      paidCount: 1,
      pendingCount: 1,
      pendingAmount: '25.00',
    });
    expect(payments.items.find((p) => p.no === 'P-LC-PAID')?.externalId).toBe('cs_live_123');
  });
});

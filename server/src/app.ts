import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import Fastify, { type FastifyError, type FastifyInstance } from 'fastify';
import cookie from '@fastify/cookie';
import multipart from '@fastify/multipart';
import rateLimit from '@fastify/rate-limit';
import fastifyStatic from '@fastify/static';
import websocket from '@fastify/websocket';
import { ZodError } from 'zod';
import { config } from './config.ts';
import { IncusError } from './incus/types.ts';
import { AppError } from './lib/errors.ts';
import { CompactLogController, createLoggerOptions, registerRequestLogging } from './lib/logger.ts';
import { isMessageKey, runWithLocale, t } from './i18n/index.ts';
import { classifyThemeArea, DEFAULT_LOCALE, DEFAULT_THEME_SHORT, normalizeLocale, resolveThemeForPath, THEME_BUILTIN_COOKIE } from './shared/index.ts';
import { Prisma } from './lib/prisma.ts';
import { redis } from './lib/redis.ts';
import sessionPlugin from './plugins/session.ts';
import maintenancePlugin from './plugins/maintenance.ts';
import passwordResetRoutes from './routes/password-reset.ts';
import settingsOperationsRoutes, { publicLegalRoutes } from './routes/settings-operations.ts';
import documentRoutes, { publicDocumentRoutes } from './routes/documents.ts';
import adminBillingRoutes from './routes/admin/billing.ts';
import adminAffRoutes from './routes/admin/aff.ts';
import adminPromotionRoutes from './routes/admin/promotions.ts';
import adminCatalogRoutes from './routes/admin/catalog.ts';
import adminInstanceRoutes from './routes/admin/instances.ts';
import adminNodeRoutes from './routes/admin/nodes.ts';
import adminPingRoutes from './routes/admin/ping.ts';
import adminNodeOpsRoutes from './routes/admin/node-ops.ts';
import adminSecurityRoutes from './routes/admin/security.ts';
import adminSiteRoutes from './routes/admin/sites.ts';
import adminSystemRoutes from './routes/admin/system.ts';
import adminThemeRoutes, { publicThemeRoutes } from './routes/admin/themes.ts';
import adminUserRoutes from './routes/admin/users.ts';
import { getActiveThemeRuntime, renderEntryHtml, resolveSafeStaticFile, resolveThemeAreaEntryPath, resolveThemeStaticRoot } from './services/themes.ts';
import agentRoutes from './routes/agent.ts';
import authRoutes from './routes/auth.ts';
import instanceRoutes, { instanceDetailRoutes } from './routes/instances.ts';
import oauthRoutes from './routes/oauth.ts';
import passkeyRoutes from './routes/passkeys.ts';
import vpcRoutes, { adminUserVpcRoutes } from './routes/vpcs.ts';
import realnameRoutes, { adminRealnameRoutes } from './routes/realname.ts';
import tokenRoutes from './routes/tokens.ts';
import sshKeyRoutes from './routes/ssh-keys.ts';
import marketRoutes from './routes/market.ts';
import ticketRoutes from './routes/tickets.ts';
import { adminPaymentRoutes, paymentRoutes, paymentWebhookRoutes } from './routes/payments.ts';
import storeRoutes, { notificationRoutes } from './routes/store.ts';
import invoiceRoutes from './routes/invoices.ts';
import nightMarketRoutes, { adminNightMarketRoutes } from './routes/night-market.ts';

export async function buildApp(): Promise<FastifyInstance> {
  const app = Fastify({
    trustProxy: config.TRUST_PROXY,
    bodyLimit: 1024 * 1024,
    logger: createLoggerOptions(config),
    logController: new CompactLogController(),
  });
  registerRequestLogging(app, config.LOG_REQUESTS);

  // 请求语言：x-locale 请求头 > 用户偏好（会话插件中应用）> Accept-Language > 默认。须先于其他插件注册
  app.addHook('onRequest', (req, _reply, done) => {
    const explicit = normalizeLocale(req.headers['x-locale'] as string | undefined);
    const locale = explicit ?? normalizeLocale(req.headers['accept-language']) ?? DEFAULT_LOCALE;
    runWithLocale(locale, done, !!explicit);
  });

  await app.register(cookie);
  await app.register(multipart);
  // 网页终端（实例详情）使用 WebSocket
  await app.register(websocket, { options: { maxPayload: 1024 * 1024 } });
  // 内存模式下使用插件自带的本地计数器
  await app.register(rateLimit, { global: false, ...(config.memoryRedis ? {} : { redis }), nameSpace: 'ratelimit:' });
  await app.register(sessionPlugin);
  await app.register(maintenancePlugin);

  // 安全响应头：禁止被其他网站嵌入 iframe（防点击劫持：诱导用户在透明框架里点删除 / 转移）、
  // 禁止按内容猜测类型、跨站时不带完整 Referer。路由自己设置过的（如工单附件的 CSP）保持不变
  app.addHook('onSend', async (_req, reply, payload) => {
    if (!reply.hasHeader('x-frame-options')) reply.header('x-frame-options', 'DENY');
    if (!reply.hasHeader('content-security-policy')) reply.header('content-security-policy', "frame-ancestors 'none'");
    if (!reply.hasHeader('x-content-type-options')) reply.header('x-content-type-options', 'nosniff');
    if (!reply.hasHeader('referrer-policy')) reply.header('referrer-policy', 'strict-origin-when-cross-origin');
    return payload;
  });

  app.setErrorHandler((err: FastifyError | Error, req, reply) => {
    if (err instanceof AppError) {
      return reply.status(err.statusCode).send({ error: err.code, message: err.message, details: err.details });
    }
    if (err instanceof ZodError) {
      // 校验消息使用消息键声明，在此按请求语言翻译；未声明的内置消息统一提示字段无效
      const translateIssue = (i: (typeof err.issues)[number]) =>
        isMessageKey(i.message) ? t(i.message) : t('err.invalidField', { field: i.path.join('.') || '-' });
      const first = err.issues[0];
      return reply.status(400).send({
        error: 'VALIDATION',
        message: first ? translateIssue(first) : t('err.validation'),
        details: err.issues.map((i) => ({ path: i.path.join('.'), message: translateIssue(i) })),
      });
    }
    if (err instanceof Prisma.PrismaClientKnownRequestError) {
      if (err.code === 'P2025') return reply.status(404).send({ error: 'NOT_FOUND', message: t('err.recordNotFound') });
      if (err.code === 'P2002') return reply.status(409).send({ error: 'CONFLICT', message: t('err.duplicate') });
      if (err.code === 'P2003') return reply.status(409).send({ error: 'CONFLICT', message: t('err.relationExists') });
    }
    if (err instanceof IncusError) {
      req.log.warn({ scope: 'INCUS', err }, '节点请求失败');
      return reply.status(502).send({ error: 'INCUS_ERROR', message: t('err.incus', { message: err.message }) });
    }
    const status = (err as FastifyError).statusCode;
    if (status === 429) return reply.status(429).send({ error: 'RATE_LIMITED', message: t('err.tooManyRequests') });
    if (status && status >= 400 && status < 500) {
      return reply.status(status).send({ error: (err as FastifyError).code ?? 'BAD_REQUEST', message: err.message });
    }
    req.log.error({ scope: 'HTTP', err }, '请求处理异常');
    return reply.status(500).send({ error: 'INTERNAL', message: t('err.internal') });
  });

  app.get('/api/health', async () => ({ ok: true }));

  await app.register(authRoutes);
  await app.register(passwordResetRoutes);
  await app.register(publicLegalRoutes);
  await app.register(settingsOperationsRoutes);
  await app.register(publicDocumentRoutes);
  await app.register(documentRoutes);
  await app.register(oauthRoutes);
  await app.register(passkeyRoutes);
  await app.register(vpcRoutes);
  await app.register(adminUserVpcRoutes);
  await app.register(tokenRoutes);
  await app.register(sshKeyRoutes);
  await app.register(marketRoutes);
  await app.register(ticketRoutes, { prefix: '/api/tickets' });
  await app.register(ticketRoutes, { prefix: '/api/admin/tickets', admin: true });
  await app.register(realnameRoutes);
  await app.register(agentRoutes);
  await app.register(paymentWebhookRoutes);
  await app.register(storeRoutes);
  await app.register(invoiceRoutes);
  await app.register(nightMarketRoutes);
  await app.register(adminNightMarketRoutes);
  await app.register(notificationRoutes);
  await app.register(instanceRoutes);
  await app.register(instanceDetailRoutes, { prefix: '/api/admin/instances', admin: true });
  await app.register(paymentRoutes);
  await app.register(adminNodeRoutes);
  await app.register(adminPingRoutes);
  await app.register(adminNodeOpsRoutes);
  await app.register(adminSiteRoutes);
  await app.register(adminPaymentRoutes);
  await app.register(adminBillingRoutes);
  await app.register(adminAffRoutes);
  await app.register(adminPromotionRoutes);
  await app.register(adminCatalogRoutes);
  await app.register(adminInstanceRoutes);
  await app.register(adminUserRoutes);
  await app.register(adminSystemRoutes);
  await app.register(adminThemeRoutes);
  await app.register(publicThemeRoutes);
  await app.register(adminSecurityRoutes);
  await app.register(adminRealnameRoutes);

  // 注册 sendFile 能力（不自动挂载 /* 通配路由，由下方主题与内置前端统一按区域分发）
  await app.register(fastifyStatic, { serve: false, dotfiles: 'deny', index: false });

  // 映射 /themes/:short/* 到对应主题解压根目录（供预览图、配置图标及主题静态资源访问）
  app.get('/themes/:short/*', async (req, reply) => {
    const { short, '*': subPath } = req.params as { short: string; '*': string };
    const disk = await resolveThemeStaticRoot(short);
    if (!disk) return reply.status(404).type('text/plain').send('Not Found');
    const hit = await resolveSafeStaticFile(disk.dir, subPath);
    if (!hit) return reply.status(404).type('text/plain').send('Not Found');
    return reply
      .header('x-frame-options', 'SAMEORIGIN')
      .header('content-security-policy', "frame-ancestors 'self'")
      .header('cache-control', hit.immutable ? 'public, max-age=31536000, immutable' : 'public, max-age=300')
      .type(hit.mimeType)
      .sendFile(hit.relPath, disk.dir);
  });

  // 紧急回退入口：当自定义主题接管了 /admin 但存在前端故障时，访问 /__builtin/admin/themes 可强制进入内置后台
  const enterBuiltinUi = async (req: { params: unknown }, reply: import('fastify').FastifyReply) => {
    const rawRest = ((req.params as { '*'?: string })['*'] ?? '').replace(/^\/+/, '');
    const target = `/${rawRest || 'admin/themes'}`.replace(/\/{2,}/g, '/');
    reply.setCookie(THEME_BUILTIN_COOKIE, '1', {
      path: '/',
      httpOnly: false,
      sameSite: 'lax',
      maxAge: 3600,
      secure: config.cookieSecure,
    });
    return reply.redirect(target.startsWith('//') ? '/admin/themes' : target);
  };
  app.get('/__builtin', enterBuiltinUi);
  app.get('/__builtin/*', enterBuiltinUi);

  // 托管自定义主题与内置前端构建产物（按主题声明的接管区域分发，并对 index.html 执行标题/描述/头尾注入）
  const webDist = config.webDist;
  const hasWebDist = () => !!(webDist && existsSync(resolve(webDist, 'index.html')));
  if (hasWebDist()) {
    app.log.debug({ scope: 'WEB', directory: webDist }, '前端静态资源已就绪');
  }

  app.setNotFoundHandler(async (req, reply) => {
    const qIndex = req.url.indexOf('?');
    const pathname = qIndex >= 0 ? req.url.slice(0, qIndex) : req.url;
    const search = qIndex >= 0 ? req.url.slice(qIndex + 1) : '';

    if (pathname === '/api' || pathname.startsWith('/api/') || (req.method !== 'GET' && req.method !== 'HEAD')) {
      return reply.status(404).send({ error: 'NOT_FOUND', message: t('err.routeNotFound') });
    }
    if (pathname === '/themes' || pathname.startsWith('/themes/')) {
      return reply.status(404).type('text/plain').send('Not Found');
    }

    let builtinBypass = req.cookies[THEME_BUILTIN_COOKIE] === '1';
    if (search.includes('__builtin=')) {
      const builtinParam = new URLSearchParams(search).get('__builtin');
      if (builtinParam === '1') {
        builtinBypass = true;
        reply.setCookie(THEME_BUILTIN_COOKIE, '1', { path: '/', httpOnly: false, sameSite: 'lax', maxAge: 3600, secure: config.cookieSecure });
      } else if (builtinParam === '0') {
        builtinBypass = false;
        reply.clearCookie(THEME_BUILTIN_COOKIE, { path: '/', httpOnly: false, sameSite: 'lax', secure: config.cookieSecure });
      }
    }

    const runtime = await getActiveThemeRuntime();
    const builtinReady = hasWebDist();
    const area = classifyThemeArea(pathname);

    // 收集当前启用的全部自定义主题静态目录（支持按区域绑定不同主题）
    const activeThemeDists: string[] = [];
    const seenDist = new Set<string>();
    const pushThemeDist = (short: string) => {
      if (short === DEFAULT_THEME_SHORT) return;
      const disk = runtime.installed.get(short);
      if (!disk) return;
      const distDir = resolve(disk.dir, 'dist');
      if (seenDist.has(distDir)) return;
      seenDist.add(distDir);
      activeThemeDists.push(distDir);
    };
    if (!builtinBypass) {
      pushThemeDist(runtime.short);
      for (const s of Object.values(runtime.areaThemes)) pushThemeDist(s);
    }

    // 带扩展名的请求按静态资源解析（排除直接访问 /index.html，确保模板替换生效）
    if (/\.[a-z0-9]+$/i.test(pathname) && pathname.toLowerCase() !== '/index.html') {
      const roots: string[] = [];
      const addRoot = (dir: string | null | undefined) => {
        if (dir && !roots.includes(dir)) roots.push(dir);
      };
      if (!builtinBypass && req.headers.referer) {
        try {
          const refPath = new URL(req.headers.referer).pathname;
          const refShort = resolveThemeForPath(refPath, runtime.areaRules);
          if (refShort !== DEFAULT_THEME_SHORT) {
            const refDisk = runtime.installed.get(refShort);
            if (refDisk) addRoot(resolve(refDisk.dir, 'dist'));
            for (const d of activeThemeDists) addRoot(d);
            if (builtinReady && webDist) addRoot(webDist);
          } else {
            if (builtinReady && webDist) addRoot(webDist);
            for (const d of activeThemeDists) addRoot(d);
          }
        } catch {
          for (const d of activeThemeDists) addRoot(d);
          if (builtinReady && webDist) addRoot(webDist);
        }
      } else {
        for (const d of activeThemeDists) addRoot(d);
        if (builtinReady && webDist) addRoot(webDist);
      }
      for (const rootDir of roots) {
        const hit = await resolveSafeStaticFile(rootDir, pathname);
        if (hit) {
          return reply
            .header('cache-control', hit.immutable ? 'public, max-age=31536000, immutable' : 'no-cache')
            .type(hit.mimeType)
            .sendFile(hit.relPath, rootDir);
        }
      }
      return reply.status(404).type('text/plain').send('Not Found');
    }

    // 页面导航路由：按路径所属区域与按区域分配规则决定返回对应主题入口 HTML 还是系统内置 index.html
    const targetShort = !builtinBypass ? resolveThemeForPath(pathname, runtime.areaRules) : DEFAULT_THEME_SHORT;
    const targetDisk = targetShort !== DEFAULT_THEME_SHORT ? runtime.installed.get(targetShort) ?? null : null;
    if (targetDisk) {
      const entryPath = resolveThemeAreaEntryPath(targetDisk, area);
      const html = await renderEntryHtml(entryPath, { area, themeShort: targetDisk.short });
      return reply.header('cache-control', 'no-cache').type('text/html; charset=utf-8').send(html);
    }
    if (builtinReady && webDist) {
      const html = await renderEntryHtml(resolve(webDist, 'index.html'), { area, themeShort: DEFAULT_THEME_SHORT });
      return reply.header('cache-control', 'no-cache').type('text/html; charset=utf-8').send(html);
    }
    return reply.status(404).send({ error: 'NOT_FOUND', message: t('err.routeNotFound') });
  });

  return app;
}

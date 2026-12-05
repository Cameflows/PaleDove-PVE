import type { FastifyInstance, FastifyRequest } from 'fastify';
import { z } from 'zod';
import {
  DEFAULT_THEME_SHORT,
  THEME_AREAS,
  THEME_BUILTIN_COOKIE,
  THEME_CUSTOM_HTML_LIMIT,
  THEME_MAX_ZIP_BYTES,
  THEME_SHORT_REGEX,
} from '../../shared/index.ts';
import { config } from '../../config.ts';
import { badRequest } from '../../lib/errors.ts';
import { adminGuard, logActivity, parse, requireAdmin } from '../../lib/http.ts';
import { t } from '../../i18n/index.ts';
import {
  activateTheme,
  deleteInstalledTheme,
  getAdminThemeSettings,
  getAdminThemesOverview,
  getPublicThemeInfo,
  getThemeRawPanelHtml,
  installThemeZip,
  saveAdminThemeSettings,
  saveAreaThemes,
  saveThemeCustomHtml,
} from '../../services/themes.ts';

const shortParam = z.object({
  short: z.union([z.literal(DEFAULT_THEME_SHORT), z.string().trim().regex(THEME_SHORT_REGEX)]),
});

async function readUploadedZipBuffer(req: FastifyRequest): Promise<{ fileName: string; buffer: Buffer }> {
  if (!req.isMultipart()) throw badRequest(t('theme.fileRequired'));
  let fileBuffer: Buffer | null = null;
  let fileName = 'theme.zip';

  try {
    for await (const part of req.parts({ limits: { fileSize: THEME_MAX_ZIP_BYTES, files: 1, fields: 5, parts: 6 } })) {
      if (part.type !== 'file') continue;
      if (!part.filename) {
        part.file.resume();
        continue;
      }
      fileName = part.filename.replace(/[\\/\x00-\x1f\x7f]/g, '_').slice(-128);
      if (!/\.zip$/i.test(fileName)) {
        part.file.resume();
        throw badRequest(t('theme.mustBeZip'));
      }
      const chunks: Buffer[] = [];
      let size = 0;
      for await (const chunk of part.file) {
        const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
        size += buf.length;
        if (size > THEME_MAX_ZIP_BYTES) throw badRequest(t('theme.zipTooLarge'));
        chunks.push(buf);
      }
      if (part.file.truncated) throw badRequest(t('theme.zipTooLarge'));
      fileBuffer = Buffer.concat(chunks);
    }
  } catch (err) {
    const code = (err as { code?: string }).code;
    if (code === 'FST_REQ_FILE_TOO_LARGE') throw badRequest(t('theme.zipTooLarge'));
    if (code === 'FST_FILES_LIMIT' || code === 'FST_PARTS_LIMIT') throw badRequest(t('theme.fileRequired'));
    throw err;
  }

  if (!fileBuffer || fileBuffer.length === 0) throw badRequest(t('theme.fileRequired'));
  return { fileName, buffer: fileBuffer };
}

export async function publicThemeRoutes(app: FastifyInstance) {
  app.get('/api/public/theme', async (req) => {
    const q = parse(
      z.object({
        short: z.union([z.literal(DEFAULT_THEME_SHORT), z.string().trim().regex(THEME_SHORT_REGEX)]).optional(),
        area: z.enum(THEME_AREAS).optional(),
      }),
      req.query ?? {},
    );
    const info = await getPublicThemeInfo(q);
    return {
      theme: info.theme,
      areas: info.areas,
      areaThemes: info.areaThemes,
      areaRules: info.areaRules,
      routes: info.routes,
      excludeRoutes: info.excludeRoutes,
      settings: info.settings,
      theme_settings: info.theme_settings,
    };
  });
}

export default async function adminThemeRoutes(app: FastifyInstance) {
  app.addHook('preHandler', adminGuard);

  app.get('/api/admin/themes', async () => getAdminThemesOverview());

  app.post('/api/admin/themes/upload', async (req) => {
    const admin = requireAdmin(req);
    const { fileName, buffer } = await readUploadedZipBuffer(req);
    const item = await installThemeZip(buffer);
    await logActivity(req, admin.id, 'admin.theme_upload', JSON.stringify({ short: item.short, version: item.version, fileName }));
    return item;
  });

  app.put('/api/admin/themes/active', async (req, reply) => {
    const admin = requireAdmin(req);
    const body = parse(
      z.object({
        short: z.union([z.literal(DEFAULT_THEME_SHORT), z.string().trim().regex(THEME_SHORT_REGEX)]),
        areasOverride: z.array(z.enum(THEME_AREAS)).min(1).max(4).nullable().optional(),
      }),
      req.body,
    );
    const result = await activateTheme(body.short, body.areasOverride);
    if (result.active === DEFAULT_THEME_SHORT && req.cookies[THEME_BUILTIN_COOKIE]) {
      reply.clearCookie(THEME_BUILTIN_COOKIE, { path: '/', httpOnly: false, sameSite: 'lax', secure: config.cookieSecure });
    }
    await logActivity(req, admin.id, 'admin.theme_activate', JSON.stringify(result));
    return result;
  });

  app.put('/api/admin/themes/areas', async (req, reply) => {
    const admin = requireAdmin(req);
    const themeRef = z.union([z.literal(DEFAULT_THEME_SHORT), z.string().trim().regex(THEME_SHORT_REGEX)]);
    const body = parse(
      z.object({
        areaThemes: z.object({
          public: themeRef.optional(),
          auth: themeRef.optional(),
          console: themeRef.optional(),
          admin: themeRef.optional(),
        }),
      }),
      req.body,
    );
    const result = await saveAreaThemes(body.areaThemes);
    if (result.active === DEFAULT_THEME_SHORT && req.cookies[THEME_BUILTIN_COOKIE]) {
      reply.clearCookie(THEME_BUILTIN_COOKIE, { path: '/', httpOnly: false, sameSite: 'lax', secure: config.cookieSecure });
    }
    await logActivity(req, admin.id, 'admin.theme_areas', JSON.stringify(result.areaThemes));
    return result;
  });

  app.put('/api/admin/themes/custom', async (req) => {
    const admin = requireAdmin(req);
    const body = parse(
      z.object({
        customTitle: z.string().trim().max(120).default(''),
        customDescription: z.string().trim().max(500).default(''),
        customCss: z.string().max(THEME_CUSTOM_HTML_LIMIT).default(''),
        customHead: z.string().max(THEME_CUSTOM_HTML_LIMIT).default(''),
        customBody: z.string().max(THEME_CUSTOM_HTML_LIMIT).default(''),
      }),
      req.body,
    );
    const saved = await saveThemeCustomHtml(body);
    await logActivity(req, admin.id, 'admin.theme_custom', JSON.stringify({
      customTitle: saved.customTitle,
      hasCss: saved.customCss.length > 0,
      hasHead: saved.customHead.length > 0,
      hasBody: saved.customBody.length > 0,
    }));
    return saved;
  });

  app.get('/api/admin/themes/:short/settings', async (req) => {
    const { short } = parse(shortParam, req.params);
    return getAdminThemeSettings(short);
  });

  const handleSaveThemeSettings = async (req: FastifyRequest, short: string) => {
    const admin = requireAdmin(req);
    const body = parse(z.record(z.string(), z.unknown()), req.body ?? {});
    const saved = await saveAdminThemeSettings(short, body);
    await logActivity(req, admin.id, 'admin.theme_settings', JSON.stringify({ short: saved.short }));
    return saved;
  };

  app.put('/api/admin/themes/:short/settings', async (req) => {
    const { short } = parse(shortParam, req.params);
    return handleSaveThemeSettings(req, short);
  });

  app.post('/api/admin/themes/:short/settings', async (req) => {
    const { short } = parse(shortParam, req.params);
    return handleSaveThemeSettings(req, short);
  });

  // 同时兼容 ?theme=<short> 风格的设置保存请求（便于自定义 raw 面板直接调用）
  app.post('/api/admin/theme/settings', async (req) => {
    const { theme } = parse(z.object({ theme: z.string().trim().regex(THEME_SHORT_REGEX) }), req.query);
    return handleSaveThemeSettings(req, theme);
  });

  // 托管 raw 类型的主题自定义后台配置 HTML（仅允许同源后台内嵌 iframe）
  app.get('/api/admin/themes/:short/raw', async (req, reply) => {
    const { short } = parse(shortParam, req.params);
    const html = await getThemeRawPanelHtml(short);
    return reply
      .header('x-frame-options', 'SAMEORIGIN')
      .header('content-security-policy', "frame-ancestors 'self'")
      .header('cache-control', 'no-cache')
      .type('text/html; charset=utf-8')
      .send(html);
  });

  app.delete('/api/admin/themes/:short', async (req) => {
    const admin = requireAdmin(req);
    const { short } = parse(shortParam, req.params);
    await deleteInstalledTheme(short);
    await logActivity(req, admin.id, 'admin.theme_delete', JSON.stringify({ short }));
    return { ok: true };
  });
}

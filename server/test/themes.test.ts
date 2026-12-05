import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { basename, dirname, resolve } from 'node:path';
import type { FastifyInstance } from 'fastify';
import {
  classifyThemeArea,
  normalizeThemeRedirectPath,
  resolveThemeForPath,
  resolveThemeText,
  themeCoversPath,
} from '../src/shared/index.ts';
import { createZipBuffer, crc32 } from '../src/lib/zip.ts';

function buildMultipartPayload(zipBuffer: Buffer, filename = 'theme.zip') {
  const boundary = '----PaleDoveThemeBoundary987654321';
  const head = Buffer.from(
    `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${filename}"\r\nContent-Type: application/zip\r\n\r\n`,
    'utf8',
  );
  const tail = Buffer.from(`\r\n--${boundary}--\r\n`, 'utf8');
  return {
    payload: Buffer.concat([head, zipBuffer, tail]),
    contentType: `multipart/form-data; boundary=${boundary}`,
  };
}

/** 构造一个带有 Unix 符号链接属性条目的恶意 ZIP 包 */
function buildSymlinkZip(): Buffer {
  const nameBuf = Buffer.from('evil-link', 'utf8');
  const targetBuf = Buffer.from('/etc/passwd', 'utf8');
  const crc = crc32(targetBuf);

  const loc = Buffer.alloc(30);
  loc.writeUInt32LE(0x04034b50, 0);
  loc.writeUInt16LE(20, 4);
  loc.writeUInt16LE(0, 8);
  loc.writeUInt32LE(crc, 14);
  loc.writeUInt32LE(targetBuf.length, 18);
  loc.writeUInt32LE(targetBuf.length, 22);
  loc.writeUInt16LE(nameBuf.length, 26);

  const cen = Buffer.alloc(46);
  cen.writeUInt32LE(0x02014b50, 0);
  cen.writeUInt16LE(20, 4);
  cen.writeUInt16LE(20, 6);
  cen.writeUInt16LE(0, 10);
  cen.writeUInt32LE(crc, 16);
  cen.writeUInt32LE(targetBuf.length, 20);
  cen.writeUInt32LE(targetBuf.length, 24);
  cen.writeUInt16LE(nameBuf.length, 28);
  cen.writeUInt32LE((0o120777 << 16) >>> 0, 38); // S_IFLNK
  cen.writeUInt32LE(0, 42);

  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(1, 8);
  eocd.writeUInt16LE(1, 10);
  eocd.writeUInt32LE(cen.length + nameBuf.length, 12);
  eocd.writeUInt32LE(loc.length + nameBuf.length + targetBuf.length, 16);

  return Buffer.concat([loc, nameBuf, targetBuf, cen, nameBuf, eocd]);
}

describe('theme shared helpers', () => {
  it('resolves localized text with Komari-compatible fallback order', () => {
    const text = { 'zh-CN': '极光主题', en: 'Aurora Theme' };
    expect(resolveThemeText(text, 'zh-CN')).toBe('极光主题');
    expect(resolveThemeText(text, 'zh_cn')).toBe('极光主题');
    expect(resolveThemeText(text, 'zh-TW')).toBe('极光主题');
    expect(resolveThemeText(text, 'en-US')).toBe('Aurora Theme');
    expect(resolveThemeText(text, 'ja-JP')).toBe('极光主题');
    expect(resolveThemeText('Plain String', 'en')).toBe('Plain String');
  });

  it('validates and normalizes redirect relative paths strictly', () => {
    expect(normalizeThemeRedirectPath('settings/site')).toBe('/settings/site');
    expect(normalizeThemeRedirectPath('../settings?tab=ui#top')).toBe('/settings?tab=ui#top');
    expect(normalizeThemeRedirectPath('settings', '/sub/')).toBe('/sub/settings');
    expect(normalizeThemeRedirectPath('https://evil.example/phish')).toBeNull();
    expect(normalizeThemeRedirectPath('//evil.example/phish')).toBeNull();
    expect(normalizeThemeRedirectPath('javascript:alert(1)')).toBeNull();
    expect(normalizeThemeRedirectPath('foo/../bar')).toBeNull();
    expect(normalizeThemeRedirectPath('foo\\bar')).toBeNull();
  });

  it('classifies public, auth, console and admin areas accurately', () => {
    expect(classifyThemeArea('/')).toBe('public');
    expect(classifyThemeArea('/store')).toBe('public');
    expect(classifyThemeArea('/login')).toBe('auth');
    expect(classifyThemeArea('/register')).toBe('auth');
    expect(classifyThemeArea('/forgot-password')).toBe('auth');
    expect(classifyThemeArea('/console/instances')).toBe('console');
    expect(classifyThemeArea('/instances')).toBe('console');
    expect(classifyThemeArea('/admin')).toBe('admin');
    expect(classifyThemeArea('/admin/themes')).toBe('admin');

    expect(themeCoversPath('/api/public/config', ['public', 'auth', 'console', 'admin'])).toBe(false);
    expect(themeCoversPath('/themes/Aurora/preview.png', ['public', 'auth', 'console', 'admin'])).toBe(false);
    expect(themeCoversPath('/__builtin/admin/themes', ['public', 'auth', 'console', 'admin'])).toBe(false);
    expect(themeCoversPath('/login', ['public'])).toBe(false);
    expect(themeCoversPath('/login', ['public', 'auth'])).toBe(true);
    expect(themeCoversPath('/admin/themes', ['public', 'auth', 'console'])).toBe(false);
    expect(themeCoversPath('/admin/themes', ['public', 'auth', 'console', 'admin'])).toBe(true);
    expect(themeCoversPath('/console/terminal', ['public', 'auth', 'console'], undefined, ['/console/terminal'])).toBe(false);

    const rules = {
      public: { theme: 'Storefront', routes: [], excludeRoutes: [] },
      auth: { theme: 'default', routes: [], excludeRoutes: [] },
      console: { theme: 'ConsolePro', routes: [], excludeRoutes: ['/console/terminal'] },
      admin: { theme: 'AdminPro', routes: [], excludeRoutes: [] },
    };
    expect(resolveThemeForPath('/', rules)).toBe('Storefront');
    expect(resolveThemeForPath('/market', rules)).toBe('Storefront');
    expect(resolveThemeForPath('/login', rules)).toBe('default');
    expect(resolveThemeForPath('/console/dashboard', rules)).toBe('ConsolePro');
    expect(resolveThemeForPath('/console/terminal', rules)).toBe('default');
    expect(resolveThemeForPath('/admin/themes', rules)).toBe('AdminPro');
    expect(resolveThemeForPath('/api/public/market', rules)).toBe('default');
  });
});

describe('theme management, ZIP installation, managed settings and area routing', () => {
  let app: FastifyInstance;
  let db: typeof import('../src/lib/prisma.ts').prisma;
  let settings: typeof import('../src/lib/settings.ts');
  let directory: string;
  let webDistDir: string;
  let themeDir: string;
  let adminCookie: string;
  let userCookie: string;
  let productId: number;
  let plan1Id: number;
  let plan2Id: number;

  const request = (
    method: 'GET' | 'POST' | 'PUT' | 'DELETE',
    url: string,
    payload?: unknown,
    cookie = adminCookie,
    extraHeaders?: Record<string, string>,
  ) =>
    app.inject({
      method,
      url,
      payload: payload as string | Buffer | object | undefined,
      headers: {
        ...(cookie ? { cookie } : {}),
        'x-requested-with': 'XMLHttpRequest',
        ...extraHeaders,
      },
    });

  const uploadZip = (zipBuffer: Buffer, filename = 'theme.zip', cookie = adminCookie) => {
    const { payload, contentType } = buildMultipartPayload(zipBuffer, filename);
    return request('POST', '/api/admin/themes/upload', payload, cookie, { 'content-type': contentType });
  };

  beforeAll(async () => {
    directory = mkdtempSync(resolve(tmpdir(), 'paledove-themes-test-'));
    webDistDir = resolve(directory, 'web-dist');
    themeDir = resolve(directory, 'themes');
    mkdirSync(resolve(webDistDir, 'static', 'js'), { recursive: true });
    writeFileSync(
      resolve(webDistDir, 'index.html'),
      '<!doctype html><html><head><title>PaleDove</title><meta name="description" content="PaleDove Cloud Panel" /></head><body><div id="builtin-root">BUILTIN_APP</div><script src="/static/js/app.1a2b3c4d.js"></script></body></html>',
    );
    writeFileSync(resolve(webDistDir, 'static', 'js', 'app.1a2b3c4d.js'), 'console.log("builtin");');
    writeFileSync(resolve(webDistDir, 'logo.png'), 'BUILTIN_LOGO');

    Object.assign(process.env, {
      NODE_ENV: 'test',
      DATABASE_URL: `file:${resolve(directory, 'test.db')}`,
      REDIS_URL: 'memory://',
      APP_SECRET: 'test-themes-secret-123456789012345',
      WEB_DIST: webDistDir,
      THEME_DIR: themeDir,
      LOG_LEVEL: 'error',
      COOKIE_SECURE: 'false',
    });

    const require = createRequire(realpathSync(resolve('node_modules/@prisma/adapter-better-sqlite3/package.json')));
    const Database = require('better-sqlite3');
    new Database(resolve(directory, 'test.db')).close();
    execFileSync(process.execPath, [resolve('node_modules/prisma/build/index.js'), 'db', 'push', '--config', 'prisma.sqlite.config.ts'], {
      env: process.env,
      stdio: 'pipe',
    });

    db = (await import('../src/lib/prisma.ts')).prisma;
    settings = await import('../src/lib/settings.ts');
    const password = 'theme-test-password-123';
    const passwordHash = await (await import('../src/lib/crypto.ts')).hashPassword(password);
    for (const [username, role] of [['theme-admin', 'ADMIN'], ['theme-user', 'USER']] as const) {
      await db.user.create({ data: { username, email: `${username}@example.test`, role, passwordHash, emailVerifiedAt: new Date() } });
    }
    productId = (await db.product.create({ data: { name: 'Tokyo Cloud' } })).id;
    plan1Id = (await db.plan.create({ data: { productId, name: 'Starter KVM', type: 'KVM_IPV4', cpu: 2, memory: 2048, disk: 40, bandwidthIn: 500, bandwidthOut: 500, priceMonthly: 29 } })).id;
    plan2Id = (await db.plan.create({ data: { productId, name: 'Pro KVM', type: 'KVM_IPV4', cpu: 4, memory: 4096, disk: 80, bandwidthIn: 1000, bandwidthOut: 1000, priceMonthly: 59 } })).id;

    app = await (await import('../src/app.ts')).buildApp();
    for (const account of ['theme-admin', 'theme-user']) {
      const res = await request('POST', '/api/auth/login', { account, password }, '');
      expect(res.statusCode, res.body).toBe(200);
      const ck = res.cookies.map((c) => `${c.name}=${c.value}`).join('; ');
      if (account === 'theme-admin') adminCookie = ck;
      else userCookie = ck;
    }
  }, 60_000);

  beforeEach(async () => {
    await settings.setSetting('themes', structuredClone(settings.settingDefaults.themes));
    await db.plan.updateMany({ data: { enabled: true } });
    rmSync(themeDir, { recursive: true, force: true });
    const { invalidateThemeDiskCache } = await import('../src/services/themes.ts');
    invalidateThemeDiskCache();
  });

  afterAll(async () => {
    await app?.close();
    await db?.$disconnect();
    if (directory && dirname(directory) === resolve(tmpdir()) && basename(directory).startsWith('paledove-themes-test-')) {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it('restricts all admin theme endpoints to administrators', async () => {
    for (const [method, url] of [
      ['GET', '/api/admin/themes'],
      ['PUT', '/api/admin/themes/active'],
      ['PUT', '/api/admin/themes/custom'],
    ] as const) {
      expect((await request(method, url, {}, '')).statusCode).toBe(401);
      expect((await request(method, url, {}, userCookie)).statusCode).toBe(403);
    }
    const pub = (await request('GET', '/api/public/config', undefined, '')).json();
    expect(pub.theme).toBe('default');
    expect(pub.themeSettings).toEqual({});
  });

  it('rejects invalid ZIP packages, missing dist/index.html, reserved short names, path traversal and symlinks', async () => {
    // 损坏的压缩包
    expect((await uploadZip(Buffer.from('not-a-zip-file'))).statusCode).toBe(400);

    // 保留标识 default（大小写不敏感）
    const defaultShortZip = createZipBuffer([
      { path: 'paledove-theme.json', data: JSON.stringify({ name: 'Bad', short: 'Default' }) },
      { path: 'dist/index.html', data: '<html></html>' },
    ]);
    expect((await uploadZip(defaultShortZip)).statusCode).toBe(400);

    // 缺少编译产物 dist/index.html（源码包）
    const sourceOnlyZip = createZipBuffer([
      { path: 'paledove-theme.json', data: JSON.stringify({ name: 'SourceRepo', short: 'SourceRepo' }) },
      { path: 'src/main.tsx', data: 'export default 1;' },
    ]);
    expect((await uploadZip(sourceOnlyZip)).statusCode).toBe(400);

    // 路径穿越 ..
    const traversalZip = createZipBuffer([
      { path: '../escape.txt', data: 'bad' },
      { path: 'paledove-theme.json', data: JSON.stringify({ name: 'Escape', short: 'Escape' }) },
      { path: 'dist/index.html', data: '<html></html>' },
    ]);
    expect((await uploadZip(traversalZip)).statusCode).toBe(400);

    // 符号链接条目
    expect((await uploadZip(buildSymlinkZip())).statusCode).toBe(400);
  });

  it('packs and installs the official docs/theme-starter scaffold and serves its preview and SPA pages', async () => {
    const outZip = resolve(directory, 'aurora-starter.zip');
    execFileSync(process.execPath, [resolve('../docs/theme-starter/scripts/pack.mjs'), outZip], { stdio: 'pipe' });
    const uploaded = await uploadZip(readFileSync(outZip), 'aurora-starter.zip');
    expect(uploaded.statusCode, uploaded.body).toBe(200);
    const dto = uploaded.json();
    expect(dto.short).toBe('AuroraStarter');
    expect(dto.areas).toEqual(['public', 'auth', 'console', 'admin']);
    expect(dto.previewUrl).toContain('/themes/AuroraStarter/preview.svg');

    // 预览图未启用时也可访问，方便后台列表展示
    const previewRes = await request('GET', '/themes/AuroraStarter/preview.svg', undefined, '');
    expect(previewRes.statusCode).toBe(200);
    expect(previewRes.headers['content-type']).toContain('image/svg+xml');

    // 默认按清单声明接管公开前台（含主页、交易市场）、认证页、用户控制台与管理后台
    expect((await request('PUT', '/api/admin/themes/active', { short: 'AuroraStarter' })).statusCode).toBe(200);
    for (const path of ['/', '/market', '/login', '/register', '/console/dashboard', '/admin/themes']) {
      const res = await request('GET', path, undefined, '');
      expect(res.statusCode, path).toBe(200);
      expect(res.body, path).toContain('aurora-app');
    }

    // 通过 areasOverride 仅接管公开前台与认证页时，/console 与 /admin 仍保留系统内置界面
    expect((await request('PUT', '/api/admin/themes/active', { short: 'AuroraStarter', areasOverride: ['public', 'auth'] })).statusCode).toBe(200);
    expect((await request('GET', '/', undefined, '')).body).toContain('aurora-app');
    expect((await request('GET', '/market', undefined, '')).body).toContain('aurora-app');
    expect((await request('GET', '/login', undefined, '')).body).toContain('aurora-app');
    expect((await request('GET', '/console/dashboard', undefined, '')).body).toContain('BUILTIN_APP');
    expect((await request('GET', '/admin/themes', undefined, '')).body).toContain('BUILTIN_APP');
  });

  it('supports theme.json, unwraps a single root folder, merges managed defaults, filters disabled plans and preserves config on upgrade', async () => {
    const zipV1 = createZipBuffer([
      {
        path: 'wrapped-folder/theme.json',
        data: JSON.stringify({
          name: { 'zh-CN': '测试托管主题', en: 'Managed Demo' },
          short: 'ManagedDemo',
          version: '1.0.0',
          configuration: {
            type: 'managed',
            data: [
              { type: 'title', name: '基础' },
              { key: 'headline', name: '标语', type: 'string', default: 'Default Headline', required: true },
              { key: 'mode', name: '布局', type: 'select', options: 'cards,table' },
              { key: 'cols', name: '列数', type: 'number', default: 3 },
              { key: 'showBadge', name: '徽章', type: 'switch', default: true },
              { key: 'featuredPlans', name: '精选套餐', type: 'plans', default: '[]' },
            ],
          },
        }),
      },
      { path: 'wrapped-folder/dist/index.html', data: '<!doctype html><html><head><title>PaleDove</title></head><body>DEMO_V1</body></html>' },
    ]);

    const up1 = await uploadZip(zipV1);
    expect(up1.statusCode, up1.body).toBe(200);
    expect(up1.json().manifestFile).toBe('theme.json');

    await request('PUT', '/api/admin/themes/active', { short: 'ManagedDemo' });
    const initialPub = (await request('GET', '/api/public/config', undefined, '')).json();
    expect(initialPub.theme).toBe('ManagedDemo');
    expect(initialPub.themeSettings).toEqual({
      headline: 'Default Headline',
      mode: 'cards',
      cols: 3,
      showBadge: true,
      featuredPlans: [],
    });

    // 保存自定义值（选择器字段传 JSON 字符串，公开接口解码为数组）
    const saveRes = await request('POST', '/api/admin/theme/settings?theme=ManagedDemo', {
      headline: 'Summer Cloud Sale',
      mode: 'table',
      cols: 4,
      showBadge: false,
      featuredPlans: JSON.stringify([plan1Id, plan2Id, 999999]),
    });
    expect(saveRes.statusCode, saveRes.body).toBe(200);
    expect(saveRes.json().values.featuredPlans).toBe(JSON.stringify([plan1Id, plan2Id]));
    expect(saveRes.json().publicValues.featuredPlans).toEqual([plan1Id, plan2Id]);

    // 停用套餐 2 后，公开接口自动过滤已停用的套餐 ID
    await db.plan.update({ where: { id: plan2Id }, data: { enabled: false } });
    const filteredTheme = (await request('GET', '/api/public/theme', undefined, '')).json();
    expect(filteredTheme.settings.featuredPlans).toEqual([plan1Id]);
    expect(filteredTheme.theme_settings.headline).toBe('Summer Cloud Sale');

    // 上传 1.1.0 新版本覆盖升级，原有配置不丢失
    const zipV2 = createZipBuffer([
      {
        path: 'paledove-theme.json',
        data: JSON.stringify({
          name: 'Managed Demo',
          short: 'ManagedDemo',
          version: '1.1.0',
          configuration: {
            type: 'managed',
            data: [
              { key: 'headline', name: '标语', type: 'string', default: 'Default Headline', required: true },
              { key: 'newTag', name: '新字段', type: 'string', default: 'NewDefault' },
            ],
          },
        }),
      },
      { path: 'dist/index.html', data: '<!doctype html><html><head><title>PaleDove</title></head><body>DEMO_V2</body></html>' },
    ]);
    expect((await uploadZip(zipV2)).statusCode).toBe(200);
    const upgradedPub = (await request('GET', '/api/public/config', undefined, '')).json();
    expect(upgradedPub.themeSettings).toEqual({
      headline: 'Summer Cloud Sale',
      newTag: 'NewDefault',
    });
    expect((await request('GET', '/', undefined, '')).body).toContain('DEMO_V2');
  });

  it('supports full-panel takeover including /admin, emergency /__builtin recovery, raw config panels and HTML injection', async () => {
    const fullZip = createZipBuffer([
      {
        path: 'paledove-theme.json',
        data: JSON.stringify({
          name: 'Full Panel Theme',
          short: 'FullPanel',
          version: '2.0.0',
          areas: ['public', 'console', 'admin'],
          configuration: {
            type: 'raw',
            name: 'Custom Raw Panel',
            data: '<!doctype html><html><body><h1>RAW_CONFIG_PANEL</h1></body></html>',
          },
        }),
      },
      {
        path: 'dist/index.html',
        data: '<!doctype html><html><head><title>PaleDove</title><meta name="description" content="PaleDove Cloud Panel" /></head><body>FULL_CUSTOM_THEME</body></html>',
      },
      { path: 'dist/logo.png', data: 'CUSTOM_THEME_LOGO' },
    ]);

    expect((await uploadZip(fullZip)).statusCode).toBe(200);
    expect((await request('PUT', '/api/admin/themes/active', { short: 'FullPanel' })).statusCode).toBe(200);

    // Raw 面板接口仅管理员可读取，且允许同源嵌入
    const rawPanel = await request('GET', '/api/admin/themes/FullPanel/raw');
    expect(rawPanel.statusCode).toBe(200);
    expect(rawPanel.headers['x-frame-options']).toBe('SAMEORIGIN');
    expect(rawPanel.body).toContain('RAW_CONFIG_PANEL');

    // 配置全局标题、描述与头尾代码注入
    expect(
      (
        await request('PUT', '/api/admin/themes/custom', {
          customTitle: 'Acme <Cloud>',
          customDescription: 'Fast NVMe VPS & LXC',
          customHead: '<style>.custom-inject{color:red}</style>',
          customBody: '<script>window.__CUSTOM_BODY__=1;</script>',
        })
      ).statusCode,
    ).toBe(200);

    // /admin 已被主题接管，且模板替换与注入全部生效
    const themedAdmin = await request('GET', '/admin/themes', undefined, '');
    expect(themedAdmin.statusCode).toBe(200);
    expect(themedAdmin.body).toContain('FULL_CUSTOM_THEME');
    expect(themedAdmin.body).toContain('<title>Acme &lt;Cloud&gt;</title>');
    expect(themedAdmin.body).toContain('content="Fast NVMe VPS &amp; LXC"');
    expect(themedAdmin.body).toContain('<style>.custom-inject{color:red}</style>\n</head>');
    expect(themedAdmin.body).toContain('<script>window.__CUSTOM_BODY__=1;</script>\n</body>');

    // 紧急恢复入口 /__builtin/admin/themes 种下回退 Cookie 并重定向到内置后台
    const rescueRedirect = await request('GET', '/__builtin/admin/themes', undefined, '');
    expect(rescueRedirect.statusCode).toBe(302);
    expect(rescueRedirect.headers.location).toBe('/admin/themes');
    const rescueCookie = rescueRedirect.cookies.map((c) => `${c.name}=${c.value}`).join('; ');

    const builtinAdmin = await request('GET', '/admin/themes', undefined, rescueCookie);
    expect(builtinAdmin.statusCode).toBe(200);
    expect(builtinAdmin.body).toContain('BUILTIN_APP');
    // 全局头尾注入对系统内置主题同样生效
    expect(builtinAdmin.body).toContain('<title>Acme &lt;Cloud&gt;</title>');
    expect(builtinAdmin.body).toContain('<style>.custom-inject{color:red}</style>');

    // 启用中的主题与默认主题不可直接删除；切回 default 后可正常卸载
    expect((await request('DELETE', '/api/admin/themes/default')).statusCode).toBe(400);
    expect((await request('DELETE', '/api/admin/themes/FullPanel')).statusCode).toBe(409);

    expect((await request('PUT', '/api/admin/themes/active', { short: 'default' })).statusCode).toBe(200);
    expect((await request('DELETE', '/api/admin/themes/FullPanel')).statusCode).toBe(200);
    expect((await request('GET', '/themes/FullPanel/dist/logo.png', undefined, '')).statusCode).toBe(404);
  });

  it('supports per-area theme assignment, multi-entry HTML per area, area-scoped public theme settings and customCss injection', async () => {
    const storeZip = createZipBuffer([
      {
        path: 'paledove-theme.json',
        data: JSON.stringify({
          name: 'Storefront Theme',
          short: 'StoreTheme',
          version: '1.0.0',
          areas: ['public'],
          configuration: {
            type: 'managed',
            data: [{ key: 'heroStyle', name: 'Hero Style', type: 'select', options: 'centered,split', default: 'split' }],
          },
        }),
      },
      { path: 'dist/index.html', data: '<!doctype html><html><head><title>PaleDove</title></head><body>STORE_THEME_HTML</body></html>' },
    ]);

    const consoleAdminZip = createZipBuffer([
      {
        path: 'paledove-theme.json',
        data: JSON.stringify({
          name: 'Console & Admin Theme',
          short: 'PanelTheme',
          version: '1.0.0',
          areas: ['console', 'admin'],
          entries: {
            console: 'dist/console.html',
            admin: 'dist/admin.html',
          },
          configuration: {
            type: 'managed',
            data: [{ key: 'adminTag', name: 'Admin Tag', type: 'string', default: 'OPS' }],
          },
        }),
      },
      { path: 'dist/index.html', data: '<!doctype html><html><head><title>PaleDove</title></head><body>PANEL_DEFAULT_HTML</body></html>' },
      { path: 'dist/console.html', data: '<!doctype html><html><head><title>PaleDove</title></head><body>CUSTOM_CONSOLE_ENTRY</body></html>' },
      { path: 'dist/admin.html', data: '<!doctype html><html><head><title>PaleDove</title></head><body>CUSTOM_ADMIN_ENTRY</body></html>' },
    ]);

    expect((await uploadZip(storeZip)).statusCode).toBe(200);
    expect((await uploadZip(consoleAdminZip)).statusCode).toBe(200);

    // 按区域独立分配：public -> StoreTheme，auth -> default，console/admin -> PanelTheme
    const assignRes = await request('PUT', '/api/admin/themes/areas', {
      areaThemes: { public: 'StoreTheme', auth: 'default', console: 'PanelTheme', admin: 'PanelTheme' },
    });
    expect(assignRes.statusCode, assignRes.body).toBe(200);
    expect(assignRes.json().areaThemes).toEqual({
      public: 'StoreTheme',
      auth: 'default',
      console: 'PanelTheme',
      admin: 'PanelTheme',
    });

    // 保存全局 customCss 并验证防标签逃逸
    expect(
      (
        await request('PUT', '/api/admin/themes/custom', {
          customTitle: '',
          customDescription: '',
          customCss: ':root[data-pd-area="public"] .pd-home-hero { padding: 12px; } /* </style> */',
          customHead: '',
          customBody: '',
        })
      ).statusCode,
    ).toBe(200);

    // 分别验证四大区域路由与多入口 HTML 分发 + data-pd-area / data-pd-theme / customCss 注入
    const homeRes = await request('GET', '/', undefined, '');
    expect(homeRes.body).toContain('STORE_THEME_HTML');
    expect(homeRes.body).toContain('data-pd-area="public"');
    expect(homeRes.body).toContain('data-pd-theme="StoreTheme"');
    expect(homeRes.body).toContain('<style id="pd-custom-css">');
    expect(homeRes.body).toContain('<\\/style>');

    const marketRes = await request('GET', '/market', undefined, '');
    expect(marketRes.body).toContain('STORE_THEME_HTML');
    expect(marketRes.body).toContain('data-pd-area="public"');

    const loginRes = await request('GET', '/login', undefined, '');
    expect(loginRes.body).toContain('BUILTIN_APP');
    expect(loginRes.body).toContain('data-pd-area="auth"');
    expect(loginRes.body).toContain('data-pd-theme="default"');

    const consoleRes = await request('GET', '/console/dashboard', undefined, '');
    expect(consoleRes.body).toContain('CUSTOM_CONSOLE_ENTRY');
    expect(consoleRes.body).toContain('data-pd-area="console"');
    expect(consoleRes.body).toContain('data-pd-theme="PanelTheme"');

    const adminRes = await request('GET', '/admin/themes', undefined, '');
    expect(adminRes.body).toContain('CUSTOM_ADMIN_ENTRY');
    expect(adminRes.body).toContain('data-pd-area="admin"');
    expect(adminRes.body).toContain('data-pd-theme="PanelTheme"');

    // /api/public/theme 支持按 short 或 area 分别获取对应主题配置
    const pubStore = (await request('GET', '/api/public/theme?short=StoreTheme', undefined, '')).json();
    expect(pubStore.settings).toEqual({ heroStyle: 'split' });
    const pubConsole = (await request('GET', '/api/public/theme?area=console', undefined, '')).json();
    expect(pubConsole.theme).toBe('PanelTheme');
    expect(pubConsole.settings).toEqual({ adminTag: 'OPS' });

    // 被任意区域引用的主题都不能卸载
    expect((await request('DELETE', '/api/admin/themes/StoreTheme')).statusCode).toBe(409);
    expect((await request('DELETE', '/api/admin/themes/PanelTheme')).statusCode).toBe(409);

    // 全部切回 default 后可正常卸载
    expect(
      (
        await request('PUT', '/api/admin/themes/areas', {
          areaThemes: { public: 'default', auth: 'default', console: 'default', admin: 'default' },
        })
      ).statusCode,
    ).toBe(200);
    expect((await request('DELETE', '/api/admin/themes/StoreTheme')).statusCode).toBe(200);
    expect((await request('DELETE', '/api/admin/themes/PanelTheme')).statusCode).toBe(200);
  });
});

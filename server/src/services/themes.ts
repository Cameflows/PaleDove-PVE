import { randomBytes } from 'node:crypto';
import { existsSync } from 'node:fs';
import { lstat, mkdir, readdir, readFile, rename, rm } from 'node:fs/promises';
import { extname, resolve, sep } from 'node:path';
import { z } from 'zod';
import {
  DEFAULT_THEME_AREAS,
  DEFAULT_THEME_SHORT,
  defaultManagedFieldValue,
  isThemeResourceField,
  normalizeThemeRedirectPath,
  parseThemeResourceIds,
  parseThemeSelectOptions,
  THEME_AREAS,
  THEME_CONFIG_TYPES,
  THEME_CUSTOM_HTML_LIMIT,
  THEME_MANAGED_FIELD_TYPES,
  THEME_MANIFEST_FILES,
  THEME_SHORT_REGEX,
  type AdminThemeSettingsDTO,
  type AdminThemesDTO,
  type PublicThemeDTO,
  type ThemeArea,
  type ThemeAreaRouteRule,
  type ThemeConfiguration,
  type ThemeI18nText,
  type ThemeItemDTO,
  type ThemeManagedField,
  type ThemeManifest,
} from '../shared/index.ts';
import { config } from '../config.ts';
import { badRequest, conflict, notFound } from '../lib/errors.ts';
import { prisma } from '../lib/prisma.ts';
import { subscribe } from '../lib/redis.ts';
import { getSetting, getSettings, setSetting } from '../lib/settings.ts';
import { parseZipBuffer, unwrapSingleRootFolder, writeZipEntries } from '../lib/zip.ts';
import { t } from '../i18n/index.ts';

const MIME_BY_EXT: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.htm': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.webmanifest': 'application/manifest+json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.webp': 'image/webp',
  '.avif': 'image/avif',
  '.ico': 'image/x-icon',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.ttf': 'font/ttf',
  '.otf': 'font/otf',
  '.txt': 'text/plain; charset=utf-8',
  '.xml': 'application/xml; charset=utf-8',
  '.wasm': 'application/wasm',
  '.map': 'application/json; charset=utf-8',
  '.mp4': 'video/mp4',
  '.webm': 'video/webm',
};

const i18nTextRequired = z.union([
  z.string().trim().min(1),
  z.record(z.string(), z.string()).refine((obj) => Object.values(obj).some((v) => v.trim().length > 0)),
]);

const i18nTextOptional = z.union([
  z.string(),
  z.record(z.string(), z.string()),
]);

const routePatternSchema = z
  .string()
  .trim()
  .min(1)
  .max(128)
  .refine((p) => p.startsWith('/') && !p.startsWith('//') && !/[\\\u0000-\u001f\u007f]/.test(p) && !p.split('/').includes('..'));

const managedFieldSchema = z.object({
  key: z.string().trim().min(1).max(64).regex(/^[A-Za-z0-9_.-]+$/).optional(),
  name: i18nTextRequired,
  type: z.enum(THEME_MANAGED_FIELD_TYPES),
  options: z.string().max(2000).optional(),
  default: z.unknown().optional(),
  required: z.boolean().optional(),
  help: i18nTextOptional.optional(),
});

const configurationSchema = z.object({
  type: z.enum(THEME_CONFIG_TYPES).optional(),
  icon: z.string().trim().max(512).optional(),
  name: i18nTextOptional.optional(),
  data: z.union([z.array(managedFieldSchema).max(200), z.string().max(500_000), z.null()]).optional(),
});

const entryPathSchema = z
  .string()
  .trim()
  .min(1)
  .max(256)
  .refine((p) => {
    const clean = p.replace(/\\/g, '/').replace(/^\.\//, '').replace(/^\/+/, '');
    const parts = clean.split('/');
    return (
      clean.startsWith('dist/')
      && /\.html?$/i.test(clean)
      && !clean.includes('\0')
      && !parts.some((seg) => !seg || seg === '.' || seg === '..')
    );
  });

const manifestSchema = z.object({
  name: i18nTextRequired,
  short: z
    .string()
    .trim()
    .regex(THEME_SHORT_REGEX)
    .refine((v) => v.toLowerCase() !== DEFAULT_THEME_SHORT),
  description: i18nTextOptional.optional(),
  version: z.string().trim().max(64).optional(),
  author: i18nTextOptional.optional(),
  url: z
    .union([
      z.literal(''),
      z.url({ protocol: /^https?$/ }),
    ])
    .optional(),
  preview: z.string().trim().max(256).optional(),
  areas: z.array(z.enum(THEME_AREAS)).min(1).max(4).optional(),
  routes: z.array(routePatternSchema).max(50).optional(),
  excludeRoutes: z.array(routePatternSchema).max(50).optional(),
  entries: z
    .object({
      public: entryPathSchema.optional(),
      auth: entryPathSchema.optional(),
      console: entryPathSchema.optional(),
      admin: entryPathSchema.optional(),
    })
    .optional(),
  configuration: configurationSchema.optional(),
});

export interface InstalledThemeDisk {
  short: string;
  dir: string;
  manifestFile: string;
  manifest: ThemeManifest;
  updatedAt: string;
}

let installedCache: { items: Map<string, InstalledThemeDisk>; at: number } | null = null;
const DISK_CACHE_TTL = 15_000;

subscribe('paledove:settings-changed', (key) => {
  if (key === 'themes') installedCache = null;
});

export function invalidateThemeDiskCache(): void {
  installedCache = null;
}

function normalizeRelativeAssetPath(raw: string | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim().replace(/\\/g, '/').replace(/^\.\//, '').replace(/^\/+/, '');
  if (!trimmed || trimmed.includes('\0')) return null;
  const parts = trimmed.split('/');
  if (parts.some((p) => !p || p === '.' || p === '..')) return null;
  return parts.join('/');
}

function normalizeConfiguration(short: string, cfg: ThemeConfiguration | undefined): ThemeConfiguration | null {
  if (!cfg || typeof cfg !== 'object') return null;
  const type = cfg.type ?? 'managed';
  if (type === 'raw') {
    if (typeof cfg.data !== 'string' || !cfg.data.trim()) return null;
    return { type: 'raw', icon: cfg.icon, name: cfg.name, data: cfg.data };
  }
  if (type === 'redirect') {
    const target = normalizeThemeRedirectPath(cfg.data);
    if (!target) return null;
    return { type: 'redirect', icon: cfg.icon, name: cfg.name, data: target };
  }
  const list = Array.isArray(cfg.data) ? cfg.data : [];
  const validFields: ThemeManagedField[] = [];
  const seenKeys = new Set<string>();
  for (const field of list) {
    if (!field || typeof field !== 'object') continue;
    if (field.type === 'title' || field.type === 'textbox') {
      validFields.push({ type: field.type, name: field.name, help: field.help });
      continue;
    }
    if (!field.key || seenKeys.has(field.key)) continue;
    if (field.type === 'select' && parseThemeSelectOptions(field.options).length === 0) continue;
    seenKeys.add(field.key);
    validFields.push(field);
  }
  if (!validFields.length && cfg.data === undefined) return null;
  // 若 icon 是主题内相对路径（不以 / 或 http 开头），补全为 /themes/{short}/...
  let icon = cfg.icon?.trim();
  if (icon && !icon.startsWith('/') && !/^https?:\/\//i.test(icon) && /\.[a-z0-9]+$/i.test(icon)) {
    const rel = normalizeRelativeAssetPath(icon);
    if (rel) icon = `/themes/${encodeURIComponent(short)}/${rel}`;
  }
  return { type: 'managed', icon, name: cfg.name, data: validFields };
}

async function readThemeDirectory(dir: string, expectedFolderName: string): Promise<InstalledThemeDisk | null> {
  for (const fileName of THEME_MANIFEST_FILES) {
    const manifestPath = resolve(dir, fileName);
    if (!existsSync(manifestPath)) continue;
    try {
      const stat = await lstat(manifestPath);
      if (!stat.isFile()) continue;
      const raw = JSON.parse(await readFile(manifestPath, 'utf8')) as unknown;
      const parsed = manifestSchema.safeParse(raw);
      if (!parsed.success) return null;
      if (parsed.data.short.toLowerCase() !== expectedFolderName.toLowerCase()) return null;
      const indexHtml = resolve(dir, 'dist', 'index.html');
      const indexStat = await lstat(indexHtml).catch(() => null);
      if (!indexStat?.isFile()) return null;
      const entries: Partial<Record<ThemeArea, string>> = {};
      if (parsed.data.entries) {
        for (const area of THEME_AREAS) {
          const rawEntry = parsed.data.entries[area];
          if (!rawEntry) continue;
          const relEntry = normalizeRelativeAssetPath(rawEntry);
          if (!relEntry) continue;
          const entryStat = await lstat(resolve(dir, relEntry)).catch(() => null);
          if (entryStat?.isFile()) entries[area] = relEntry;
        }
      }
      const dirStat = await lstat(dir);
      const manifest: ThemeManifest = {
        ...parsed.data,
        areas: parsed.data.areas ? [...new Set(parsed.data.areas)] : [...DEFAULT_THEME_AREAS],
        entries: Object.keys(entries).length ? entries : undefined,
        configuration: normalizeConfiguration(parsed.data.short, parsed.data.configuration) ?? undefined,
      };
      return {
        short: parsed.data.short,
        dir,
        manifestFile: fileName,
        manifest,
        updatedAt: dirStat.mtime.toISOString(),
      };
    } catch {
      return null;
    }
  }
  return null;
}

export async function getInstalledThemesMap(fresh = false): Promise<Map<string, InstalledThemeDisk>> {
  if (!fresh && installedCache && Date.now() - installedCache.at < DISK_CACHE_TTL) {
    return installedCache.items;
  }
  const map = new Map<string, InstalledThemeDisk>();
  const root = config.themeDirectory;
  if (existsSync(root)) {
    const entries = await readdir(root, { withFileTypes: true }).catch(() => []);
    for (const entry of entries) {
      if (!entry.isDirectory() || entry.name.startsWith('.')) continue;
      const loaded = await readThemeDirectory(resolve(root, entry.name), entry.name);
      if (loaded) map.set(loaded.short, loaded);
    }
  }
  installedCache = { items: map, at: Date.now() };
  return map;
}

function previewUrlFor(item: InstalledThemeDisk): string | null {
  const preview = item.manifest.preview?.trim();
  if (!preview) return null;
  if (/^https?:\/\//i.test(preview)) return preview;
  if (preview.startsWith(`/themes/${item.short}/`)) return preview;
  const rel = normalizeRelativeAssetPath(preview);
  if (!rel) return null;
  if (!existsSync(resolve(item.dir, rel))) return null;
  return `/themes/${encodeURIComponent(item.short)}/${rel}?v=${encodeURIComponent(item.updatedAt)}`;
}

function builtinThemeDTO(active: boolean, assignedAreas: ThemeArea[]): ThemeItemDTO {
  return {
    short: DEFAULT_THEME_SHORT,
    builtin: true,
    active,
    assignedAreas,
    manifestFile: null,
    name: { 'zh-CN': 'PaleDove 默认主题', en: 'PaleDove Default Theme' },
    description: {
      'zh-CN': '系统内置的默认响应式界面，完整包含公开商城、交易市场、用户控制台与管理后台。',
      en: 'Built-in responsive interface covering storefront, marketplace, user console, and admin panel.',
    },
    version: 'builtin',
    author: 'PaleDove',
    url: '',
    previewUrl: null,
    areas: ['public', 'auth', 'console', 'admin'],
    routes: [],
    excludeRoutes: [],
    entries: {},
    configuration: null,
    updatedAt: null,
  };
}

function toThemeItemDTO(item: InstalledThemeDisk, activeShort: string, assignedAreas: ThemeArea[]): ThemeItemDTO {
  const m = item.manifest;
  return {
    short: item.short,
    builtin: false,
    active: item.short === activeShort || assignedAreas.length > 0,
    assignedAreas,
    manifestFile: item.manifestFile,
    name: m.name,
    description: m.description ?? '',
    version: m.version ?? '',
    author: m.author ?? '',
    url: m.url ?? '',
    previewUrl: previewUrlFor(item),
    areas: m.areas ?? [...DEFAULT_THEME_AREAS],
    routes: m.routes ?? [],
    excludeRoutes: m.excludeRoutes ?? [],
    entries: m.entries ?? {},
    configuration: m.configuration ?? null,
    updatedAt: item.updatedAt,
  };
}

async function queryValidResourceSets(): Promise<{
  products: Set<number>;
  plans: Set<number>;
  nodes: Set<number>;
}> {
  const [products, plans, nodes] = await Promise.all([
    prisma.product.findMany({ where: { enabled: true }, select: { id: true } }),
    prisma.plan.findMany({ where: { enabled: true, product: { enabled: true } }, select: { id: true } }),
    prisma.node.findMany({ where: { enabled: true }, select: { id: true } }),
  ]);
  return {
    products: new Set(products.map((p) => p.id)),
    plans: new Set(plans.map((p) => p.id)),
    nodes: new Set(nodes.map((n) => n.id)),
  };
}

/**
 * 合并主题声明的 managed 默认值与数据库保存值：
 *  - values: 面向后台表单（选择器字段保存为 JSON 数组字符串）
 *  - publicValues: 面向公开 API（选择器字段解码为过滤已删除项后的 number[]）
 */
export function mergeThemeManagedValues(
  configuration: ThemeConfiguration | null | undefined,
  stored: Record<string, unknown> | undefined,
  validResources?: { products: Set<number>; plans: Set<number>; nodes: Set<number> },
): { values: Record<string, unknown>; publicValues: Record<string, unknown> } {
  const values: Record<string, unknown> = {};
  const publicValues: Record<string, unknown> = {};
  if (!configuration || (configuration.type ?? 'managed') !== 'managed' || !Array.isArray(configuration.data)) {
    return { values, publicValues };
  }
  const raw = stored ?? {};
  for (const field of configuration.data) {
    if (!field.key || field.type === 'title' || field.type === 'textbox') continue;
    const hasSaved = Object.hasOwn(raw, field.key) && raw[field.key] !== undefined;
    if (isThemeResourceField(field.type)) {
      const rawIds = hasSaved ? parseThemeResourceIds(raw[field.key]) : parseThemeResourceIds(field.default);
      const validSet = validResources?.[field.type];
      const filtered = validSet ? rawIds.filter((id) => validSet.has(id)) : rawIds;
      values[field.key] = JSON.stringify(filtered);
      publicValues[field.key] = filtered;
      continue;
    }
    if (field.type === 'switch') {
      const val = hasSaved && typeof raw[field.key] === 'boolean' ? raw[field.key] : defaultManagedFieldValue(field, true);
      values[field.key] = val;
      publicValues[field.key] = val;
      continue;
    }
    if (field.type === 'number') {
      const parsed = hasSaved ? Number(raw[field.key]) : NaN;
      const val = Number.isFinite(parsed) ? parsed : defaultManagedFieldValue(field, true);
      values[field.key] = val;
      publicValues[field.key] = val;
      continue;
    }
    if (field.type === 'select') {
      const opts = parseThemeSelectOptions(field.options);
      const savedStr = hasSaved && typeof raw[field.key] === 'string' ? raw[field.key] as string : null;
      const val = savedStr !== null && (!opts.length || opts.includes(savedStr))
        ? savedStr
        : defaultManagedFieldValue(field, true);
      values[field.key] = val;
      publicValues[field.key] = val;
      continue;
    }
    const val = hasSaved && raw[field.key] != null ? String(raw[field.key]) : defaultManagedFieldValue(field, true);
    values[field.key] = val;
    publicValues[field.key] = val;
  }
  return { values, publicValues };
}

/** 读取当前实际生效的主题及运行时信息（支持全局主题与按区域独立绑定，目录缺失时安全回退到 default） */
export async function getActiveThemeRuntime() {
  const [state, installed] = await Promise.all([getSetting('themes'), getInstalledThemesMap()]);
  const disk = state.active !== DEFAULT_THEME_SHORT ? installed.get(state.active) ?? null : null;
  const effectiveShort = disk ? disk.short : DEFAULT_THEME_SHORT;
  const primaryAreas: ThemeArea[] = disk
    ? (state.activeAreasOverride?.length ? state.activeAreasOverride : (disk.manifest.areas ?? [...DEFAULT_THEME_AREAS]))
    : ['public', 'auth', 'console', 'admin'];

  const configuredAreaThemes = state.areaThemes && typeof state.areaThemes === 'object' ? state.areaThemes : {};
  const areaThemes = {} as Record<ThemeArea, string>;
  const areaRules = {} as Record<ThemeArea, ThemeAreaRouteRule>;

  for (const area of THEME_AREAS) {
    let targetDisk: InstalledThemeDisk | null = null;
    if (Object.hasOwn(configuredAreaThemes, area)) {
      const candidate = configuredAreaThemes[area];
      if (candidate && candidate !== DEFAULT_THEME_SHORT) {
        targetDisk = installed.get(candidate) ?? null;
      }
    } else if (disk && primaryAreas.includes(area)) {
      targetDisk = disk;
    }

    if (targetDisk) {
      areaThemes[area] = targetDisk.short;
      areaRules[area] = {
        theme: targetDisk.short,
        routes: targetDisk.manifest.routes ?? [],
        excludeRoutes: targetDisk.manifest.excludeRoutes ?? [],
      };
    } else {
      areaThemes[area] = DEFAULT_THEME_SHORT;
      areaRules[area] = { theme: DEFAULT_THEME_SHORT, routes: [], excludeRoutes: [] };
    }
  }

  const effectivePrimaryAreas = disk
    ? THEME_AREAS.filter((a) => areaThemes[a] === disk.short)
    : THEME_AREAS.filter((a) => areaThemes[a] === DEFAULT_THEME_SHORT);

  return {
    state,
    disk,
    installed,
    short: effectiveShort,
    areas: effectivePrimaryAreas.length ? effectivePrimaryAreas : primaryAreas,
    areaThemes,
    areaRules,
    routes: disk?.manifest.routes ?? [],
    excludeRoutes: disk?.manifest.excludeRoutes ?? [],
  };
}

/** 解析指定主题在目标区域对应的入口 HTML 绝对路径（未声明 entries 时回退到 dist/index.html） */
export function resolveThemeAreaEntryPath(disk: InstalledThemeDisk, area: ThemeArea): string {
  const customRel = disk.manifest.entries?.[area];
  if (customRel) {
    const candidate = resolve(disk.dir, customRel);
    if (existsSync(candidate)) return candidate;
  }
  return resolve(disk.dir, 'dist', 'index.html');
}

/** 面向 /api/public/config 与 /api/public/theme 的公开主题数据（支持按 short 或 area 读取对应主题的动态配置） */
export async function getPublicThemeInfo(query?: {
  short?: string;
  area?: ThemeArea;
}): Promise<PublicThemeDTO & { customTitle: string; customDescription: string }> {
  const runtime = await getActiveThemeRuntime();
  let targetDisk = runtime.disk;
  if (query?.short && query.short !== DEFAULT_THEME_SHORT) {
    targetDisk = runtime.installed.get(query.short) ?? targetDisk;
  } else if (query?.area) {
    const areaShort = runtime.areaThemes[query.area];
    targetDisk = areaShort && areaShort !== DEFAULT_THEME_SHORT ? runtime.installed.get(areaShort) ?? null : null;
  }

  let settings: Record<string, unknown> = {};
  if (targetDisk) {
    const cfg = targetDisk.manifest.configuration;
    if (cfg && (cfg.type ?? 'managed') === 'managed' && Array.isArray(cfg.data)) {
      const needsResources = cfg.data.some((f) => isThemeResourceField(f.type));
      const validSets = needsResources ? await queryValidResourceSets() : undefined;
      settings = mergeThemeManagedValues(cfg, runtime.state.configs[targetDisk.short], validSets).publicValues;
    }
  }

  const resolvedShort = query?.short || query?.area ? (targetDisk?.short ?? DEFAULT_THEME_SHORT) : runtime.short;
  return {
    theme: resolvedShort,
    areas: runtime.areas,
    areaThemes: runtime.areaThemes,
    areaRules: runtime.areaRules,
    routes: targetDisk?.manifest.routes ?? runtime.routes,
    excludeRoutes: targetDisk?.manifest.excludeRoutes ?? runtime.excludeRoutes,
    settings,
    theme_settings: settings,
    customTitle: runtime.state.customTitle,
    customDescription: runtime.state.customDescription,
  };
}

export async function getAdminThemesOverview(): Promise<AdminThemesDTO> {
  const [runtime, installed, products, plans, nodes] = await Promise.all([
    getActiveThemeRuntime(),
    getInstalledThemesMap(true),
    prisma.product.findMany({ where: { enabled: true }, orderBy: [{ sortOrder: 'asc' }, { id: 'asc' }], select: { id: true, name: true } }),
    prisma.plan.findMany({
      where: { enabled: true, product: { enabled: true } },
      orderBy: [{ sortOrder: 'asc' }, { id: 'asc' }],
      select: { id: true, name: true, product: { select: { name: true } } },
    }),
    prisma.node.findMany({ where: { enabled: true }, orderBy: [{ sortOrder: 'asc' }, { id: 'asc' }], select: { id: true, name: true, region: true } }),
  ]);

  const areasFor = (short: string): ThemeArea[] => THEME_AREAS.filter((a) => runtime.areaThemes[a] === short);
  const defaultAssigned = areasFor(DEFAULT_THEME_SHORT);

  const customItems = [...installed.values()]
    .sort((a, b) => a.short.localeCompare(b.short, 'en', { sensitivity: 'base' }))
    .map((item) => toThemeItemDTO(item, runtime.short, areasFor(item.short)));

  return {
    active: runtime.short,
    activeAreas: runtime.areas,
    activeAreasOverride: runtime.disk ? runtime.state.activeAreasOverride : null,
    areaThemes: runtime.areaThemes,
    customTitle: runtime.state.customTitle,
    customDescription: runtime.state.customDescription,
    customCss: runtime.state.customCss ?? '',
    customHead: runtime.state.customHead,
    customBody: runtime.state.customBody,
    items: [builtinThemeDTO(runtime.short === DEFAULT_THEME_SHORT && defaultAssigned.length === THEME_AREAS.length, defaultAssigned), ...customItems],
    resources: {
      products: products.map((p) => ({ id: p.id, name: p.name })),
      plans: plans.map((p) => ({ id: p.id, name: p.name, subtitle: p.product.name })),
      nodes: nodes.map((n) => ({ id: n.id, name: n.name, subtitle: n.region })),
    },
  };
}

/** 安装或升级上传的 ZIP 主题包（先解压到临时目录校验，再原子替换） */
export async function installThemeZip(zipBuffer: Buffer): Promise<ThemeItemDTO> {
  const rawEntries = parseZipBuffer(zipBuffer);
  const entries = unwrapSingleRootFolder(rawEntries, THEME_MANIFEST_FILES);

  const manifestEntry = THEME_MANIFEST_FILES.map((name) => entries.find((e) => e.path === name)).find(Boolean);
  if (!manifestEntry) throw badRequest(t('theme.manifestMissing'));

  let rawJson: unknown;
  try {
    rawJson = JSON.parse(manifestEntry.data.toString('utf8'));
  } catch {
    throw badRequest(t('theme.manifestInvalidJson'));
  }

  const parsed = manifestSchema.safeParse(rawJson);
  if (!parsed.success) {
    const issue = parsed.error.issues[0];
    const field = issue?.path.join('.') || 'manifest';
    throw badRequest(t('theme.manifestInvalidField', { field }));
  }

  const indexEntry = entries.find((e) => e.path === 'dist/index.html');
  if (!indexEntry || indexEntry.data.length === 0) {
    throw badRequest(t('theme.indexMissing'));
  }

  if (parsed.data.entries) {
    for (const area of THEME_AREAS) {
      const rawEntry = parsed.data.entries[area];
      if (!rawEntry) continue;
      const relEntry = normalizeRelativeAssetPath(rawEntry);
      if (!relEntry || !entries.some((e) => e.path === relEntry && e.data.length > 0)) {
        throw badRequest(t('theme.manifestInvalidField', { field: `entries.${area}` }));
      }
    }
  }

  if (parsed.data.preview && !/^https?:\/\//i.test(parsed.data.preview) && !parsed.data.preview.startsWith('/themes/')) {
    const relPreview = normalizeRelativeAssetPath(parsed.data.preview);
    if (!relPreview) throw badRequest(t('theme.manifestInvalidField', { field: 'preview' }));
  }

  if (parsed.data.configuration?.type === 'redirect' && !normalizeThemeRedirectPath(parsed.data.configuration.data)) {
    throw badRequest(t('theme.manifestInvalidField', { field: 'configuration.data' }));
  }
  if (parsed.data.configuration?.type === 'raw' && (typeof parsed.data.configuration.data !== 'string' || !parsed.data.configuration.data.trim())) {
    throw badRequest(t('theme.manifestInvalidField', { field: 'configuration.data' }));
  }

  const root = config.themeDirectory;
  await mkdir(root, { recursive: true });

  const token = randomBytes(8).toString('hex');
  const stagingDir = resolve(root, `.staging-${token}`);
  let backupDir: string | null = null;

  try {
    await writeZipEntries(stagingDir, entries);

    // 大小写不敏感查找已有同名目录（兼容 Windows NTFS 与 Linux ext4 的覆盖升级）
    const existingDirs = await readdir(root, { withFileTypes: true }).catch(() => []);
    const existingMatch = existingDirs.find(
      (d) => d.isDirectory() && !d.name.startsWith('.') && d.name.toLowerCase() === parsed.data.short.toLowerCase(),
    );
    const targetDir = resolve(root, parsed.data.short);

    if (existingMatch) {
      backupDir = resolve(root, `.backup-${token}`);
      await rename(resolve(root, existingMatch.name), backupDir);
    }

    await rename(stagingDir, targetDir);
    if (backupDir) await rm(backupDir, { recursive: true, force: true });

    invalidateThemeDiskCache();
    // 若升级的是当前启用中的主题（或短名大小写发生变化），同步刷新设置缓存以通知所有进程
    const current = await getSetting('themes', true);
    if (existingMatch) {
      const configs = { ...current.configs };
      const nextAreaThemes = { ...(current.areaThemes ?? {}) };
      let areaChanged = false;
      for (const area of THEME_AREAS) {
        if (nextAreaThemes[area]?.toLowerCase() === parsed.data.short.toLowerCase()) {
          if (nextAreaThemes[area] !== parsed.data.short) {
            nextAreaThemes[area] = parsed.data.short;
            areaChanged = true;
          }
        }
      }
      const activeHit = current.active.toLowerCase() === parsed.data.short.toLowerCase();
      if (activeHit || areaChanged) {
        if (existingMatch.name !== parsed.data.short && configs[existingMatch.name] && !configs[parsed.data.short]) {
          configs[parsed.data.short] = configs[existingMatch.name]!;
          delete configs[existingMatch.name];
        }
        await setSetting('themes', {
          ...(activeHit ? { active: parsed.data.short } : {}),
          ...(areaChanged ? { areaThemes: nextAreaThemes } : {}),
          configs,
        });
      }
    }

    const installed = await getInstalledThemesMap(true);
    const loaded = installed.get(parsed.data.short);
    if (!loaded) throw badRequest(t('theme.installFailed'));
    const runtime = await getActiveThemeRuntime();
    return toThemeItemDTO(loaded, runtime.short, THEME_AREAS.filter((a) => runtime.areaThemes[a] === loaded.short));
  } catch (err) {
    await rm(stagingDir, { recursive: true, force: true }).catch(() => undefined);
    if (backupDir && existsSync(backupDir)) {
      const fallbackName = parsed.data.short;
      await rename(backupDir, resolve(root, fallbackName)).catch(() => undefined);
    }
    throw err;
  }
}

export async function activateTheme(
  short: string,
  areasOverride?: ThemeArea[] | null,
): Promise<{ active: string; activeAreas: ThemeArea[]; activeAreasOverride: ThemeArea[] | null; areaThemes: Record<ThemeArea, string> }> {
  if (short === DEFAULT_THEME_SHORT) {
    await setSetting('themes', { active: DEFAULT_THEME_SHORT, activeAreasOverride: null, areaThemes: {} });
    return {
      active: DEFAULT_THEME_SHORT,
      activeAreas: ['public', 'auth', 'console', 'admin'],
      activeAreasOverride: null,
      areaThemes: { public: DEFAULT_THEME_SHORT, auth: DEFAULT_THEME_SHORT, console: DEFAULT_THEME_SHORT, admin: DEFAULT_THEME_SHORT },
    };
  }
  const installed = await getInstalledThemesMap(true);
  const disk = installed.get(short);
  if (!disk) throw notFound(t('theme.notFound'));
  const normalizedOverride = areasOverride?.length ? [...new Set(areasOverride)] : null;
  const effectiveAreas = normalizedOverride ?? disk.manifest.areas ?? [...DEFAULT_THEME_AREAS];
  await setSetting('themes', {
    active: disk.short,
    activeAreasOverride: normalizedOverride,
    areaThemes: {},
  });
  const areaThemes = Object.fromEntries(
    THEME_AREAS.map((a) => [a, effectiveAreas.includes(a) ? disk.short : DEFAULT_THEME_SHORT]),
  ) as Record<ThemeArea, string>;
  return {
    active: disk.short,
    activeAreas: effectiveAreas,
    activeAreasOverride: normalizedOverride,
    areaThemes,
  };
}

/** 按页面区域独立指定各区域生效的主题（公开前台 / 登录认证 / 用户控制台 / 管理后台） */
export async function saveAreaThemes(
  input: Partial<Record<ThemeArea, string>>,
): Promise<{ active: string; activeAreas: ThemeArea[]; areaThemes: Record<ThemeArea, string> }> {
  const [runtime, installed] = await Promise.all([getActiveThemeRuntime(), getInstalledThemesMap(true)]);
  const nextAreaThemes = { ...runtime.areaThemes };
  for (const area of THEME_AREAS) {
    if (!Object.hasOwn(input, area) || !input[area]) continue;
    const target = input[area]!.trim();
    if (target === DEFAULT_THEME_SHORT) {
      nextAreaThemes[area] = DEFAULT_THEME_SHORT;
      continue;
    }
    const disk = installed.get(target);
    if (!disk) throw notFound(t('theme.notFound'));
    nextAreaThemes[area] = disk.short;
  }

  const firstCustom = THEME_AREAS.map((a) => nextAreaThemes[a]).find((s) => s !== DEFAULT_THEME_SHORT) ?? DEFAULT_THEME_SHORT;
  const allDefault = firstCustom === DEFAULT_THEME_SHORT;
  await setSetting('themes', {
    active: firstCustom,
    activeAreasOverride: null,
    areaThemes: allDefault ? {} : nextAreaThemes,
  });
  const activeAreas = THEME_AREAS.filter((a) => nextAreaThemes[a] === firstCustom);
  return {
    active: firstCustom,
    activeAreas: activeAreas.length ? activeAreas : ['public', 'auth', 'console', 'admin'],
    areaThemes: nextAreaThemes,
  };
}

export async function deleteInstalledTheme(short: string): Promise<void> {
  if (short.toLowerCase() === DEFAULT_THEME_SHORT) throw badRequest(t('theme.cannotDeleteDefault'));
  const [state, runtime, installed] = await Promise.all([getSetting('themes', true), getActiveThemeRuntime(), getInstalledThemesMap(true)]);
  const disk = installed.get(short);
  if (!disk) throw notFound(t('theme.notFound'));
  if (state.active === disk.short || Object.values(runtime.areaThemes).includes(disk.short)) {
    throw conflict(t('theme.cannotDeleteActive'));
  }

  await rm(disk.dir, { recursive: true, force: true });
  invalidateThemeDiskCache();

  if (Object.hasOwn(state.configs, disk.short)) {
    const nextConfigs = { ...state.configs };
    delete nextConfigs[disk.short];
    await setSetting('themes', { configs: nextConfigs });
  }
}

export async function getAdminThemeSettings(short: string): Promise<AdminThemeSettingsDTO> {
  if (short === DEFAULT_THEME_SHORT) throw badRequest(t('theme.noConfiguration'));
  const [state, installed, validSets] = await Promise.all([
    getSetting('themes', true),
    getInstalledThemesMap(true),
    queryValidResourceSets(),
  ]);
  const disk = installed.get(short);
  if (!disk) throw notFound(t('theme.notFound'));
  const cfg = disk.manifest.configuration ?? null;
  const { values, publicValues } = mergeThemeManagedValues(cfg, state.configs[disk.short], validSets);
  return {
    short: disk.short,
    name: disk.manifest.name,
    configuration: cfg,
    values,
    publicValues,
  };
}

export async function saveAdminThemeSettings(short: string, input: Record<string, unknown>): Promise<AdminThemeSettingsDTO> {
  if (short === DEFAULT_THEME_SHORT) throw badRequest(t('theme.noConfiguration'));
  const [state, installed, validSets] = await Promise.all([
    getSetting('themes', true),
    getInstalledThemesMap(true),
    queryValidResourceSets(),
  ]);
  const disk = installed.get(short);
  if (!disk) throw notFound(t('theme.notFound'));
  const cfg = disk.manifest.configuration;
  if (!cfg || (cfg.type ?? 'managed') !== 'managed' || !Array.isArray(cfg.data)) {
    throw badRequest(t('theme.noConfiguration'));
  }

  const nextStored: Record<string, unknown> = {};
  for (const field of cfg.data) {
    if (!field.key || field.type === 'title' || field.type === 'textbox') continue;
    const rawVal = Object.hasOwn(input, field.key) ? input[field.key] : undefined;

    if (isThemeResourceField(field.type)) {
      const resourceSet = validSets[field.type];
      const ids = rawVal !== undefined ? parseThemeResourceIds(rawVal) : parseThemeResourceIds(state.configs[disk.short]?.[field.key] ?? field.default);
      const validIds = ids.filter((id) => resourceSet.has(id));
      if (field.required && validIds.length === 0) {
        throw badRequest(t('theme.fieldRequired', { field: field.key }));
      }
      nextStored[field.key] = JSON.stringify(validIds);
      continue;
    }

    if (field.type === 'switch') {
      nextStored[field.key] = typeof rawVal === 'boolean'
        ? rawVal
        : Boolean(rawVal ?? state.configs[disk.short]?.[field.key] ?? field.default ?? false);
      continue;
    }

    if (field.type === 'number') {
      const candidate = rawVal !== undefined ? Number(rawVal) : Number(state.configs[disk.short]?.[field.key] ?? field.default ?? 0);
      if (!Number.isFinite(candidate)) throw badRequest(t('err.invalidField', { field: field.key }));
      nextStored[field.key] = candidate;
      continue;
    }

    if (field.type === 'select') {
      const opts = parseThemeSelectOptions(field.options);
      const str = rawVal !== undefined ? String(rawVal) : String(state.configs[disk.short]?.[field.key] ?? defaultManagedFieldValue(field, true));
      if (opts.length > 0 && !opts.includes(str)) {
        throw badRequest(t('err.invalidField', { field: field.key }));
      }
      nextStored[field.key] = str;
      continue;
    }

    const text = rawVal !== undefined ? String(rawVal) : String(state.configs[disk.short]?.[field.key] ?? defaultManagedFieldValue(field, true));
    if (text.length > THEME_CUSTOM_HTML_LIMIT) throw badRequest(t('err.invalidField', { field: field.key }));
    if (field.required && !text.trim()) throw badRequest(t('theme.fieldRequired', { field: field.key }));
    nextStored[field.key] = text;
  }

  const nextConfigs = { ...state.configs, [disk.short]: nextStored };
  await setSetting('themes', { configs: nextConfigs });

  const { values, publicValues } = mergeThemeManagedValues(cfg, nextStored, validSets);
  return {
    short: disk.short,
    name: disk.manifest.name,
    configuration: cfg,
    values,
    publicValues,
  };
}

export async function saveThemeCustomHtml(patch: {
  customTitle: string;
  customDescription: string;
  customCss?: string;
  customHead: string;
  customBody: string;
}) {
  const updated = await setSetting('themes', {
    customTitle: patch.customTitle.trim(),
    customDescription: patch.customDescription.trim(),
    customCss: patch.customCss ?? '',
    customHead: patch.customHead,
    customBody: patch.customBody,
  });
  return {
    customTitle: updated.customTitle,
    customDescription: updated.customDescription,
    customCss: updated.customCss ?? '',
    customHead: updated.customHead,
    customBody: updated.customBody,
  };
}

export async function getThemeRawPanelHtml(short: string): Promise<string> {
  const installed = await getInstalledThemesMap();
  const disk = installed.get(short);
  if (!disk) throw notFound(t('theme.notFound'));
  const cfg = disk.manifest.configuration;
  if (!cfg || cfg.type !== 'raw' || typeof cfg.data !== 'string' || !cfg.data.trim()) {
    throw notFound(t('theme.noConfiguration'));
  }
  return cfg.data;
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/**
 * 渲染主题或内置前端的 index.html 模板（对齐 Komari 服务端替换规则，并注入区域与主题上下文）：
 *  - <html ...> -> 注入 data-pd-area / data-pd-theme 供 CSS 按区域定向美化
 *  - <title>PaleDove</title> -> 自定义标题或站点名称
 *  - <meta name="description" content="PaleDove Cloud Panel" /> -> 自定义站点描述
 *  - </head> -> 自定义 CSS (<style id="pd-custom-css">) + 自定义头部 HTML + </head>
 *  - </body> -> 自定义底部代码 + </body>
 */
export async function renderEntryHtml(filePath: string, ctx?: { area?: ThemeArea; themeShort?: string }): Promise<string> {
  const [rawHtml, site, themeState] = await Promise.all([
    readFile(filePath, 'utf8'),
    getSettings(),
    getSetting('themes'),
  ]);

  let html = rawHtml;
  if (ctx?.area || ctx?.themeShort) {
    const attrs = [
      ctx.area ? `data-pd-area="${escapeHtml(ctx.area)}"` : '',
      ctx.themeShort ? `data-pd-theme="${escapeHtml(ctx.themeShort)}"` : '',
    ].filter(Boolean).join(' ');
    if (attrs) {
      html = html.replace(/<html(\b[^>]*)>/i, (_full, existing: string) => {
        const cleaned = existing
          .replace(/\s+data-pd-area="[^"]*"/gi, '')
          .replace(/\s+data-pd-theme="[^"]*"/gi, '');
        return `<html${cleaned} ${attrs}>`;
      });
    }
  }

  const effectiveTitle = themeState.customTitle || site.siteName;
  if (effectiveTitle) {
    const safeTitle = escapeHtml(effectiveTitle);
    html = html.replace(/<title>\s*(?:PaleDove|\{\{SITE_TITLE\}\})\s*<\/title>/i, () => `<title>${safeTitle}</title>`);
  }

  if (themeState.customDescription) {
    const safeDesc = escapeHtml(themeState.customDescription);
    const descRegex = /<meta\s+name=["']description["']\s+content=["'](?:PaleDove Cloud Panel|\{\{SITE_DESCRIPTION\}\}|[^"']*)["']\s*\/?>/i;
    if (descRegex.test(html)) {
      html = html.replace(descRegex, () => `<meta name="description" content="${safeDesc}" />`);
    } else {
      html = html.replace(/<\/head>/i, () => `<meta name="description" content="${safeDesc}" />\n</head>`);
    }
  }

  const customCss = (themeState.customCss ?? '').trim();
  if (customCss) {
    const safeCss = customCss.replace(/<\/style/gi, '<\\/style');
    html = html.replace(/<\/head>/i, () => `<style id="pd-custom-css">\n${safeCss}\n</style>\n</head>`);
  }

  if (themeState.customHead) {
    html = html.replace(/<\/head>/i, () => `${themeState.customHead}\n</head>`);
  }
  if (themeState.customBody) {
    html = html.replace(/<\/body>(?![\s\S]*<\/body>)/i, () => `${themeState.customBody}\n</body>`);
  }

  return html;
}

export interface ResolvedStaticAsset {
  relPath: string;
  filePath: string;
  mimeType: string;
  immutable: boolean;
}

/** 安全解析指定根目录下的静态文件（禁止路径穿越、目录与符号链接） */
export async function resolveSafeStaticFile(rootDir: string, urlSubPath: string): Promise<ResolvedStaticAsset | null> {
  let decoded: string;
  try {
    decoded = decodeURIComponent(urlSubPath);
  } catch {
    return null;
  }
  const rel = normalizeRelativeAssetPath(decoded);
  if (!rel) return null;
  // 禁止通过静态路径读取隐藏点文件
  if (rel.split('/').some((seg) => seg.startsWith('.'))) return null;
  const root = resolve(rootDir);
  const fullPath = resolve(root, rel);
  if (!fullPath.startsWith(root + sep)) return null;
  const stat = await lstat(fullPath).catch(() => null);
  if (!stat || !stat.isFile() || stat.isSymbolicLink()) return null;
  const ext = extname(fullPath).toLowerCase();
  const mimeType = MIME_BY_EXT[ext] ?? 'application/octet-stream';
  const immutable = /\/(?:static|assets)\//.test(`/${rel}`)
    && (/\.[a-f0-9]{6,}\.[a-z0-9]+$/i.test(rel) || /-[A-Za-z0-9_-]{8}\.[a-z0-9]+$/i.test(rel));
  return { relPath: rel, filePath: fullPath, mimeType, immutable };
}

export async function resolveThemeStaticRoot(short: string): Promise<InstalledThemeDisk | null> {
  const map = await getInstalledThemesMap();
  const exact = map.get(short);
  if (exact) return exact;
  const lower = short.toLowerCase();
  for (const item of map.values()) {
    if (item.short.toLowerCase() === lower) return item;
  }
  return null;
}

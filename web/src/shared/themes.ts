import { consoleRedirect } from './access';

export const DEFAULT_THEME_SHORT = 'default';
export const THEME_MANIFEST_FILES = ['paledove-theme.json', 'theme.json'] as const;
export const THEME_SHORT_REGEX = /^[A-Za-z0-9_-]{1,64}$/;

/** 主题可声明接管的四大页面区域：公开前台、登录与注册、用户控制台、管理后台 */
export const THEME_AREAS = ['public', 'auth', 'console', 'admin'] as const;
export type ThemeArea = (typeof THEME_AREAS)[number];
/** 未在清单中声明 areas 时的默认接管范围（接管公开前台、登录注册与用户端，保留内置后台） */
export const DEFAULT_THEME_AREAS: readonly ThemeArea[] = ['public', 'auth', 'console'];

export const THEME_CONFIG_TYPES = ['managed', 'raw', 'redirect'] as const;
export type ThemeConfigType = (typeof THEME_CONFIG_TYPES)[number];

export const THEME_MANAGED_FIELD_TYPES = [
  'title',
  'textbox',
  'string',
  'number',
  'select',
  'switch',
  'richtext',
  'color',
  'products',
  'plans',
  'nodes',
] as const;
export type ThemeManagedFieldType = (typeof THEME_MANAGED_FIELD_TYPES)[number];

export const THEME_RESOURCE_FIELD_TYPES = ['products', 'plans', 'nodes'] as const;
export type ThemeResourceFieldType = (typeof THEME_RESOURCE_FIELD_TYPES)[number];

export const THEME_MAX_ZIP_BYTES = 50 * 1024 * 1024;
export const THEME_MAX_UNCOMPRESSED_BYTES = 120 * 1024 * 1024;
export const THEME_MAX_ZIP_ENTRIES = 1000;
export const THEME_CUSTOM_HTML_LIMIT = 50_000;
export const THEME_BUILTIN_COOKIE = 'pd_builtin_ui';

export type ThemeI18nText = string | Record<string, string>;

export interface ThemeManagedField {
  key?: string;
  name: ThemeI18nText;
  type: ThemeManagedFieldType;
  /** select 类型的逗号分隔选项 */
  options?: string;
  default?: unknown;
  required?: boolean;
  help?: ThemeI18nText;
}

export interface ThemeConfiguration {
  type?: ThemeConfigType;
  icon?: string;
  name?: ThemeI18nText;
  data?: ThemeManagedField[] | string | null;
}

export interface ThemeManifest {
  name: ThemeI18nText;
  short: string;
  description?: ThemeI18nText;
  version?: string;
  author?: ThemeI18nText;
  url?: string;
  preview?: string;
  /** 主题声明接管的页面区域；缺省按 ['public', 'console'] 处理 */
  areas?: ThemeArea[];
  /** 可选：精确声明接管的路径（如 ['/', '/store']），非空时优先按路径列表匹配 */
  routes?: string[];
  /** 可选：排除不接管的路径（如 ['/console/terminal']），命中时回退到系统内置界面 */
  excludeRoutes?: string[];
  /** 可选：按页面区域指定独立 HTML 入口（相对于主题根目录，如 { "console": "dist/console.html" }）；缺省均使用 dist/index.html */
  entries?: Partial<Record<ThemeArea, string>>;
  configuration?: ThemeConfiguration;
}

export interface ThemeAreaRouteRule {
  theme: string;
  entry?: string;
  routes: string[];
  excludeRoutes: string[];
}

/** 持久化在 Setting 表 themes 键下的全局主题状态 */
export interface ThemeStateSettings {
  appearance?: BuiltinAppearance;
  active: string;
  /** 管理员对当前启用主题接管区域的覆盖；null 表示遵循主题自身声明 */
  activeAreasOverride: ThemeArea[] | null;
  /** 按页面区域独立指定的主题（缺省遵循 active 与 activeAreasOverride）；值为 default 表示该区域使用系统内置界面 */
  areaThemes: Partial<Record<ThemeArea, string>>;
  /** 各主题已保存的 managed 配置原始值（short -> { key: value }） */
  configs: Record<string, Record<string, unknown>>;
  /** 全局模板替换与头部 / 底部自定义 HTML 与样式注入 */
  customTitle: string;
  customDescription: string;
  customCss: string;
  customHead: string;
  customBody: string;
}

export interface ThemeItemDTO {
  short: string;
  builtin: boolean;
  active: boolean;
  /** 当前实际被该主题接管的区域列表（结合主启用主题与按区域分配结果计算） */
  assignedAreas: ThemeArea[];
  manifestFile: string | null;
  name: ThemeI18nText;
  description: ThemeI18nText;
  version: string;
  author: ThemeI18nText;
  url: string;
  /** 可直接用于 <img src> 的预览图路径，无预览图时为 null */
  previewUrl: string | null;
  areas: ThemeArea[];
  routes: string[];
  excludeRoutes: string[];
  entries: Partial<Record<ThemeArea, string>>;
  configuration: ThemeConfiguration | null;
  updatedAt: string | null;
}

export interface ThemeResourceItem {
  id: number;
  name: string;
  subtitle?: string;
}

export interface BuiltinAppearance {
  accent: string;
  radius: number | null;
  areas: ThemeArea[];
}

export interface ThemePackageInfo extends Pick<ThemeItemDTO, 'short' | 'name' | 'areas' | 'assignedAreas'> {
  version: string | null;
  replaces: string | null;
  revision: string;
  files: number;
  bytes: number;
}

export interface AdminThemesDTO {
  appearance: BuiltinAppearance;
  active: string;
  activeAreas: ThemeArea[];
  activeAreasOverride: ThemeArea[] | null;
  /** 四大区域当前最终生效的主题标识（公开前台 / 登录认证 / 用户控制台 / 管理后台） */
  areaThemes: Record<ThemeArea, string>;
  customTitle: string;
  customDescription: string;
  customCss: string;
  customHead: string;
  customBody: string;
  items: ThemeItemDTO[];
  resources: {
    products: ThemeResourceItem[];
    plans: ThemeResourceItem[];
    nodes: ThemeResourceItem[];
  };
}

export interface AdminThemeSettingsDTO {
  short: string;
  name: ThemeI18nText;
  configuration: ThemeConfiguration | null;
  /** 表单编辑使用的存储态值（选择器字段保持 JSON 字符串，如 "[1,2]"） */
  values: Record<string, unknown>;
  /** 面向公开 API 的解析后输出值（选择器字段解码为 number[]） */
  publicValues: Record<string, unknown>;
}

export interface PublicThemeDTO {
  theme: string;
  areas: ThemeArea[];
  areaThemes: Record<ThemeArea, string>;
  areaRules: Record<ThemeArea, ThemeAreaRouteRule>;
  routes: string[];
  excludeRoutes: string[];
  settings: Record<string, unknown>;
  /** 兼容下划线风格的公开配置读取 */
  theme_settings: Record<string, unknown>;
}

export function isThemeResourceField(type: string): type is ThemeResourceFieldType {
  return (THEME_RESOURCE_FIELD_TYPES as readonly string[]).includes(type);
}

/**
 * 多语言文本解析（对齐 Komari 回退顺序）：
 * 精确匹配 → 规范化匹配（- / _ 互通，大小写不敏感）→ 基础语言（如 zh）→ 语言族前缀 → 首个非空值
 */
export function resolveThemeText(value: ThemeI18nText | undefined | null, locale = 'zh-CN'): string {
  if (!value) return '';
  if (typeof value === 'string') return value;
  if (typeof value !== 'object') return '';
  const entries = Object.entries(value).filter(([, v]) => typeof v === 'string' && v.trim() !== '');
  if (!entries.length) return '';

  if (typeof value[locale] === 'string' && value[locale].trim()) return value[locale];

  const norm = (s: string) => s.trim().replace(/_/g, '-').toLowerCase();
  const target = norm(locale);
  const exactNorm = entries.find(([k]) => norm(k) === target);
  if (exactNorm) return exactNorm[1];

  // 繁简同属中文族时，若未提供 zh-TW 则优先回退 zh / zh-CN，而非英文首项
  const base = target.split('-')[0]!;
  const baseHit = entries.find(([k]) => norm(k) === base);
  if (baseHit) return baseHit[1];

  const prefixHit = entries.find(([k]) => norm(k).startsWith(`${base}-`));
  if (prefixHit) return prefixHit[1];

  return entries[0]![1];
}

export function parseThemeSelectOptions(options: string | undefined): string[] {
  if (!options) return [];
  return options
    .split(',')
    .map((item) => item.trim())
    .filter(Boolean);
}

/** 解析资源选择器字段的底层值（JSON 数组字符串或数组）为去重正整数 ID 列表 */
export function parseThemeResourceIds(raw: unknown): number[] {
  let list: unknown = raw;
  if (typeof raw === 'string') {
    const trimmed = raw.trim();
    if (!trimmed) return [];
    try {
      list = JSON.parse(trimmed);
    } catch {
      return [];
    }
  }
  if (!Array.isArray(list)) return [];
  const seen = new Set<number>();
  for (const item of list) {
    const num = typeof item === 'number' ? item : Number(item);
    if (Number.isSafeInteger(num) && num > 0) seen.add(num);
  }
  return [...seen];
}

/**
 * 计算单个 managed 配置项的默认值：
 *  - forStorage = true 时，资源选择器返回 JSON 字符串（如 "[1,2]" 或 "[]"）
 *  - forStorage = false 时，资源选择器返回 number[]
 */
export function defaultManagedFieldValue(field: ThemeManagedField, forStorage = false): unknown {
  if (isThemeResourceField(field.type)) {
    const ids = field.default !== undefined ? parseThemeResourceIds(field.default) : [];
    return forStorage ? JSON.stringify(ids) : ids;
  }
  if (field.type === 'select') {
    const opts = parseThemeSelectOptions(field.options);
    if (typeof field.default === 'string' && (!opts.length || opts.includes(field.default))) return field.default;
    return opts[0] ?? '';
  }
  if (field.type === 'number') {
    const n = typeof field.default === 'number' ? field.default : Number(field.default);
    return Number.isFinite(n) ? n : 0;
  }
  if (field.type === 'switch') {
    return typeof field.default === 'boolean' ? field.default : false;
  }
  return typeof field.default === 'string' ? field.default : field.default != null ? String(field.default) : '';
}

/**
 * 校验并规范化 redirect 类型的站内相对路径（以站点根目录为基准）：
 * 拒绝绝对 URL、// 开头、反斜杠、控制字符以及路径中间的 .. 上级目录跳转；
 * 开头的 ./ 或 ../ 会以站点根目录为基准折叠（如 ../settings -> /settings）。
 */
export function normalizeThemeRedirectPath(raw: unknown, baseUrl = '/'): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed) || trimmed.startsWith('//') || /[\\\u0000-\u001f\u007f]/.test(trimmed)) {
    return null;
  }
  const match = /^([^?#]*)(\?[^#]*)?(#.*)?$/.exec(trimmed);
  if (!match) return null;
  let pathPart = match[1] ?? '';
  const search = match[2] ?? '';
  const hash = match[3] ?? '';

  // 折叠开头的 ./ 与 ../（站点根目录之上仍为站点根目录）
  while (pathPart.startsWith('./') || pathPart.startsWith('../')) {
    pathPart = pathPart.startsWith('./') ? pathPart.slice(2) : pathPart.slice(3);
  }
  if (pathPart === '.' || pathPart === '..') pathPart = '';
  pathPart = pathPart.replace(/^\/+/, '');

  const segments = pathPart ? pathPart.split('/') : [];
  if (segments.some((seg) => seg === '..' || seg === '.')) return null;

  const normalizedBase = baseUrl.endsWith('/') ? baseUrl : `${baseUrl}/`;
  const joined = `${normalizedBase}${segments.join('/')}`.replace(/\/{2,}/g, '/');
  return `${joined}${search}${hash}`;
}

const AUTH_PATHS = new Set(['/login', '/register', '/forgot-password', '/reset-password', '/verify-email']);

/** 判断某个前端路径归属的页面区域 */
export function classifyThemeArea(pathname: string): ThemeArea {
  if (pathname === '/admin' || pathname.startsWith('/admin/')) return 'admin';
  if (AUTH_PATHS.has(pathname)) return 'auth';
  if (
    pathname === '/console'
    || pathname.startsWith('/console/')
    || consoleRedirect(pathname) !== null
  ) {
    return 'console';
  }
  return 'public';
}

function matchesRoutePattern(pathname: string, pattern: string): boolean {
  const clean = pattern.trim();
  if (!clean.startsWith('/')) return false;
  if (clean === '/') return pathname === '/';
  if (clean.endsWith('/*')) {
    const base = clean.slice(0, -2);
    return pathname === base || pathname.startsWith(`${base}/`);
  }
  const normalized = clean.replace(/\/+$/, '');
  return pathname === normalized || pathname.startsWith(`${normalized}/`);
}

/** 判断指定路径是否由当前主题接管 */
export function themeCoversPath(
  pathname: string,
  areas: readonly ThemeArea[],
  routes?: readonly string[],
  excludeRoutes?: readonly string[],
): boolean {
  if (
    pathname === '/api'
    || pathname.startsWith('/api/')
    || pathname === '/themes'
    || pathname.startsWith('/themes/')
    || pathname === '/__builtin'
    || pathname.startsWith('/__builtin/')
  ) {
    return false;
  }
  if (excludeRoutes?.some((pattern) => matchesRoutePattern(pathname, pattern))) return false;
  if (routes && routes.length > 0) return routes.some((pattern) => matchesRoutePattern(pathname, pattern));
  return areas.includes(classifyThemeArea(pathname));
}

/** 按路径解析当前应当负责渲染该页面的主题标识（返回 default 表示由内置前端渲染） */
export function resolveThemeForPath(
  pathname: string,
  areaRules?: Partial<Record<ThemeArea, ThemeAreaRouteRule>>,
  fallback?: { theme: string; areas: readonly ThemeArea[]; routes?: readonly string[]; excludeRoutes?: readonly string[] },
): string {
  if (
    pathname === '/api'
    || pathname.startsWith('/api/')
    || pathname === '/themes'
    || pathname.startsWith('/themes/')
    || pathname === '/__builtin'
    || pathname.startsWith('/__builtin/')
  ) {
    return DEFAULT_THEME_SHORT;
  }
  const area = classifyThemeArea(pathname);
  const rule = areaRules?.[area];
  if (rule) {
    if (!rule.theme || rule.theme === DEFAULT_THEME_SHORT) return DEFAULT_THEME_SHORT;
    if (rule.excludeRoutes?.some((pattern) => matchesRoutePattern(pathname, pattern))) return DEFAULT_THEME_SHORT;
    if (rule.routes && rule.routes.length > 0) {
      return rule.routes.some((pattern) => matchesRoutePattern(pathname, pattern)) ? rule.theme : DEFAULT_THEME_SHORT;
    }
    return rule.theme;
  }
  if (!fallback || !fallback.theme || fallback.theme === DEFAULT_THEME_SHORT) return DEFAULT_THEME_SHORT;
  return themeCoversPath(pathname, fallback.areas, fallback.routes, fallback.excludeRoutes) ? fallback.theme : DEFAULT_THEME_SHORT;
}

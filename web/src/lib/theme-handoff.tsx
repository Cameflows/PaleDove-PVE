import { useLayoutEffect } from 'react';
import { Navigate } from 'react-router';
import { DEFAULT_THEME_SHORT, resolveThemeForPath, type PublicConfigDTO } from '../shared/index';
import { FullPageLoading } from '@/components/ui/misc';
import { queryClient, usePublicConfig } from './queries';

const HANDOFF_STORAGE_KEY = 'pd_theme_handoff';

/** 当前是否处于 ?__builtin=1 或 pd_builtin_ui=1 紧急回退模式 */
export function isBuiltinBypass(search = window.location.search): boolean {
  const params = new URLSearchParams(search);
  const flag = params.get('__builtin');
  if (flag === '1') return true;
  if (flag === '0') return false;
  return /(?:^|;\s*)pd_builtin_ui=1(?:;|$)/.test(document.cookie);
}

/** 构造本次主题接管交接的防循环标记键 */
export function themeHandoffKey(theme: string, pathname: string): string {
  return `${theme}:${pathname}`;
}

export function readThemeHandoffKey(): string | null {
  try {
    return sessionStorage.getItem(HANDOFF_STORAGE_KEY);
  } catch {
    return null;
  }
}

export function writeThemeHandoffKey(key: string) {
  try {
    sessionStorage.setItem(HANDOFF_STORAGE_KEY, key);
  } catch {
    /* 隐私模式或禁用存储时忽略 */
  }
}

export function clearThemeHandoffKey() {
  try {
    sessionStorage.removeItem(HANDOFF_STORAGE_KEY);
  } catch {
    /* ignore */
  }
}

/** 解析某个站内目标应由哪个主题接管（返回 null 表示由系统内置前端处理） */
export function resolveTargetTheme(target: string, site?: PublicConfigDTO | null): string | null {
  const cfg = site ?? queryClient.getQueryData<PublicConfigDTO>(['public-config']);
  if (!cfg) return null;
  let url: URL;
  try {
    url = new URL(target, window.location.origin);
  } catch {
    return null;
  }
  if (url.origin !== window.location.origin) return null;
  if (isBuiltinBypass(url.search)) return null;
  if (document.documentElement.dataset.pdFallback && url.pathname === window.location.pathname) return null;
  const resolved = resolveThemeForPath(url.pathname, cfg.areaRules, {
    theme: cfg.theme,
    areas: cfg.themeAreas,
    routes: cfg.themeRoutes,
    excludeRoutes: cfg.themeExcludeRoutes,
  });
  return resolved === DEFAULT_THEME_SHORT ? null : resolved;
}

/** 判断某个站内目标（支持带 query/hash）是否应由当前启用的自定义主题接管渲染 */
export function shouldThemeHandleTarget(target: string, site?: PublicConfigDTO | null): boolean {
  return resolveTargetTheme(target, site) !== null;
}

/**
 * 若目标路径由自定义主题接管，则立即执行浏览器整页跳转（跳过内置 SPA 页面渲染，消除切换前的闪烁）。
 * 返回 true 表示已触发整页跳转；返回 false 表示继续走内置前端路由。
 */
export function handoffToThemeIfNeeded(
  target: string,
  options?: { replace?: boolean; site?: PublicConfigDTO | null },
): boolean {
  const cfg = options?.site ?? queryClient.getQueryData<PublicConfigDTO>(['public-config']);
  const targetTheme = resolveTargetTheme(target, cfg);
  if (!targetTheme) return false;
  try {
    const url = new URL(target, window.location.origin);
    writeThemeHandoffKey(themeHandoffKey(targetTheme, url.pathname));
  } catch {
    /* ignore */
  }
  if (options?.replace) window.location.replace(target);
  else window.location.assign(target);
  return true;
}

/**
 * 主题感知的重定向组件：
 * - 若目标路径已被自定义主题接管，直接在浏览器层整页替换跳转，绝不先挂载内置目标页面；
 * - 若站点配置尚在加载，先保持空白/加载态等待判定，避免误跳内置登录页后再刷新闪烁。
 */
export function ThemeAwareRedirect({ to, replace = false }: { to: string; replace?: boolean }) {
  const { data: site, isLoading } = usePublicConfig();
  const handoff = !!site && shouldThemeHandleTarget(to, site);

  useLayoutEffect(() => {
    if (handoff) handoffToThemeIfNeeded(to, { replace, site });
  }, [handoff, replace, site, to]);

  if (isLoading || handoff) return <FullPageLoading />;
  return <Navigate to={to} replace={replace} />;
}

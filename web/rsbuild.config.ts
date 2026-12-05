import { defineConfig } from '@rsbuild/core';
import { pluginReact } from '@rsbuild/plugin-react';
import {
  DEFAULT_THEME_SHORT,
  THEME_BUILTIN_COOKIE,
  themeCoversPath,
  type PublicThemeDTO,
} from './src/shared/index';

const apiTarget = process.env.API_URL ?? 'http://127.0.0.1:3000';

let cachedTheme: { data: PublicThemeDTO | null; at: number } | null = null;
async function fetchActiveTheme(): Promise<PublicThemeDTO | null> {
  if (cachedTheme && Date.now() - cachedTheme.at < 300) return cachedTheme.data;
  try {
    const res = await fetch(`${apiTarget}/api/public/theme`, { signal: AbortSignal.timeout(1500) });
    const data = res.ok ? ((await res.json()) as PublicThemeDTO) : null;
    cachedTheme = { data, at: Date.now() };
    return data;
  } catch {
    return null;
  }
}

export default defineConfig({
  plugins: [pluginReact()],
  html: {
    title: 'PaleDove',
    meta: {
      viewport: 'width=device-width, initial-scale=1',
      description: 'PaleDove Cloud Panel',
    },
    favicon: './public/logo.png',
  },
  source: {
    entry: { index: './src/main.tsx' },
  },
  resolve: {
    alias: { '@': './src' },
  },
  server: {
    // 明确监听 IPv4 回环地址；默认的 localhost 在部分系统上只绑定 ::1，127.0.0.1 无法访问
    host: '127.0.0.1',
    // 部分 Windows 环境的 5173 端口会被系统保留。
    port: 5180,
    // 账单详情等前端路由需要支持刷新和直接打开
    historyApiFallback: true,
    proxy: {
      // ws：网页终端经 WebSocket 连接 API；/themes 代理后台托管的主题预览与资源
      '/api': { target: apiTarget, changeOrigin: false, ws: true },
      '/themes': { target: apiTarget, changeOrigin: false },
    },
    // 本地开发时同步支持自定义主题按接管区域生效：命中当前自定义主题区域的路由转发给后端渲染
    setup: (ctx) => {
      if (ctx.action !== 'dev') return;
      ctx.server.middlewares.use(async (req, res, next) => {
        if (!req.url || (req.method !== 'GET' && req.method !== 'HEAD')) return next();
        const qIndex = req.url.indexOf('?');
        const pathname = qIndex >= 0 ? req.url.slice(0, qIndex) : req.url;
        const search = qIndex >= 0 ? req.url.slice(qIndex + 1) : '';

        if (
          pathname === '/api'
          || pathname.startsWith('/api/')
          || pathname === '/themes'
          || pathname.startsWith('/themes/')
          || pathname.startsWith('/static/')
          || pathname.startsWith('/src/')
          || pathname.startsWith('/node_modules/')
          || pathname.startsWith('/@')
          || pathname.startsWith('/rsbuild-')
          || pathname.startsWith('/__rsbuild')
          || pathname.includes('.hot-update.')
        ) {
          return next();
        }

        if (pathname === '/__builtin' || pathname.startsWith('/__builtin/')) {
          const rawRest = pathname.replace(/^\/__builtin\/?/, '');
          const target = `/${rawRest || 'admin/themes'}`.replace(/\/{2,}/g, '/');
          res.setHeader('Set-Cookie', `${THEME_BUILTIN_COOKIE}=1; Path=/; SameSite=Lax; Max-Age=3600`);
          res.statusCode = 302;
          res.setHeader('Location', target.startsWith('//') ? '/admin/themes' : target);
          res.end();
          return;
        }

        const cookieHeader = req.headers.cookie ?? '';
        let builtinBypass = /(?:^|;\s*)pd_builtin_ui=1(?:;|$)/.test(cookieHeader);
        if (search.includes('__builtin=')) {
          const flag = new URLSearchParams(search).get('__builtin');
          if (flag === '1') {
            builtinBypass = true;
            res.setHeader('Set-Cookie', `${THEME_BUILTIN_COOKIE}=1; Path=/; SameSite=Lax; Max-Age=3600`);
          } else if (flag === '0') {
            builtinBypass = false;
            res.setHeader('Set-Cookie', `${THEME_BUILTIN_COOKIE}=; Path=/; SameSite=Lax; Max-Age=0`);
          }
        }
        if (builtinBypass) return next();

        const themeInfo = await fetchActiveTheme();
        if (!themeInfo || themeInfo.theme === DEFAULT_THEME_SHORT) return next();

        const forwardHeaders: Record<string, string> = {};
        if (req.headers.cookie) forwardHeaders.cookie = req.headers.cookie;
        if (typeof req.headers['accept-language'] === 'string') forwardHeaders['accept-language'] = req.headers['accept-language'];
        if (typeof req.headers.referer === 'string') forwardHeaders.referer = req.headers.referer;

        if (/\.[a-z0-9]+$/i.test(pathname) && pathname.toLowerCase() !== '/index.html') {
          let fromThemedPage = false;
          if (typeof req.headers.referer === 'string') {
            try {
              const refPath = new URL(req.headers.referer).pathname;
              fromThemedPage = themeCoversPath(refPath, themeInfo.areas, themeInfo.routes, themeInfo.excludeRoutes);
            } catch {
              fromThemedPage = false;
            }
          }
          if (!fromThemedPage) return next();
          try {
            const upstream = await fetch(`${apiTarget}${req.url}`, { method: req.method, headers: forwardHeaders });
            if (!upstream.ok) return next();
            const ct = upstream.headers.get('content-type');
            if (ct) res.setHeader('Content-Type', ct);
            res.statusCode = upstream.status;
            res.end(Buffer.from(await upstream.arrayBuffer()));
            return;
          } catch {
            return next();
          }
        }

        if (!themeCoversPath(pathname, themeInfo.areas, themeInfo.routes, themeInfo.excludeRoutes)) {
          return next();
        }

        try {
          const upstream = await fetch(`${apiTarget}${req.url}`, { method: req.method, headers: forwardHeaders });
          if (!upstream.ok) return next();
          res.statusCode = upstream.status;
          res.setHeader('Content-Type', upstream.headers.get('content-type') ?? 'text/html; charset=utf-8');
          res.setHeader('Cache-Control', 'no-cache');
          res.end(Buffer.from(await upstream.arrayBuffer()));
        } catch {
          next();
        }
      });
    },
  },
  output: {
    distPath: { root: 'dist' },
  },
  performance: {
    chunkSplit: { strategy: 'split-by-experience' },
  },
});

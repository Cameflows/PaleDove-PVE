import { defineConfig } from '@rsbuild/core';
import { pluginReact } from '@rsbuild/plugin-react';
import {
  DEFAULT_THEME_SHORT,
  THEME_BUILTIN_COOKIE,
  classifyThemeArea,
  resolveThemeForPath,
  type PublicThemeDTO,
} from './src/shared/index';

const apiTarget = process.env.API_URL ?? 'http://127.0.0.1:3000';

type DevTheme = PublicThemeDTO & {
  template?: { customHead: string; customBody: string; customCss: string; appearanceCss: string };
};

async function fetchActiveTheme(): Promise<DevTheme | null> {
  try {
    const res = await fetch(`${apiTarget}/api/public/theme?template=true`, { signal: AbortSignal.timeout(2500) });
    return res.ok ? await res.json() as DevTheme : null;
  } catch {
    return null;
  }
}

function renderDevTemplate(html: string, pathname: string, { template }: DevTheme) {
  if (!template) return html;
  const { customCss, customHead, customBody, appearanceCss } = template;
  const css = customCss.trim().replace(/<\/style/gi, '<\\/style');
  const head = (appearanceCss ? `<style id="pd-appearance">${appearanceCss}</style>` : '')
    + (css ? `<style id="pd-custom-css">${css}</style>` : '') + customHead;
  return html.replace(/<html\b/i, `<html data-pd-area="${classifyThemeArea(pathname)}" data-pd-theme="default"`)
    .replace(/<\/body>/i, () => customBody + '</body>')
    .replace(/<\/head>/i, () => head + '</head>');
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
  dev: {
    // 禁用懒编译：路由悬停/空闲预加载并发触发动态分块重算时，Rsbuild v2 默认懒编译会导致 __webpack_require__ 报 undefined.call
    lazyCompilation: false,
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
          let rawRest = pathname.replace(/^\/__builtin\/?/, '');
          try {
            if (/[\\\u0000-\u0020\u007f]/.test(decodeURIComponent(rawRest))) rawRest = '';
          } catch { rawRest = ''; }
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

        const asset = /\.[a-z0-9]+$/i.test(pathname) && pathname.toLowerCase() !== '/index.html';
        if (asset && !req.headers.referer) return next();
        const themeInfo = await fetchActiveTheme();
        if (!themeInfo) return next();
        const covered = (path: string) => resolveThemeForPath(path, themeInfo.areaRules, themeInfo) !== DEFAULT_THEME_SHORT;

        const forwardHeaders: Record<string, string> = {};
        if (req.headers.cookie) forwardHeaders.cookie = req.headers.cookie;
        if (typeof req.headers['accept-language'] === 'string') forwardHeaders['accept-language'] = req.headers['accept-language'];
        if (typeof req.headers.referer === 'string') forwardHeaders.referer = req.headers.referer;

        if (asset) {
          let fromThemedPage = false;
          if (typeof req.headers.referer === 'string') {
            try {
              const refPath = new URL(req.headers.referer).pathname;
              fromThemedPage = covered(refPath);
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
            res.setHeader('Vary', 'Referer, Cookie');
            res.setHeader('Cache-Control', 'no-cache');
            res.statusCode = upstream.status;
            res.end(Buffer.from(await upstream.arrayBuffer()));
            return;
          } catch {
            return next();
          }
        }

        if (!covered(pathname)) {
          const tpl = themeInfo.template;
          if (!tpl || !Object.values(tpl).some(Boolean)) return next();
          try {
            const html = await ctx.server.environments.web.getTransformedHtml('index');
            res.setHeader('Content-Type', 'text/html; charset=utf-8');
            res.setHeader('Cache-Control', 'private, no-store');
            res.end(req.method === 'HEAD' ? undefined : renderDevTemplate(html, pathname, themeInfo));
            return;
          } catch {
            return next();
          }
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

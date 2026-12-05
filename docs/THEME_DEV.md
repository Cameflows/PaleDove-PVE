# PaleDove 主题开发指南

本指南帮助开发者创建、打包和定制 PaleDove 云计算面板的自定义主题。任何前端技术栈（React、Vue 3、Svelte、Solid、原生 HTML/CSS/JS 等）构建的静态产物均可打包为主题 `.zip` 上传使用。

---

## 1. 主题包目录结构

PaleDove 主题使用标准 `.zip` 压缩包分发，根目录需包含主题清单文件（`paledove-theme.json` 或 `theme.json`）以及编译后的 `dist/` 静态目录：

```text
theme.zip
├── paledove-theme.json  # 主题配置文件（亦可使用 theme.json）
├── preview.svg          # 可选：主题预览图（支持 png / jpg / webp / svg）
├── dist/                # 构建输出目录（必需）
│   ├── index.html       # 主页面入口模板（必需）
│   └── assets/          # JS、CSS、字体与图片等构建资源
└── ...                  # 其他主题静态资源
```

> **注意**：请上传执行构建（如 `npm run build`）后的静态包，切勿直接上传未编译的源代码仓库。若压缩包最外层仅包裹了一层同名文件夹（例如右键压缩整个目录生成的 `my-theme/paledove-theme.json`），服务端在安装时会自动剥离该外层目录。

---

## 2. 主题配置文件（`paledove-theme.json` / `theme.json`）

每个主题必须在根目录放置 `paledove-theme.json`（推荐）或 `theme.json`：

```json
{
  "name": {
    "zh-CN": "极光云商城主题",
    "en": "Aurora Storefront Theme"
  },
  "short": "Aurora",
  "description": {
    "zh-CN": "轻量现代的 PaleDove 商城与节点着陆页主题",
    "en": "Modern storefront and landing theme for PaleDove"
  },
  "version": "1.0.0",
  "author": "YourName",
  "url": "https://github.com/example/paledove-theme-aurora",
  "preview": "preview.svg",
  "areas": ["public", "auth"],
  "configuration": {
    "type": "managed",
    "name": { "zh-CN": "极光主题设置", "en": "Aurora Settings" },
    "data": []
  }
}
```

### 基础字段说明

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `name` | `string \| Record<string, string>` | 是 | 主题显示名称，支持普通字符串或多语言对象 |
| `short` | `string` | 是 | 主题唯一标识符，仅限大小写字母、数字、`_` 和 `-`（1~64 字符），且不能为 `default` |
| `description` | `string \| Record<string, string>` | 否（建议） | 主题简介，支持多语言对象 |
| `version` | `string` | 否（建议） | 主题版本号（建议使用语义化版本，重新上传相同 `short` 会原地升级并保留已存配置） |
| `author` | `string \| Record<string, string>` | 否（建议） | 主题作者，支持多语言对象 |
| `url` | `string` | 否 | 项目地址或作者主页（仅支持 `http://` 或 `https://`） |
| `preview` | `string` | 否 | 相对于主题根目录的预览图路径（如 `"preview.png"`）或在线图片 URL |
| `areas` | `Array<"public" \| "auth" \| "console" \| "admin">` | 否 | 主题声明接管的页面区域；未填写时默认为 `["public", "auth", "console"]` |
| `routes` | `string[]` | 否 | 精确声明接管的路径模式（如 `["/", "/store"]`）；非空时优先按此列表匹配 |
| `excludeRoutes` | `string[]` | 否 | 声明排除不接管的路径（如 `["/console/terminal"]`），命中时回退到系统内置页面 |
| `configuration` | `object` | 否 | 主题在管理后台暴露的动态配置定义 |

### 多语言文本回退顺序

`name`、`description`、`author`、`configuration.name` 以及各配置项的 `name` 和 `help` 均支持多语言对象（如 `{ "zh-CN": "...", "zh-TW": "...", "en": "..." }`）。系统按以下顺序匹配：

1. 精确匹配当前语言（如 `zh-CN`）
2. 规范化匹配（`-` 与 `_` 互通、大小写不敏感，如 `zh_cn`）
3. 基础语言（如 `zh`、`en`）
4. 同语言族前缀（如 `zh-TW` 回退到 `zh-CN`）
5. 对象中的第一个非空字符串值

---

## 3. 页面接管范围（`areas`）与防锁死回退机制

PaleDove 的前端页面划分为四大区域，主题可通过 `areas` 自由声明需要接管的范围，管理员也可在启用主题时覆盖生效范围：

| 区域值 | 涵盖页面路径 | 典型适用场景 |
| --- | --- | --- |
| `"public"` | `/`、`/store`、`/market`、`/help`、`/terms`、`/privacy` 及其他自定义公开路由 | 定制官网首页与商品选购着陆页 |
| `"auth"` | `/login`、`/register`、`/forgot-password`、`/reset-password`、`/verify-email` | 定制品牌专属的登录、注册、找回密码与邮箱验证页面（可单独接管或与 `public` 组合） |
| `"console"` | `/console/*` | 定制用户中心控制台体验（未声明 `areas` 时默认同时接管 `public`、`auth` 与 `console`） |
| `"admin"` | `/admin`、`/admin/*` | 深度定制整套面板（包括管理员后台） |

### 紧急回退内置界面（防锁死保护）

当主题声明了 `"areas": ["public", "console", "admin"]` 接管 `/admin` 管理后台时，若主题自身代码出现异常导致无法操作后台，管理员随时可以通过以下任一方式强制进入系统内置后台并切回默认主题：

- 直接访问 `https://你的面板域名/__builtin/admin/themes`
- 在任意地址后附加查询参数 `?__builtin=1`（例如 `/admin/themes?__builtin=1`）
- 恢复完成后访问 `?__builtin=0`（或切回 `default` 主题）即可退出内置强制模式

---

## 4. 动态配置系统（`configuration`）

主题可在 `paledove-theme.json` 中声明 `configuration`，让管理员在后台「主题管理」中可视化调整主题参数。支持三种模式：

| `configuration.type` | `configuration.data` 类型 | 后台交互行为 |
| --- | --- | --- |
| `"managed"`（默认） | 配置项数组 | 自动渲染表单，保存后的值通过 `GET /api/public/config` 的 `themeSettings`（及兼容别名 `theme_settings`）与 `GET /api/public/theme` 公开输出 |
| `"raw"` | 非空 HTML 字符串 | 在管理后台弹窗中通过同源 `<iframe>` 渲染该 HTML，适合主题自带的专属配置面板 |
| `"redirect"` | 站内相对路径字符串 | 点击「主题配置」时跳转到站点根目录下的该相对路径（例如 `"theme-studio"` 跳转到 `/theme-studio`） |

> **安全提醒**：`managed` 配置的返回值会通过 `/api/public/config` 对所有访客公开，请勿将私钥、API Secret 等敏感凭据设计在主题配置中。

### `managed` 配置项示例

```json
{
  "configuration": {
    "type": "managed",
    "name": { "zh-CN": "极光主题配置", "en": "Aurora Configuration" },
    "icon": "/themes/Aurora/preview.svg",
    "data": [
      { "type": "title", "name": { "zh-CN": "品牌与视觉", "en": "Branding & Visuals" } },
      {
        "key": "heroHeadline",
        "name": { "zh-CN": "主视觉标语", "en": "Hero Headline" },
        "type": "string",
        "default": "新一代高性能云基础设施",
        "required": true,
        "help": { "zh-CN": "显示在首页首屏的大标题", "en": "Main headline on the hero section" }
      },
      {
        "key": "accentColor",
        "name": { "zh-CN": "强调色", "en": "Accent Color" },
        "type": "color",
        "default": "#2563eb"
      },
      {
        "key": "layoutMode",
        "name": { "zh-CN": "套餐排列样式", "en": "Plan Layout" },
        "type": "select",
        "options": "grid,list,compact",
        "default": "grid"
      },
      {
        "key": "showStockBadge",
        "name": { "zh-CN": "显示库存状态", "en": "Show Stock Badge" },
        "type": "switch",
        "default": true
      },
      { "type": "title", "name": { "zh-CN": "精选资源", "en": "Featured Catalog" } },
      {
        "type": "textbox",
        "name": "<strong>提示：</strong>下方选择器底层以 JSON 字符串存储，公开接口自动解码为数字 ID 数组并过滤已停用项。"
      },
      {
        "key": "featuredPlans",
        "name": { "zh-CN": "首页精选套餐", "en": "Featured Plans" },
        "type": "plans",
        "default": "[]"
      },
      {
        "key": "featuredProducts",
        "name": { "zh-CN": "推荐产品线", "en": "Featured Products" },
        "type": "products",
        "default": "[]"
      },
      {
        "key": "featuredNodes",
        "name": { "zh-CN": "展示节点", "en": "Featured Nodes" },
        "type": "nodes",
        "default": "[]"
      },
      {
        "key": "announcementBanner",
        "name": { "zh-CN": "顶部横幅 HTML", "en": "Top Banner HTML" },
        "type": "richtext",
        "default": ""
      }
    ]
  }
}
```

### `managed` 字段类型与默认值规则

| `type` | 说明 | 未提供 `default` 时的兜底值 |
| --- | --- | --- |
| `title` | 分组标题（多于一个分组时自动生成顶部快捷导航锚点，无需 `key`） | 不存储值 |
| `textbox` | 说明文本块，支持基础排版 HTML（自动过滤危险脚本标签，无需 `key`） | 不存储值 |
| `string` | 单行文本输入 | `""` |
| `number` | 数字输入 | `0` |
| `color` | 颜色选择器 + Hex 输入框 | `""` |
| `select` | 下拉单选，`options` 必填（英文逗号分隔，如 `"grid,list"`） | `options` 的第一项 |
| `switch` | 布尔开关 | `false` |
| `richtext` | 多行长文本输入（适合 HTML 片段或公告文案） | `""` |
| `products` | 在售产品多选器 | 存储为 `"[]"`，公开输出 `number[]` |
| `plans` | 在售套餐多选器 | 存储为 `"[]"`，公开输出 `number[]` |
| `nodes` | 启用宿主机多选器 | 存储为 `"[]"`，公开输出 `number[]` |

---

## 5. `dist/index.html` 模板占位符与自动注入

服务端在返回 `dist/index.html`（以及系统内置主题的 `index.html`）时，会自动执行以下模板替换与代码注入：

```html
<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>PaleDove</title>
    <meta name="description" content="PaleDove Cloud Panel" />
  </head>
  <body>
    <div id="app"></div>
  </body>
</html>
```

| 原始模板内容 | 服务端替换为 |
| --- | --- |
| `<title>PaleDove</title>`（或 `<title>{{SITE_TITLE}}</title>`） | 管理员设置的「自定义站点标题」；未设置时替换为系统「站点名称」 |
| `<meta name="description" content="PaleDove Cloud Panel" />` | 管理员设置的「自定义站点描述」（设置非空时生效） |
| `</head>` | `自定义头部 HTML` + `</head>` |
| `</body>` | `自定义底部 HTML` + `</body>` |

---

## 6. 静态资源路径与单页应用（SPA）路由

1. **专属路径前缀 `/themes/{short}/`**：
   服务端始终将 `/themes/{short}/*` 映射到该主题解压根目录。例如：
   `/themes/Aurora/dist/assets/app.js` → `{THEME_DIR}/Aurora/dist/assets/app.js`
   `/themes/Aurora/preview.svg` → `{THEME_DIR}/Aurora/preview.svg`
2. **根路径静态资源兼容**：
   使用 Vite / Rsbuild 默认配置（`base: '/'`）构建的主题，其引用的 `/assets/...` 静态文件也会在当前启用主题的 `dist/` 目录下自动解析；当访问未由主题接管的页面（如内置 `/admin`）时，服务端根据请求上下文优先读取内置静态产物，互不冲突。
3. **客户端路由（History 模式）**：
   在主题接管的区域内，所有未匹配静态扩展名的 `GET` 路径均返回渲染后的 `dist/index.html`，可直接配合 React Router、Vue Router 或原生 `history.pushState` 实现无刷新单页应用。

---

## 7. 本地存储约定与语义化 `pd-*` 类名

### 共享 `localStorage` 键名

建议自定义主题复用与内置前端一致的本地存储字段，使访客在主题页与内置控制台之间切换时保持一致的明暗模式与语言偏好：

| 键名 | 取值 | 说明 |
| --- | --- | --- |
| `paledove-theme` | `"light" \| "dark"`（缺省跟随系统） | 明暗外观偏好，内置界面同时在 `<html>` 上同步 `data-theme="light\|dark"` |
| `paledove-locale` | `"zh-CN" \| "zh-TW" \| "en"` | 界面语言偏好；调用 API 时可附带请求头 `x-locale` |

### 内置主题语义化 `pd-*` 类名

在无需替换为整包自定义主题、仅需通过「全局注入与替换」编写自定义 CSS 或脚本微调系统默认界面时，可直接定位内置稳定的 `pd-*` 钩子类名：

| 类型 | 命名规则 | 示例 |
| --- | --- | --- |
| 布局容器 | `pd-layout` / `pd-public-layout` / `pd-console-layout` / `pd-admin-layout` | `.pd-layout`、`.pd-sidebar`、`.pd-navbar`、`.pd-main`、`.pd-footer` |
| 页面根节点 | `pd-page-<路由标识>` | `.pd-page-home`、`.pd-page-store`、`.pd-page-console-dashboard`、`.pd-page-admin-themes` |
| 首页区块 | `pd-home-<区块>` | `.pd-home-hero` |
| 通用组件 | `pd-ui-<组件>` / `pd-theme-card` | `.pd-ui-card`、`.pd-ui-button`、`.pd-ui-input`、`.pd-theme-card` |

---

## 8. 常用 API 接口速查与本地开发工作流

自定义主题直接通过同源 `/api/*` 调用后端接口（写请求请携带请求头 `x-requested-with: XMLHttpRequest`）：

| 接口 | 方法 | 鉴权 | 用途 |
| --- | --- | --- | --- |
| `/api/public/config` | `GET` | 公开 | 站点名称、图标、货币符号、当前主题标识 `theme`、接管区域 `themeAreas`、动态配置 `themeSettings`、维护公告与弹窗 |
| `/api/public/theme` | `GET` | 公开 | 当前启用主题的元信息与已合并默认值的 `settings`（同 `theme_settings`） |
| `/api/public/products` | `GET` | 公开 | 全部在售产品线、标签与可用地区旗帜映射 |
| `/api/public/plans` | `GET` | 公开 | 全部在售套餐规格、各周期价格与实时剩余库存 `stockLeft` |
| `/api/public/images` | `GET` | 公开 | 可选系统镜像列表 |
| `/api/public/products/:id/nodes?region=...` | `GET` | 公开 | 指定产品与地区下的可选节点列表 |
| `/api/public/products/:id/ping` | `GET` | 公开 | 节点延迟拨测快照 |
| `/api/auth/me` | `GET` | 会话可选 | 当前登录用户信息（未登录返回 `{ user: null }`） |
| `/api/auth/login` | `POST` | 公开 | 密码登录：`{ account, password }`；若开启两步验证返回 `{ needTotp: true, challenge }`，否则建立会话并返回 `{ user }` |
| `/api/auth/login/2fa` | `POST` | 公开 | 两步验证登录：`{ challenge, code }`（支持 6 位动态码或一次性恢复码） |
| `/api/auth/register` | `POST` | 公开 | 注册账号：`{ email, username, password, agreeTerms?, aff? }`；若需邮箱验证返回 `{ needVerify: true, mailSent }` |
| `/api/auth/oauth/:provider/start` | `GET` | 公开 | 发起第三方 OAuth 登录跳转（提供商列表见 `/api/public/config` 的 `oauth` 数组，支持 `?next=&aff=`） |
| `/api/auth/forgot-password` | `POST` | 公开 | 发送重置密码邮件：`{ email }` |
| `/api/auth/reset-password` | `POST` | 公开 | 凭邮件令牌设置新密码：`{ token, password }` |
| `/api/auth/verify-email` / `/api/auth/resend-verification` | `POST` | 公开 | 验证注册邮箱 `{ token }` / 重发验证邮件 `{ email }` |
| `/api/auth/logout` | `POST` | 登录 | 退出当前登录会话 |

### 使用示例脚手架快速开始

仓库内置了一份开箱即用的主题模板 [`docs/theme-starter/`](theme-starter/)：

```bash
# 1. 本地启动 PaleDove 后端（默认监听 127.0.0.1:3000）
pnpm dev:server

# 2. 在您自己的 Vite / Rsbuild 主题项目中将 /api 与 /themes 代理至 http://127.0.0.1:3000 即可热更新联调

# 3. 一键打包内置示例主题为可上传的 ZIP 包
node docs/theme-starter/scripts/pack.mjs
```

打包完成后，前往面板后台 **「主题管理 → 上传主题」** 上传生成的 `docs/theme-starter/aurora-starter.zip` 即可体验完整功能。

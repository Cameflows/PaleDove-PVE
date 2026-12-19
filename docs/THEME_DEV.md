# PaleDove 主题开发指南

本指南面向 PaleDove 主题开发者与站点管理员，完整说明如何为 PaleDove 开发、打包、配置和部署自定义主题。

PaleDove 的主题系统支持 **任何前端技术栈**（React、Vue 3、Svelte、Solid、原生 HTML/CSS/JS 等），既支持 **仅通过自定义 CSS 与 `pd-*` 类名美化内置主页/控制台/后台**，也支持 **打包完整自定义前端 `.zip` 接管公开前台（含主页、商城、交易市场、文档）、登录认证、用户控制台与管理员后台**，并允许管理员在后台 **按区域自由混搭不同主题包**。

---

## 目录

1. [主题包目录结构（单入口与多入口）](#1-主题包目录结构单入口与多入口)
2. [主题清单规范（`paledove-theme.json` / `theme.json`）](#2-主题清单规范paledove-themejson--themejson)
3. [四大页面区域、按区域独立分配与防锁死机制](#3-四大页面区域按区域独立分配与防锁死机制)
4. [动态配置系统（`configuration`）与主页样式 / UI 自定义](#4-动态配置系统configuration与主页样式--ui-自定义)
5. [`index.html` 模板注入、按区域自定义 CSS 与 `pd-*` 语义类名](#5-indexhtml-模板注入按区域自定义-css-与-pd--语义类名)
6. [静态资源路径、SPA 路由、认证与跨区域跳转约定](#6-静态资源路径spa-路由认证与跨区域跳转约定)
7. [全区域 API 接口参考手册](#7-全区域-api-接口参考手册)
   - [7.1 公开前台、商城、节点拨测与文档接口](#71-公开前台商城节点拨测与文档接口)
   - [7.2 交易市场接口（浏览、拨测、走势、买卖与管理）](#72-交易市场接口浏览拨测走势买卖与管理)
   - [7.3 认证、2FA、OAuth 与邮箱验证接口](#73-认证2faoauth-与邮箱验证接口)
   - [7.4 用户控制台核心接口（含 WebSocket 终端/控制台）](#74-用户控制台核心接口含-websocket-终端控制台)
   - [7.5 管理员后台核心接口](#75-管理员后台核心接口)
8. [本地热更新联调、打包与上线验收清单](#8-本地热更新联调打包与上线验收清单)

---

## 1. 主题包目录结构（单入口与多入口）

PaleDove 主题使用标准 `.zip` 压缩包分发，根目录需包含清单文件（`paledove-theme.json` 或 `theme.json`）与构建输出目录 `dist/`：

### 方式 A：单入口统一 SPA（推荐）

所有接管区域共用 `dist/index.html`，前端路由器按 `location.pathname` 分发到公开前台、认证页、用户控制台或管理后台：

```text
my-theme.zip
├── paledove-theme.json     # 主题清单文件（亦可使用 theme.json）
├── preview.svg             # 可选：后台卡片预览图（png / jpg / webp / svg）
└── dist/                   # 构建产物目录（必需）
    ├── index.html          # 默认入口模板（必需）
    └── assets/             # 编译后的 JS / CSS / 字体 / 图片
```

### 方式 B：按区域多入口（`entries`）

如果希望公开主页保持极致轻量，而用户控制台、管理后台各自独立打包拆分体积，可在清单中声明 `entries`（仍需保留 `dist/index.html` 作为兜底入口）：

```text
my-theme.zip
├── paledove-theme.json
├── preview.png
└── dist/
    ├── index.html          # public / auth 默认入口
    ├── console.html        # 用户控制台独立入口（entries.console）
    ├── admin.html          # 管理员后台独立入口（entries.admin）
    └── assets/
```

> **打包提醒**：
> - 请上传构建产物（如 `npm run build` 后的静态文件），切勿上传未编译源码与 `node_modules`。
> - 若 ZIP 外层多套了一层同名目录（如 `my-theme/paledove-theme.json`），安装时会自动剥离。
> - 单个 ZIP 上限 **50 MB**，解压后总大小上限 **120 MB**，文件条目上限 **1000**；禁止符号链接与路径穿越。

---

## 2. 主题清单规范（`paledove-theme.json` / `theme.json`）

```json
{
  "name": {
    "zh-CN": "极光全栈云主题",
    "en": "Aurora Full-Stack Theme"
  },
  "short": "Aurora",
  "description": {
    "zh-CN": "支持主页自定义样式与 UI、交易市场、用户控制台与管理后台的现代云面板主题",
    "en": "Modern PaleDove theme covering storefront, marketplace, user console, and admin panel"
  },
  "version": "2.0.0",
  "author": "YourName",
  "url": "https://github.com/example/paledove-theme-aurora",
  "preview": "preview.svg",
  "areas": ["public", "auth", "console", "admin"],
  "entries": {
    "public": "dist/index.html",
    "console": "dist/console.html",
    "admin": "dist/admin.html"
  },
  "excludeRoutes": ["/console/terminal"],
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
| `short` | `string` | 是 | 唯一短标识，仅允许字母、数字、`_`、`-`（1~64 字符），不能为 `default`；重新上传相同 `short` 自动原地升级并保留已保存配置 |
| `description` | `string \| Record<string, string>` | 否（建议） | 主题简介，支持多语言对象 |
| `version` | `string` | 否（建议） | 语义化版本号（如 `"2.0.0"`） |
| `author` | `string \| Record<string, string>` | 否（建议） | 作者名称，支持多语言对象 |
| `url` | `string` | 否 | 项目主页或文档链接（仅支持 `http://` / `https://`） |
| `preview` | `string` | 否 | 相对主题根目录的预览图路径（如 `"preview.png"`）或在线图片 URL |
| `areas` | `Array<"public" \| "auth" \| "console" \| "admin">` | 否 | 主题声明支持的页面区域；缺省为 `["public", "auth", "console"]` |
| `entries` | `Partial<Record<ThemeArea, string>>` | 否 | 按区域指定独立入口 HTML，路径须位于 `dist/` 下并以 `.html` / `.htm` 结尾；未指定的区域默认使用 `dist/index.html` |
| `routes` | `string[]` | 否 | 精确声明接管的路径模式（如 `["/", "/store", "/market"]`）；非空时仅匹配所列路径，其余回退内置界面 |
| `excludeRoutes` | `string[]` | 否 | 排除不接管的路径模式（如 `["/console/terminal"]`），命中时回退系统内置页面 |
| `configuration` | `object` | 否 | 在管理后台暴露的可视化主题配置定义 |

### 多语言文本回退顺序

`name`、`description`、`author`、`configuration.name` 及各配置项的 `name`、`help` 均支持多语言对象，匹配顺序如下：

1. 精确匹配当前语言（如 `zh-CN`）
2. 规范化匹配（`-` / `_` 互通且大小写不敏感，如 `zh_cn`）
3. 基础语言（如 `zh`、`en`）
4. 同语言族前缀（如 `zh-TW` 回退到 `zh-CN`）
5. 对象中第一个非空字符串

---

## 3. 四大页面区域、按区域独立分配与防锁死机制

PaleDove 将全部前端路由划分为四个独立区域：

| 区域 (`ThemeArea`) | 包含的前端路由 | 典型定制内容 |
| --- | --- | --- |
| `"public"` | `/`、`/store`、`/market`、`/help`、`/help/:slug`、`/terms`、`/privacy` 及其他公开路径 | 品牌主页、自定义样式与 UI、云服务器商城、**公开交易市场**（含拨测快照与成交价走势）、文档中心与法律条款 |
| `"auth"` | `/login`、`/register`、`/forgot-password`、`/reset-password`、`/verify-email` | 登录、两步验证（2FA）、注册、第三方 OAuth、找回/重置密码与邮箱验证 |
| `"console"` | `/console`、`/console/dashboard`、`/console/instances`、`/console/instances/:id`、`/console/vpc`、`/console/terminal`、`/console/transfer`、`/console/store`、`/console/marketplace`、`/console/marketplace/mine`、`/console/night-market`、`/console/billing`、`/console/invoices`、`/console/invoices/:id`、`/console/invite`、`/console/tickets`、`/console/documents`、`/console/activity`、`/console/notifications`、`/console/account`、`/console/docs/api`（含旧短路径重定向） | 自定义用户控制台（仪表盘、实例管理、交易市场、账单与发票支付、工单、账号设置等） |
| `"admin"` | `/admin`、`/admin/users`、`/admin/instances`、`/admin/nodes`、`/admin/ping`、`/admin/plans`、`/admin/products/:id`、`/admin/images`、`/admin/billing`、`/admin/market`、`/admin/promotions`、`/admin/affiliate`、`/admin/night-market`、`/admin/announcements`、`/admin/documents`、`/admin/themes`、`/admin/tasks`、`/admin/tickets`、`/admin/settings`、`/admin/account` | 自定义管理员后台（全局统计、节点/实例/用户管理、财务审核、交易市场管理、主题切换与系统设置） |

### 按区域独立分配主题（混搭多个主题包）

除了启用单个主题包接管多个区域外，管理员还可以在 **管理后台 → 主题管理 → 按区域分配主题**（接口 `PUT /api/admin/themes/areas`）中，为四个区域分别指定不同的已安装主题或系统默认主题，例如：

- `public` → `AuroraStore`（专属品牌主页 + 交易市场）
- `auth` → `AuroraStore`（统一品牌登录注册页）
- `console` → `CloudConsolePro`（自定义用户控制台）
- `admin` → `default`（保留系统内置管理后台，或指定为 `AdminPro`）

保存区域时只提交有变化的键。例如 `{"areaThemes":{"auth":"AuroraStore","admin":"default"}}` 会保留当前的前台和控制台。用 `PUT /api/admin/themes/active` 提交 `{"short":"default"}` 可以一次恢复全部区域。内置外观和全局代码各自独立保存。

跨区跳转时应按 `/api/public/config` 的 `areaRules` 判定目标路径。先排除 `excludeRoutes`，再检查非空的 `routes`。只有目标路径仍由本主题接管且 `entry` 与当前入口一致时，才使用 SPA 路由。主题、入口改变或目标路径被排除时，用 `window.location.assign(targetPath)` 整页加载。示例主题提供了完整的判定逻辑。

> **局部回退技巧**：如果您的自定义用户控制台暂未重写网页终端或 VNC，只需在清单里配置 `"excludeRoutes": ["/console/terminal"]`，该路径就会无缝交由内置终端页面渲染，其余控制台页面仍由您的主题接管。

### 紧急回退内置界面（防锁死保护）

当某个自定义主题接管了 `console` 或 `admin` 区域后，若主题代码出错导致页面白屏或无法操作，管理员随时可以通过以下方式强制绕过自定义主题：

- 直接访问 `https://你的面板域名/__builtin/admin/themes`（系统会写入 1 小时有效的 `pd_builtin_ui=1` Cookie 并重定向至内置后台）
- 在任意 URL 后附加 `?__builtin=1`（如 `/admin/themes?__builtin=1`）进入内置安全模式
- 安全模式仅影响当前浏览器，跳过自定义主题、内置外观覆盖和全局注入，不会清除配置。修复后点击顶部横幅的「退出安全模式」或访问 `?__builtin=0`。若错误来自全局代码，请先清空相应字段并保存。

**强烈建议**：凡是接管 `admin` 区域的自定义主题，都应在侧边栏或主题页保留一个 `<a href="/__builtin/admin/themes">切换到内置后台</a>` 快捷逃生入口。

---

## 4. 动态配置系统（`configuration`）与主页样式 / UI 自定义

主题可在 `paledove-theme.json` 中声明 `configuration`，让管理员在后台可视化调整主页样式、布局、色彩、开关模块与自定义 CSS。支持三种配置模式：

| `configuration.type` | `configuration.data` 类型 | 后台交互行为 |
| --- | --- | --- |
| `"managed"`（默认） | 配置项数组 | 自动生成后台配置表单，保存后通过 `GET /api/public/config`（`themeSettings` / `theme_settings`）与 `GET /api/public/theme` 输出 |
| `"raw"` | 非空 HTML 字符串 | 在后台弹窗通过同源 `<iframe>` 加载自定义配置页，可调用 `POST /api/admin/themes/:short/settings` 或 `POST /api/admin/theme/settings?theme=<short>` 保存配置 |
| `"redirect"` | 站内相对路径 | 点击「主题配置」时跳转到站点根路径下的专属配置页（如 `"theme-studio"` → `/theme-studio`） |

在「主题管理」上传 ZIP 时，面板先校验文件和清单，显示压缩包内容统计及同名主题当前接管的区域。ZIP 最大 50 MiB，解压后最大 120 MiB，最多 1000 个条目。只放一份清单，避免大小写重名路径和符号链接。入口必须是非空 UTF-8 文件，本地预览图必须随包提供。同名升级先校验暂存目录，再替换旧目录，安装失败时恢复原目录。相同模式下保留配置，大小写变化会同步更新区域引用。

点击「预览」可切换四个区域的桌面和手机视图，无需先启用。预览页映射到对应区域路径，设置 `document.documentElement.dataset.pdPreview === '1'`，不会改写站点分配或安全模式 Cookie。示例主题会阻止预览中的写请求。**只安装、预览可信代码**。第三方预览与 raw 配置页运行在面板同源下，可使用当前登录会话访问真实接口。包结构校验无法验证脚本安全性。

`managed` 支持恢复默认值、撤销和 JSON 导入导出。导出文件含 `short`、`version`、`values`。导入文件最大 2 MiB，只加载相同短标识且在当前清单中存在的字段，确认保存后才生效。升级前建议先导出配置。`raw` 与 `redirect` 共用独立的 JSON 对象，保存时直接提交完整对象，最多 50,000 字节。它们与 managed 的值分开存储。

> **多主题混搭读取自身配置**：当站点按区域启用了多个主题包时，建议主题启动时请求 `GET /api/public/theme?short=你的短标识`（或 `?area=public|auth|console|admin`），确保始终读取到本主题自己的 `settings`，避免受其他区域主主题影响。

### 推荐的主页样式与 UI 可配置字段设计

以下是一份面向 **主页视觉自定义 + 交易市场开关 + 控制台品牌定制** 的完整配置示例（内置示例主题 `docs/theme-starter/paledove-theme.json` 已完整实现）：

```json
{
  "configuration": {
    "type": "managed",
    "name": { "zh-CN": "主题外观与模块配置", "en": "Appearance & Modules" },
    "data": [
      { "type": "title", "name": { "zh-CN": "主页样式与 UI", "en": "Homepage Style & UI" } },
      { "key": "heroHeadline", "name": "首屏主标题", "type": "string", "default": "新一代高性能云计算", "required": true },
      { "key": "heroSubtitle", "name": "首屏副标题", "type": "string", "default": "秒级交付容器与虚拟机，支持二手交易市场与实时拨测。" },
      { "key": "heroStyle", "name": "首屏布局风格", "type": "select", "options": "centered,split,minimal", "default": "split" },
      { "key": "surfaceStyle", "name": "卡片材质风格", "type": "select", "options": "glass,solid,bordered", "default": "glass" },
      { "key": "cardRadius", "name": "圆角风格", "type": "select", "options": "sharp,rounded,pill", "default": "rounded" },
      { "key": "accentColor", "name": "品牌强调色", "type": "color", "default": "#2563eb" },
      { "key": "cardColumns", "name": "网格列数", "type": "select", "options": "2,3,4", "default": "3" },
      { "key": "customCss", "name": "主题内自定义 CSS", "type": "richtext", "default": "" },

      { "type": "title", "name": { "zh-CN": "模块与商品目录", "en": "Modules & Catalog" } },
      { "key": "showMarketSection", "name": "主页展示交易市场精选", "type": "switch", "default": true },
      { "key": "showImagesSection", "name": "主页展示系统镜像", "type": "switch", "default": true },
      { "key": "showSoldOut", "name": "显示已售罄套餐", "type": "switch", "default": true },
      { "key": "featuredProducts", "name": "限定展示产品线", "type": "products", "default": "[]" },
      { "key": "featuredPlans", "name": "主页精选套餐", "type": "plans", "default": "[]" },
      { "key": "featuredNodes", "name": "重点展示节点", "type": "nodes", "default": "[]" },

      { "type": "title", "name": { "zh-CN": "控制台与后台品牌", "en": "Console & Admin Branding" } },
      { "key": "consoleWelcome", "name": "用户控制台欢迎语", "type": "string", "default": "" },
      { "key": "adminBrandTag", "name": "管理后台角标", "type": "string", "default": "ADMIN" }
    ]
  }
}
```

### `managed` 字段类型速查表

| `type` | 后台控件 | 默认值兜底 | 公开输出类型 |
| --- | --- | --- | --- |
| `title` | 分组标题（超过 1 个分组自动生成顶部锚点导航，无需 `key`） | 不存储 | — |
| `textbox` | 说明提示块（支持基础排版 HTML，自动过滤脚本，无需 `key`） | 不存储 | — |
| `string` | 单行文本输入 | `""` | `string` |
| `number` | 数字输入 | `0` | `number` |
| `color` | 拾色器 + Hex 输入框 | `""` | `string` |
| `select` | 下拉单选（`options` 用英文逗号分隔，如 `"centered,split,minimal"`） | 首项 | `string` |
| `switch` | 布尔开关 | `false` | `boolean` |
| `richtext` | 多行长文本 / 代码片段（如公告文本、自定义 CSS） | `""` | `string` |
| `products` | 启用产品多选器 | `"[]"` | `number[]`（自动过滤已停用项） |
| `plans` | 在售套餐多选器 | `"[]"` | `number[]`（自动过滤已停用项） |
| `nodes` | 启用宿主机多选器 | `"[]"` | `number[]`（自动过滤已停用项） |

> **安全提醒** 所有模式的配置值都可通过公开接口读取。即使某个包未分配区域，访客也可用 `?short=...` 获取其设置。切勿存放凭据和私密数据。

---

## 5. `index.html` 模板注入、按区域自定义 CSS 与 `pd-*` 语义类名

「内置主题外观」支持浅色和深色效果预览。强调色使用六位十六进制颜色，留空沿用系统主题。圆角范围为 0–20 px，`null` 表示使用默认值。外观只作用于选中的内置区域。`/api/public/config` 返回 `appearanceCss`。全局 CSS、头部和底部 HTML 各限 50,000 字节，标题和描述分别限 120 和 500 个字符。保存代码后刷新页面加载新的脚本。

正常模式的入口按下表注入。开发服务器可通过 `GET /api/public/theme?template=true` 获取同样公开的 CSS 和 HTML。

| 注入位置 / 占位符 | 服务端行为 |
| --- | --- |
| `<html ...>` | 自动注入 `data-pd-area="public\|auth\|console\|admin"` 与 `data-pd-theme="<short>"`（内置前端也会在路由切换时同步更新 `data-pd-area`） |
| `<title>PaleDove</title>` 或 `<title>{{SITE_TITLE}}</title>` | 替换为「自定义站点标题」（留空则使用系统站点名称） |
| `<meta name="description" content="PaleDove Cloud Panel" />` | 替换为「自定义站点描述」（非空时生效） |
| `</head>` 之前 | 依次注入内置外观样式（仅内置入口）、`<style id="pd-custom-css">自定义 CSS</style>` 与自定义头部 HTML |
| `</body>` 之前 | 注入 `自定义底部 HTML` |

### 零主题包直接定制主页 / 控制台 / 后台样式

在 **管理后台 → 主题管理 → 全局注入与替换 → 自定义样式（CSS）** 中，您可以利用 `data-pd-area` 与内置稳定的 `pd-*` 类名，无需打包 `.zip` 即可精准美化任意区域：

```css
/* 仅定制主页首屏背景与按钮风格 */
:root[data-pd-area="public"] .pd-home-hero {
  background: radial-gradient(circle at 80% 20%, rgba(37, 99, 235, 0.14), transparent 55%);
}

/* 仅定制交易市场卡片网格间距 */
:root[data-pd-area="public"] .pd-market-grid {
  gap: 20px;
}

/* 仅定制用户控制台侧边栏与卡片圆角 */
:root[data-pd-area="console"] .pd-sidebar {
  border-right: 1px solid var(--line);
}

/* 仅定制管理员后台顶栏 */
:root[data-pd-area="admin"] .pd-navbar {
  backdrop-filter: blur(12px);
}
```

### 内置前端稳定 `pd-*` 类名列表

| 分类 | 类名 | 对应区域 / 元素 |
| --- | --- | --- |
| 根布局容器 | `.pd-layout`、`.pd-public-layout`、`.pd-auth-layout`、`.pd-console-layout`、`.pd-admin-layout` | 全站、公开页、认证页、用户控制台、管理后台外层容器 |
| 通用骨架 | `.pd-navbar`、`.pd-sidebar`、`.pd-main`、`.pd-footer` | 顶栏、侧边栏、主内容区、页脚 |
| 页面级标识 | `.pd-page-<路由标识>` | 例如 `.pd-page-home`、`.pd-page-store`、`.pd-page-market`、`.pd-page-login`、`.pd-page-console-dashboard`、`.pd-page-admin-themes` |
| 主页区块 | `.pd-home-hero`、`.pd-home-servers`、`.pd-home-images`、`.pd-home-perks`、`.pd-home-cta` | 首页首屏、热门云服务器、系统镜像、优惠与交易市场推荐、底部控制台入口 |
| 交易市场与认证 | `.pd-market-filters`、`.pd-market-grid`、`.pd-auth-card` | 市场筛选条、商品卡片网格、登录/注册主卡片 |
| 通用组件 | `.pd-ui-card`、`.pd-ui-button`、`.pd-ui-input`、`.pd-theme-card` | 卡片、按钮、输入框、后台主题卡片 |

---

## 6. 静态资源路径、SPA 路由、认证与跨区域跳转约定

1. **专属静态资源前缀 `/themes/{short}/`**：
   - `/themes/Aurora/preview.svg` → 主题根目录 `preview.svg`
   - `/themes/Aurora/dist/assets/app.js` → 主题 `dist/assets/app.js`
2. **根路径静态资源自动按 Referer 隔离**：
   - 使用 Vite / Rsbuild 默认 `base: '/'` 构建的 `/assets/...` 会依据请求来源页所属主题优先在对应主题的 `dist/` 查找，预览会将入口中常见的 `assets/`、`static/` 资源地址映射到主题目录。动态导入、异步加载的图片或字体应直接使用主题专属前缀。
   - 若多主题同时启用且产出同名无哈希文件（如 `/assets/app.js`），建议在构建配置中开启内容哈希，或使用 `base: '/themes/<short>/dist/'` 彻底隔离。
3. **写请求 CSRF 防护头**：
   - 所有非 `GET`/`HEAD` 的 `/api/*` 写请求（`POST`/`PUT`/`PATCH`/`DELETE`）必须携带：
     - `credentials: 'same-origin'`
     - `x-requested-with: XMLHttpRequest`
     - `content-type: application/json`（上传文件使用 `FormData` 时勿手动设置 `content-type`）
4. **本地存储共享键名**（保持与内置界面明暗模式、语言和推广码一致）：
   - `paledove-theme`：`"light" | "dark"`（缺省跟随系统，同时同步 `<html data-theme="...">`）
   - `paledove-locale`：`"zh-CN" | "zh-TW" | "en"`（请求 API 时建议带 `x-locale` 请求头）
   - `paledove-aff`：推广邀请码（读取 URL `?aff=xxx`，注册时提交 `aff` 字段）
5. **角色路由守卫规范**（开发自定义 `console` / `admin` 必读）：
   - 未登录访问 `/console/*` 或 `/admin/*` → 跳转 `/login?redirect=<当前路径>`
   - 普通用户（`user.role === 'USER'`）访问 `/admin/*` → 跳转 `/console/dashboard`
   - 管理员（`user.role === 'ADMIN'`）访问 `/console/*` → 跳转 `/admin`（管理员以用户身份登录模拟除外）
   - 任意接口返回 `401` 时清理登录态并跳转 `/login?redirect=<当前路径>`

---

## 7. 全区域 API 接口参考手册

所有接口均通过同源 `/api/*` 调用，登录会话由 `HttpOnly` Cookie 自动维护。

### 7.1 公开前台、商城、节点拨测与文档接口

| 接口 | 方法 | 鉴权 | 说明 |
| --- | --- | --- | --- |
| `/api/public/config` | `GET` | 公开 | 站点名称/图标/页脚、货币、开关（`allowRegister`/`marketEnabled`/`affEnabled`/`nightMarketEnabled`/`allowTickets`）、OAuth 列表、维护状态、弹窗、主题信息（`theme`、`themeAreas`、`areaThemes`、`areaRules`、`themeSettings`、`theme_settings`） |
| `/api/public/theme` | `GET` | 公开 | 当前主题信息与配置；支持 `?short=<short>` 或 `?area=public\|auth\|console\|admin` 精确拉取指定主题的 `settings` |
| `/api/public/products` | `GET` | 公开 | 全部在售产品线、标签与地区旗帜映射（`regionCountry`） |
| `/api/public/plans` | `GET` | 公开 | 全部在售套餐规格（CPU/内存/硬盘/带宽/流量/IPv4/IPv6）、各周期价格（`prices`）与实时剩余库存（`stockLeft`） |
| `/api/public/images` | `GET` | 公开 | 可选系统镜像列表（名称、发行版 `family`、架构 `arch`、适用类型） |
| `/api/public/products/:id/nodes?region=...` | `GET` | 公开 | 指定产品与地区下可下单的在线节点及可用套餐 |
| `/api/public/products/:id/ping?region=...` | `GET` | 公开 | 指定产品关联节点的最近一次三网延迟拨测快照 |
| `/api/public/documents` | `GET` | 公开 | 已发布的帮助文档分类与文章列表 |
| `/api/public/documents/:slug` | `GET` | 公开 | 单篇帮助文档完整内容（Markdown） |
| `/api/public/legal/:kind` | `GET` | 公开 | 法律条款内容（`kind` 为 `terms` 或 `privacy`） |

### 7.2 交易市场接口（浏览、拨测、走势、买卖与管理）

| 接口 | 方法 | 鉴权 | 说明 |
| --- | --- | --- | --- |
| `/api/public/market` | `GET` | 公开（登录后可见定向给自己的商品） | 在售商品分页列表。支持查询参数：`page`、`pageSize`、`region`、`type`（`LXC_NAT`/`KVM_NAT`/`KVM_IPV4`）、`sort`（`NEWEST`/`PRICE_ASC`/`PRICE_DESC`/`EXPIRES_DESC`）、`q`。返回 `{ items, total, page, pageSize, regions }`，每条商品包含配置、续费价、到期时间与拨测摘要 `ping` |
| `/api/public/market/featured` | `GET` | 公开 | 首页每日随机推荐的交易市场商品，返回 `{ listing: MarketListingDTO \| null }` |
| `/api/public/market/:id/ping` | `GET` | 公开（已售/撤销仅买卖双方与管理员可见） | 商品上架前真实 ICMP 拨测详情快照：`{ status, verdict, reachable, total, failedProvinces, fastest, method, ipv4, results, targets }`。`verdict` 为三态：`NORMAL`（任意内地目标可达）/ `ABNORMAL`（两轮内地三网全超时且境外对照稳定可达）/ `UNKNOWN`（海内外全超时或复核证据不足） |
| `/api/public/market/:id/history?kind=ALL\|PUBLIC\|TARGETED` | `GET` | 公开 | 该商品所属套餐近 30 天成交价走势数据 |
| `/api/market/sellable` | `GET` | 用户 | 当前用户可挂牌出售的实例列表（附不可上架原因 `blocker`） |
| `/api/market/mine` | `GET` | 用户 | 我发起的全部上架记录（在售、已售、已撤销、管理员下架） |
| `/api/market/purchases` | `GET` | 用户 | 我在交易市场买到的实例记录与成交快照 |
| `/api/market/listings` | `POST` | 用户 | 上架出售实例：`{ instanceId, price, target? }`（`target` 为定向买家用户名/邮箱，留空公开出售）；先执行上架拨测，完成后自动公开 |
| `/api/market/listings/:id` | `PATCH` | 用户 | 修改在售商品价格：`{ price }` |
| `/api/market/listings/:id/ping` | `POST` | 用户 | 拨测失败未公开的商品重新发起拨测 |
| `/api/market/listings/:id` | `DELETE` | 用户 | 撤销在售商品 |
| `/api/market/listings/:id/buy` | `POST` | 用户 | 从余额扣款立即购买该商品，返回 `{ instanceId }` |
| `/api/admin/market` | `GET` | 管理员 | 全部交易市场挂牌分页列表（支持 `status`、`q`、`page`、`pageSize`） |
| `/api/admin/market/:id` | `PATCH` | 管理员 | 管理员修改挂牌价格、定向对象或备注：`{ price?, target?, note? }` |
| `/api/admin/market/:id/remove` | `POST` | 管理员 | 管理员强制下架商品：`{ reason? }` |

### 7.3 认证、2FA、OAuth 与邮箱验证接口

| 接口 | 方法 | 鉴权 | 说明 |
| --- | --- | --- | --- |
| `/api/auth/me` | `GET` | 会话可选 | 当前登录用户信息（未登录返回 `{ user: null }`；已登录返回 `{ user }` 含 `role`/`balance`/`avatar`/`locale` 等） |
| `/api/auth/login` | `POST` | 公开 | 密码登录：`{ account, password }`；若开启 2FA 返回 `{ needTotp: true, challenge }`，否则建立会话并返回 `{ user }` |
| `/api/auth/login/2fa` | `POST` | 公开 | 两步验证：`{ challenge, code }`（支持 6 位 TOTP 或恢复码） |
| `/api/auth/register` | `POST` | 公开 | 注册：`{ email, username, password, agreeTerms?, aff? }`；开启邮箱验证时返回 `{ needVerify: true, mailSent }` |
| `/api/auth/oauth/:provider/start` | `GET` | 公开 | 发起第三方 OAuth 登录跳转（支持 `?next=&aff=`） |
| `/api/auth/forgot-password` | `POST` | 公开 | 发送重置密码邮件：`{ email }` |
| `/api/auth/reset-password` | `POST` | 公开 | 重置密码：`{ token, password }` |
| `/api/auth/verify-email` | `POST` | 公开 | 验证注册邮箱：`{ token }` |
| `/api/auth/resend-verification` | `POST` | 公开 | 重发验证邮件：`{ email }` |
| `/api/auth/logout` | `POST` | 登录 | 退出登录并清除会话 Cookie |

### 7.4 用户控制台核心接口（含 WebSocket 终端/控制台）

| 接口 | 方法 | 说明 |
| --- | --- | --- |
| `/api/dashboard` | `GET` | 用户仪表盘摘要：`{ balance, instances: { total, running, expiringSoon }, announcements, recentTasks }` |
| `/api/instances` | `GET` | 我的全部实例列表 |
| `/api/instances/:id` | `GET` / `PATCH` / `DELETE` | 获取实例详情 / 修改主机名与自动续费（`{ hostname?, autoRenew? }`）/ 销毁实例（`{ confirm: hostname }`） |
| `/api/instances/:id/state` | `GET` | 实时 CPU、内存、磁盘、流量与网络速率 |
| `/api/instances/:id/credentials` | `GET` | 获取实例 root 密码 |
| `/api/instances/:id/actions` | `POST` | 实例电源操作：`{ action: "start" \| "stop" \| "restart" \| "force_stop" }` |
| `/api/instances/:id/reset-password` | `POST` | 重置 root 密码：`{ password? }`（留空自动生成并返回 `{ password }`） |
| `/api/instances/:id/reinstall` | `POST` | 重装系统：`{ imageId, password?, sshKeys? }` |
| `/api/instances/:id/renew` | `POST` | 创建续费账单：`{ periods, couponCode? }` → 返回 `{ invoice }` |
| `/api/instances/:id/reset-traffic` | `POST` | 创建流量重置账单 → 返回 `{ invoice }` |
| `/api/instances/:id/terminal` | `WS` | WebSocket 交互式 root Shell（`?cols=80&rows=24`，文本帧发送 `{ type: "input", data }` / `{ type: "resize", cols, rows }`，二进制帧输出终端流） |
| `/api/instances/:id/console` | `WS` | WebSocket 系统串口控制台；虚拟机传 `?type=vga` 为 VNC（RFB 协议，可直连 `@novnc/novnc`） |
| `/api/instances/:id/ports` | `GET` / `POST` / `DELETE` | NAT 实例端口转发管理 |
| `/api/instances/:id/sites` | `GET` / `POST` / `DELETE` | NAT 实例反向代理网站绑定与 SSL |
| `/api/instances/:id/snapshots` | `GET` / `POST` / `DELETE` | 实例快照创建、恢复与删除 |
| `/api/instances/:id/egress` | `GET` / `PUT` | 智能分流网络出口列表与切换 |
| `/api/instances/:id/swap` | `POST` | 容器 SWAP 开关：`{ enabled }` |
| `/api/store/orders` | `POST` | 创建新购实例账单：`{ planId, region, imageId, cycle, hostname, password?, sshKeys?, couponCode?, nodeId?, nightMarketOfferId? }` → 返回 `{ invoice }` |
| `/api/store/coupon` | `POST` | 试算优惠码：`{ kind: "NEW" \| "RENEW", code, ... }` |
| `/api/invoices` | `GET` | 我的账单列表（支持 `status`/`type`/`q`/`page`/`pageSize`） |
| `/api/invoices/:id` | `GET` | 单笔账单详情 |
| `/api/invoices/:id/pay` / `cancel` | `POST` | 使用账户余额支付账单并自动交付 / 取消待支付账单 |
| `/api/billing/summary` / `logs` / `orders` | `GET` | 费用中心汇总、余额流水与历史订单 |
| `/api/payments/options` / `POST /api/payments` | `GET` / `POST` | 查询在线充值渠道 / 发起在线充值订单 |
| `/api/vpcs` | `GET` / `POST` / `PATCH` / `DELETE` | 私有网络 VPC 及实例加入/移出 |
| `/api/tickets` | `GET` / `POST` | 我的工单列表与提交工单（支持 `/:id` 查看、回复与关闭） |
| `/api/ssh-keys` / `/api/tokens` | `GET` / `POST` / `DELETE` | SSH 公钥管理 / 个人 API 令牌管理 |
| `/api/aff` / `/api/aff/logs` / `/api/aff/withdraw` | `GET` / `POST` | 推广返利概览、明细与转入余额 |
| `/api/night-market` | `GET` / `POST` | 夜市配置与抽取折扣资格 |
| `/api/messages` / `/api/announcements` | `GET` / `POST` | 站内信与站点公告列表及已读标记 |

### 7.5 管理员后台核心接口

所有管理员接口均需 `ADMIN` 会话（`adminGuard`）：

| 接口 | 方法 | 说明 |
| --- | --- | --- |
| `/api/admin/stats` | `GET` | 全局运营总览（用户数、实例状态分布、在线节点数、今日/本月/总收入、近 30 天趋势、待处理工单、最近订单、失败任务与系统状态） |
| `/api/admin/users` | `GET` / `POST` | 用户列表与创建用户（`/:id` 详情、编辑、调账、以用户身份登录等） |
| `/api/admin/instances` | `GET` / `POST` | 全部实例分页列表与后台开通（`/:id` 详情与编辑、`/:id/actions` 电源/同步/封禁/解封/删除、`/batch` 批量操作） |
| `/api/admin/nodes` | `GET` / `POST` | 宿主机节点列表、详情、接入脚本、状态检测与实时运维（`/api/admin/nodes/:id/ops/*`） |
| `/api/admin/products` / `/api/admin/plans` / `/api/admin/images` | `GET` / `POST` / `PATCH` / `DELETE` | 产品线、套餐、库存与系统镜像管理 |
| `/api/admin/billing/overview` / `/api/admin/billing/invoices` / `/api/admin/orders` / `/api/admin/balance-logs` | `GET` / `POST` | 财务总览、账单代扣/取消、消费订单、充值流水与余额明细 |
| `/api/admin/market` | `GET` / `PATCH` / `POST` | 交易市场全站挂牌管理、改价与强制下架 |
| `/api/admin/tickets` | `GET` / `POST` / `PATCH` / `DELETE` | 工单列表、回复、状态变更与删除 |
| `/api/admin/documents` / `/api/admin/announcements` | `GET` / `POST` / `PATCH` / `DELETE` | 帮助文档、法律条款与系统公告管理 |
| `/api/admin/themes` | `GET` | 主题总览（含所有已安装主题、四区域绑定 `areaThemes`、自定义注入项与资源选项） |
| `/api/admin/themes/inspect` | `POST` | ZIP 预检，字段同上传。返回 `revision`、`replaces`、`assignedAreas` 和文件统计，不安装 |
| `/api/admin/themes/:short/preview?area=auth` | `GET` | 登录管理员预览指定区域入口 HTML，仅限同源嵌入 |
| `/api/admin/themes/appearance` | `PUT` | 内置外观，如 `{"accent":"#2563eb","radius":8,"areas":["public","auth"]}` |
| `/api/admin/themes/upload` | `POST` | 上传 `.zip` 安装或升级主题包（`multipart/form-data`，字段名 `file`）。建议在 URL 中附加 `?expected=<URL 编码后的 revision>`，同名主题已更换时返回 409 |
| `/api/admin/themes/active` | `PUT` | 启用指定主题：`{ short, areasOverride?: ThemeArea[] \| null }` |
| `/api/admin/themes/areas` | `PUT` | **按区域独立分配主题**：`{ areaThemes: { public?, auth?, console?, admin? } }` |
| `/api/admin/themes/custom` | `PUT` | 保存全局标题、描述、`customCss`、`customHead`、`customBody` |
| `/api/admin/themes/:short/settings` | `GET` / `PUT` / `POST` | 读取或保存主题配置。读取结果包含 `values` 与 `publicValues`，写入时直接提交字段对象 |
| `/api/admin/themes/:short` | `DELETE` | 卸载未启用且未被任何区域引用的主题 |
| `/api/admin/settings` | `GET` / `PUT` | 站点设置、邮件、OAuth、实名认证、维护模式等系统配置 |

---

## 8. 本地热更新联调、打包与上线验收清单

### 本地开发联调（以 Vite / Rsbuild 为例）

1. 在 PaleDove 仓库启动本地后端：
   ```bash
   pnpm dev:server
   ```
2. 在您的主题项目开发服务器中将 `/api`（含 WebSocket）与 `/themes` 代理到后端地址（默认 `http://127.0.0.1:3001` 或 `3000`，以您的 `.env` `PORT` 为准）：
   ```ts
   // vite.config.ts 示例
   export default {
     server: {
       proxy: {
         '/api': { target: 'http://127.0.0.1:3001', changeOrigin: true, ws: true },
         '/themes': { target: 'http://127.0.0.1:3001', changeOrigin: true },
       },
     },
   };
   ```

### 体验内置全栈示例主题（`AuroraStarter`）

仓库内置了覆盖 `public`、`auth`、`console`、`admin` 四大区域及交易市场的完整示例主题 [`docs/theme-starter/`](theme-starter/)：

```bash
node docs/theme-starter/scripts/pack.mjs
```

执行后会生成 `docs/theme-starter/aurora-starter.zip`，在管理后台 **「主题管理 → 上传主题」** 上传后即可体验：
- 整站启用，或在「按区域分配主题」中单独将它分配给公开前台 / 用户控制台 / 管理后台；
- 点击「主题配置」实时切换主页首屏排版、卡片质感、圆角风格、强调色、交易市场展示开关与自定义 CSS。

### 主题发布前验收清单

- [ ] `paledove-theme.json`（或 `theme.json`）与 `dist/index.html` 位于 ZIP 根目录，所有 `entries` 声明的入口文件均存在
- [ ] `dist/index.html` 保留 `<title>PaleDove</title>` 与 `<meta name="description" content="PaleDove Cloud Panel" />`
- [ ] 所有写请求均携带 `credentials: 'same-origin'` 与 `x-requested-with: XMLHttpRequest`
- [ ] 使用 `GET /api/public/theme?short=<你的短标识>` 读取动态配置，兼容按区域混搭场景
- [ ] 跨区域跳转时检查 `config.areaThemes`，非本主题接管的区域使用整页跳转（`window.location.assign`）
- [ ] 公开前台在 `marketEnabled` 开启时正常展示 `/market`、筛选、拨测快照与购买入口
- [ ] 自定义 `console` / `admin` 区域已正确实现未登录拦截、角色路由隔离与 `401` 跳登录
- [ ] 自定义 `admin` 区域保留了指向 `/__builtin/admin/themes` 的紧急逃生入口，并支持一键恢复 `default` 主题
- [ ] 已适配明暗主题（`paledove-theme` / `data-theme`）与中英文多语言（`paledove-locale` / `x-locale`）

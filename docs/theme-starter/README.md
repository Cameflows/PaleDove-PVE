# PaleDove 全栈示例主题脚手架（AuroraStarter v2.0）

本目录是一份零构建依赖、覆盖 PaleDove 全四大区域的示例主题模板，可直接打包并上传至后台「主题管理」完整体验或作为 React / Vue / Svelte 自定义主题的参考范本。

## 覆盖能力

- **公开前台（`public`）**：可配首屏风格（`centered` / `split` / `minimal`）、卡片质感（`glass` / `solid` / `bordered`）、圆角风格、强调色与主题内自定义 CSS；完整支持 `/` 主页、`/store` 云服务器商城、`/market` 交易市场（含搜索/地区/类型/排序筛选、ICMP 拨测快照弹窗、30 天成交价走势与购买）、`/help` 帮助文档及 `/terms`、`/privacy` 法律条款。
- **认证页（`auth`）**：`/login`、`/register`、`/forgot-password`、`/reset-password`、`/verify-email`、两步验证与 OAuth。
- **用户控制台（`console`）**：侧边栏 + 顶栏自定义布局，涵盖仪表盘、实例列表与电源控制、交易市场与我的上架、账单发票支付/取消、工单列表、文档与账号退出。
- **管理后台（`admin`）**：自定义管理员界面，涵盖系统总览统计、宿主机节点、全部实例、用户列表、交易市场下架、订单财务、主题状态及一键恢复默认主题 / 切回 `/__builtin/admin/themes` 安全入口。

## 目录结构

- `paledove-theme.json`：主题元数据、四大区域接管声明与 `managed` 动态表单（含主页样式、交易市场开关、自定义 CSS 与控制台配置）
- `preview.svg`：后台主题列表卡片展示的预览缩略图
- `dist/index.html`：包含 `<title>PaleDove</title>` 与 `<meta name="description" content="PaleDove Cloud Panel" />` 标准占位符的入口模板
- `dist/assets/`：全区域前端样式与逻辑实现
- `scripts/pack.mjs`：零依赖 Node.js 打包脚本

## 快速打包与上传

在仓库根目录执行：

```bash
node docs/theme-starter/scripts/pack.mjs
```

执行后将在本目录生成 `aurora-starter.zip`。登录 PaleDove 管理后台，进入 **「主题管理 → 上传主题」** 上传安装即可；您既可一键整站启用，也可在「按区域分配主题」中分别为主页（公开前台）、登录认证、用户控制台与管理后台指定不同主题。

完整开发规范、路由表与全量 API 速查请参阅 [`docs/THEME_DEV.md`](../THEME_DEV.md)。

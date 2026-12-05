# PaleDove 示例主题脚手架（AuroraStarter）

本目录是一份最小可运行的 PaleDove 主题模板，无需安装额外依赖即可直接打包并上传至后台「主题管理」验证体验，也可作为您的自定义 React / Vue / Svelte 主题打包模板。

## 目录结构

- `paledove-theme.json`：主题元数据、页面接管范围（默认 `["public"]`）及 `managed` 动态表单声明
- `preview.svg`：后台主题列表卡片展示的预览缩略图
- `dist/index.html`：包含 `<title>PaleDove</title>` 与 `<meta name="description" content="PaleDove Cloud Panel" />` 标准占位符的入口模板
- `dist/assets/`：主题样式与脚本（演示对接 `/api/public/config`、`/api/public/products`、`/api/public/plans`、`/api/auth/me`）
- `scripts/pack.mjs`：零依赖 Node.js 打包脚本

## 快速打包与上传

在仓库根目录执行：

```bash
node docs/theme-starter/scripts/pack.mjs
```

执行后将在本目录生成 `aurora-starter.zip`。登录 PaleDove 管理后台，打开侧边栏 **「主题管理 → 上传主题」** 选择该压缩包即可安装、配置和启用。

完整字段规范与高级特性请阅读 [`docs/THEME_DEV.md`](../THEME_DEV.md)。

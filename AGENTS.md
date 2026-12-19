---
description: 每次推送代码到远程仓库前，必须先询问用户是否同步打版本标签以触发 GitHub Actions 自动构建 Docker 镜像。
---

# 推送与 Docker 镜像发布规则

1. **每次准备执行 `git push`（或用户指示「推送」）前，必须先询问用户是否需要同步构建新的 Docker 镜像。**
   - 不要跳过询问直接打标签，也不要未经询问就默认推送而不确认是否构建镜像。
2. **如果用户选择不构建镜像**：
   - 仅提交并推送代码分支（如 `git push origin main`），不创建或推送 `v*` 标签。
3. **如果用户选择构建新版本 Docker 镜像**：
   - 先确认目标版本标签（遵循 `v<major>.<minor>.<patch>` 格式，如 `v0.1.0`，可基于 `git tag -l 'v*'` 与 `package.json` 给出建议版本；不得修改 `agent/dist/VERSION` 或打 `agent-v*` 标签，除非用户明确要求发布 Agent）。
   - 推送代码后创建并推送对应 `v*` 标签（例如 `git tag v0.1.0 && git push origin v0.1.0`），由 `.github/workflows/docker-publish.yml` 在 GitHub Actions 自动构建 `linux/amd64` + `linux/arm64` 多架构镜像并推送至 `ghcr.io/cameflows/paledove-pve`。

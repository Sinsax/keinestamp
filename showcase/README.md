# 内置时间线演示

`site/` 是编译进 Keinestamp Server 的公开演示静态包，包含 6 条记录、6 个阶段、2 个里程碑，以及图片、视频海报和 2 个 GLB 预览。

- 默认关闭；在 `serve.toml` 中设置 `enable_showcase = true` 并重启服务后启用。
- 启用后入口为 `/showcase/`，无需登录，只读访问；不占用普通项目目录，也不提供上传、回退等写接口。
- Three.js 复用 Server 启动时生成的共享资源，不在此目录内重复保存。

`cable-tray/` 是本地生成用的可编辑 Lore 工程，已被 `showcase/.gitignore` 排除，不随仓库发布。

> 记录来自真实 Lore 提交的静态快照；展示日期按 2026-11-04 至 11-13 编排；内容为虚构示例。
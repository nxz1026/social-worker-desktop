# social-worker-desktop

面向 99% 非技术一线社工的 **Windows 10/11 桌面客户端**（基于 **Tauri 2** + 系统 WebView2），直接连接 `social-worker` 服务端与云端垂直业务 Copilot。

## 定位与原则

- **不兼容 Win7**：仅面向 Win10/Win11，充分利用系统 WebView2，安装包体积控制在 **5–15 MB**。
- **直接 Tauri 2 落地**：不走 Electron 或其他中间过渡形态。
- **对话即入口（Chat-First）**：启动默认进入极简 AI 助手工作台（`#/copilot`），传统菜单折叠至侧边栏，降低学习成本。
- **零重写复用业务前端**：薄壳加载线上 `https://<host>/app/`，通过统一的 `window.SW_HOST` 桥接契约注入 Windows 原生能力（与鸿蒙 ArkWeb 端共享同一契约）。

## 文档导航

- [需求与架构设计](docs/需求与架构设计.md) — 产品需求、4 大原生能力、`window.SW_HOST` 桥接契约、分阶段里程碑与非技术用户验收清单
- [实施记录](docs/实施记录.md) — 阶段推进日志与变更留痕

## 下一步

1. 在 GitHub 创建空仓库并绑定 `origin` remote。
2. 等待 `social-worker` 服务端 Copilot M1（`#/copilot` 与 `/api/copilot/*`）验证完成后，在本仓初始化 Tauri 2 M1 最小壳骨架。

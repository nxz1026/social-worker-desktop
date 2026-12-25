# social-worker-desktop · 社工工作台桌面端（v0.5.0）

面向 99% 非技术一线社工的 **Windows 10/11 桌面客户端**（基于 **Tauri 2** + Rust 原生能力层 + 系统 WebView2），薄壳在线加载 `social-worker` 服务端 `/app/` 工作台并通过 `window.SW_HOST` 注入原生能力。

## 核心能力（v0.5.0）

- **受控本地磁盘协作（v0.5.0 新增）**：AI 副驾支持「把工作台计划书拉到 D 盘指定目录」「只读查看本机文件夹」「一键上传本机文件」「WPS 打开 / 资源管理器定位」。默认白名单（桌面/下载 + 用户曾授权目录）内自动执行，超出白名单弹窗 + 卡片确认；硬拦截系统敏感目录与盘符根目录，禁止删除本地文件。见 [v05-本地磁盘受控协作实施方案.md](docs/v05-本地磁盘受控协作实施方案.md)。

- **零重写复用业务前端**：直接加载 `https://shegong.me/app/#/dashboard`（默认今日工作台 + 右侧可收起 AI 助手侧边栏，100% 对齐 Web 端全部按钮与 UI v5 界面）。
- **WPS/Word 深度融合**：一键用本地 WPS/Word 打开活动文档或 Copilot 成品卡；保存后检测稳定自动**静默回传**（服务端按「相同内容去重 + 10 分钟冷却合并 + 最多保留 3 份」防膨胀备份，失败降级手动横幅）；实时 `WPS 编辑中` 占用徽标；一键转换并打印 PDF。
- **WPS 表格双向同步**：满意度评分、活动参与人员 `.xlsx` 一键本地打开编辑并自动回传同步。
- **飞书实时提醒 & 资源管理器右键**：轮询 `GET /sw-api/api/client/events/poll` 弹 Windows 系统通知并支持托盘「打开最新提醒」；Per-User HKCU 右键菜单「发送到社工工作台」+ `tauri-plugin-single-instance` 单实例复用。
- **自动化运维与更新**：异常/JS 错误脱敏日志自动上报、白名单安全远程诊断（`dump_logs` / `health_check` / `reload_ui` / `check_update`）、Ed25519 签名无感自动更新（更新源 `/api/public/desktop/latest.json`）。
- **免管理员安装**：Per-User NSIS 安装包（约 4.3 MB），不弹 UAC 密码框；支持多租户 HTTPS 域名切换与离线中文友好重试页。

> 桌面悬浮快捷条按产品决议**暂缓**。

## 什么时候需要重新编译客户端？

| 改动范围 | 仓库与动作 |
|---|---|
| 后端 API、数据库、LLM/Prompt/Skill、飞书逻辑、**全部前端界面与交互（`web/`）** | 只需在 `social-worker` 仓 `commit + push + ./deploy.sh`；客户端刷新或重开即刻生效，**无需重编 `.exe`** |
| Rust 原生能力（`src-tauri/src/`）、ACL 权限（`permissions/`/`capabilities/`）、托盘/右键菜单/安装器、版本号、自动更新器 | 在本仓打 `v*` tag 推送，触发 GitHub Actions `windows-latest` 重编签名 NSIS 包并更新 `/api/public/desktop/latest.json` |

## 文档导航

- [需求与架构设计](docs/需求与架构设计.md) — 决议、架构、`window.SW_HOST` 完整契约（与 `src-tauri/src/bridge.rs` 对齐）与里程碑
- [实施记录](docs/实施记录.md) — `v0.1.0` 至 `v0.3.0` 推进日志、CI run 记录与服务端协同对齐

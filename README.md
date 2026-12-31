# social-worker-desktop · 社工工作台 Windows 桌面端（v0.7.0）

> WPS 精修回传、本地文件一键投喂、受控目录协作，给 frontline 社工的 Windows 桥梁。
> 面向一线社工、项目督导和机构管理员的社工工作台桌面客户端。

## 这是什么

社工工作台的 Windows 桌面客户端：在浏览器里就能用的 Web 工作台装进一个轻量 Tauri 壳，
额外提供 WPS 精修回传、资源管理器右键投喂、受控本地目录协作和 Ed25519 签名自动更新；
安装包仅约 4.5 MB，免管理员权限。

## 给谁用

- 一线社工（本地 WPS 精修、现场照片投喂）
- 项目督导（审阅批注、本地导出）
- 机构管理员（多活动文件协作、更新源发布）

## 为什么用桌面端而不是只用 Web

| 只用 Web | 加上桌面端 |
| --- | --- |
| WPS 精修需手动下载/上传 | 一键打开服务端交付物，保存后自动回传并打精修锁 |
| 照片/票据要逐张上传 | 资源管理器右键目录递归投喂收件箱 |
| 文件散落各处 | 受控白名单目录协作，系统敏感目录硬拦截 |
| 更新靠刷新页面 | Ed25519 签名无感自动更新 |

## 截图

![桌面端启动画面](docs/assets/splash-duo-preview.png)

## 下载与安装

- 最新安装包：https://shegong.me/sw-api/api/public/desktop/download/social-worker_0.7.0_x64-setup.exe
- 免管理员 NSIS 安装，约 4.5 MB，Windows 10/11。

## English

social-worker-desktop is the Windows client (Tauri 2 + Rust + WebView2) of social-worker: a lightweight shell that loads the web workbench and adds WPS round-trip editing, right-click folder upload to inbox, controlled local-directory collaboration, and signed auto-updates. ~4.5 MB NSIS installer, no admin rights required.

## 文档

- [需求与架构设计](docs/需求与架构设计.md) — 架构、`window.SW_HOST` 契约与本地磁盘白名单安全护栏
- [实施记录](docs/实施记录.md) — `v0.1.0` 至 `v0.7.0` 发版与更新源记录
- [产品备忘与灵感](docs/产品备忘与灵感.md) — Filee 风格拖拽环形菜单灵感与图标打磨备忘

## 技术栈

Tauri 2 / Rust / WebView2 / NSIS

---

## 核心能力（v0.7.0）

- **文件夹右键投喂 + 递归筛选上传（v0.7.0）**：资源管理器目录右键新增「发送到社工工作台」；`sw_upload_to_inbox` 对目录递归收集受支持文件（图片 / PDF / Office / 音频 / 文本），跳过 `~$` 临时文件与 `.`/`Thumbs.db`/`.DS_Store` 隐藏文件，整批上限 30 个，仍沿用原有白名单与路径安全校验。同时移除桌宠与启动页 1.2s 等待（Wave 1）。
- **安全与稳定性加固（v0.6.12）**：按窗口拆分最小权限（`main` / `settings`）并移除通配 `https://*/**`，启用非空 CSP；路径硬拦截覆盖 `\?UNC` / UNC / `\.` / 相对盘符并做 `canonicalize` 防符号链接逃逸；删除 `cmd /C start` 回退并限制安全文档扩展名白名单；共享 `reqwest` 仅允许同源重定向防 `x-token` 泄露；修复 `auto_sync_silent` 开关未生效与低运行时长 `Instant` panic；同步磁盘 I/O 迁至 `spawn_blocking`，遥测日志递归脱敏并丢弃非重试 4xx。
- **纯 v7 交付物 WPS 协同**（`sw_open_deliverable`）：一键用本地 WPS/Word/Excel 打开服务端资产；支持 `local_project_dir` + `activity_subdir`（经 `is_hard_blocked_path` 与 `effective_allowlist` 白名单校验，未授权安全回退缓存目录，杜绝多活动文件互覆盖）；保存稳定后自动回传 `wps-sync` 并打 `wps_edited` 精修锁。
- **目录与交互优化**：`sw_reveal_in_explorer` 正确解析 `'downloads'` / `'desktop'` 别名；精简系统托盘菜单（「打开工作台」「设置」「退出」）；启动页采用简洁品牌静态图，探测成功后立即进入工作台；自动更新增加 `AtomicBool` 防重入锁与下载开始日志。
- **收件箱直传与本地导出**：支持 `sw_upload_to_inbox`（资源管理器右键「发送到社工工作台」或拖拽批量投喂活动收件箱）、`sw_export_unit_to_local_dir`（导出服务单元 `.zip` 并安全解压至本地目录）。
- **受控本地磁盘协作**：默认白名单（桌面/下载 + 用户授权目录）内配合 AI 副驾查看目录/保存文件；硬拦截系统敏感目录与盘符根目录，禁止删除本地文件。见 [需求与架构设计.md](docs/需求与架构设计.md)。
- **事件提醒与自动化运维**：轮询 `/sw-api/api/client/events/poll` 弹 Windows 系统通知；脱敏日志上报（已移除旧版 v1–v6 遗留命令与远程调试轮询）；Ed25519 签名无感自动更新（更新源 `https://shegong.me/sw-api/api/public/desktop/latest.json`）。
- **免管理员安装**：Per-User NSIS 安装包（约 4.5 MB），无需 UAC 提权。

## 什么时候需要重新编译客户端？

| 改动范围 | 处理方式 |
| --- | --- |
| 后端 API、数据库、LLM/Prompt、飞书桥接、**全部前端界面与交互（`web/`）** | 仅在 `social-worker` 仓提交推送并 `./deploy.sh`；客户端刷新或重开即生效，**无需重编 `.exe`** |
| Rust 原生命令（`src-tauri/src/`）、权限（`permissions/`/`capabilities/`）、托盘/安装器、版本号、自动更新器 | 在本仓打 `v*` tag 推送，触发 GitHub Actions `windows-latest` 构建签名 NSIS 包，再用 `social-worker/scripts/publish_desktop_release.sh` 发布更新源 |

> GitHub Actions 对 `main` 分支配置了 `paths-ignore: ["**.md", "docs/**"]`，仅修改文档不会触发重复构建。

## 文档导航

- [需求与架构设计](docs/需求与架构设计.md) — 架构、`window.SW_HOST` 契约与本地磁盘白名单安全护栏
- [实施记录](docs/实施记录.md) — `v0.1.0` 至 `v0.7.0` 发版与更新源记录
- [产品备忘与灵感](docs/产品备忘与灵感.md) — Filee 风格拖拽环形菜单灵感与图标打磨备忘

## License

MIT — see [LICENSE](LICENSE).

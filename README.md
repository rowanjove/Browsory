<div align="center">

<img src="./public/icon-192.png" alt="Browsory 图标" width="88" height="88" />

# Browsory 浏览足迹

**在本机汇总、检索和整理多个浏览器的访问记录。**

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)
[![Release](https://img.shields.io/github/v/release/rowanjove/Browsory)](https://github.com/rowanjove/Browsory/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20x64-lightgrey.svg)

[English](./README_EN.md) · **简体中文**

</div>

---

Browsory 是一款面向 Windows 的本地桌面工具，把你分散在不同浏览器里的历史记录收进同一个加密归档里，方便检索、按站点与时间回看、整理研究笔记和统计分析。应用没有账户系统，默认不向开发者服务器发送任何浏览记录。

## 核心功能

- **记忆中心首页**：打开应用即可搜索标题、网址或关键词，一键查看今天、最近 7 天和收藏记录，并浏览最近访问、近期会话、关注主题与那年今日。共享屏幕前可一键隐藏首页动态（仅保留今日访问量和站点数）。
- **多浏览器汇总（发现与授权分离）**：支持 Chrome、Edge、Brave、Vivaldi、Opera、Arc、Firefox 和 Zen。扫描浏览器配置为只读操作，你可以为每个来源单独设置「一次性导入」「应用内采集」「无头计划采集」或「暂停」。读取时仅操作临时副本，不修改原库，也不会关闭正在运行的浏览器。
- **手动、应用内与计划同步**：支持手动同步、应用内增量监听，以及按需启用的 Windows 计划任务（仅同步已明确授权「无头计划采集」的来源）。关闭计划同步后会自动移除系统任务。数据源页提供健康检查与分段对账。
- **多路全文检索与统计分析**：结合 SQLite FTS5、trigram、中文短词与拼写候选检索标题、网址与本地归档正文；支持按浏览器、来源、精确域名（`site:`）、时间和收藏筛选，并在统计页查看访问趋势、时段分布与站点排行。
- **网页时光机**：从「浏览足迹 → 记录详情 → 网页时光机」读取当前公开网页的正文，预览后手动保存。也可粘贴文字、导入 UTF-8 HTML/TXT/MD（最多 4 MiB），或粘贴、附加一张 PNG 截图（最多 2 MiB、3200 万像素）。侧栏按标题和网址检索，按保存时间离线回看。仅在点击「读取当前网页」时直连原网址（含查询参数，不带浏览器 Cookie，不跟随跳转），不会后台采集。保存的是文字和所附截图，不包含网页脚本、样式与远程资源。无法从历史记录还原未保存的旧页面。重要快照请随保险库备份，执行「彻底遗忘此页」会清除关联快照。
- **研究工作区与版本化离线归档**：可将网页保存为不可变版本快照（离线阅读通过 HTML 白名单净化，阻断脚本与外联请求），支持附件内容去重、版本差异对比、工作区笔记整理、固定版本引用与研究包导出（默认排除隐藏和私密网址）。仓库 `extension/` 目录另附 Chrome/Edge MV3 剪藏扩展源码（需手动加载与独立本地宿主，未随安装包捆绑）。
- **加密保险库与可恢复性**：主库使用 SQLCipher 加密，支持 Windows 本机 DPAPI 自动保护或独立口令保护，配合恢复密钥确认、升级前自动校验备份以及隔离目录试恢复。从旧备份恢复时会自动重放遗忘记录并默认冻结原备份中的外部授权。
- **导入、导出与「彻底遗忘此页」**：支持导入 Google Takeout JSON 与外部 SQLite 历史库（导入前自动核对已删除排除记录）；支持导出 CSV、JSON 和 Excel；执行「彻底遗忘此页」前会先预览所有关联记录、归档与引用数量，确认后原子清理并防止后续重导复活。
- **默认关闭的可选功能**：
  - **本地主题建议**：自动整理可撤销的主题标签，不影响你手动添加或删除的标签。
  - **受控 AI 问答与语义检索**：支持配置本地或兼容 OpenAI 的模型服务；问答前先预览实际外发字段并由本地签发一次性确认凭证，可选仅发送协议与域名（不含路径与查询参数），自动排除私密、隐藏与内网记录并校验引用编号；语义检索按模型指纹隔离，无合格命中时自动退回词法检索。
  - **本地只读 MCP 短期授权**：提供限时只读授权管理（仅开放 `search` 与 `read_excerpt`，锁库即拒止，删除/合并工作区自动撤权；独立外部 MCP stdio 宿主进程尚未随安装包捆绑）。
  - **HTTPS WebDAV 加密备份**：支持检测服务器能力并将经本地验证的完整加密保险库包上传至你自己的 WebDAV 服务，强制使用独立同步密钥（与 WebDAV 登录密码分离），并支持空目录隔离解包恢复。多设备双向同步在界面中保持禁用，尚未开放。

## 界面预览

以下截图均使用合成示例数据截取。

![记忆中心](./docs/screenshots/home-zh.png)

![浏览足迹](./docs/screenshots/history-zh.png)

![研究工作区](./docs/screenshots/workspace-zh.png)

![数据洞察](./docs/screenshots/analytics-zh.png)

![数据源](./docs/screenshots/sources-zh.png)

![AI 助手](./docs/screenshots/ai-zh.png)

![系统设置](./docs/screenshots/settings-zh.png)

## 下载与使用

从 [GitHub Releases](https://github.com/rowanjove/Browsory/releases) 下载 Windows x64 安装包或便携版。运行应用需要 Microsoft Edge WebView2 Runtime。

- **安装版**：运行 `Browsory_<version>_x64-setup.exe`，数据保存在当前 Windows 用户的数据目录。
- **便携版**：解压后保留程序旁的 `portable.txt`，所有数据保存在同级 `data` 目录。

## 从源码构建

环境要求：Node.js 20.19+、pnpm 12.30.1+、Rust 1.90+ 及 Windows C++ 构建工具。

```powershell
git clone https://github.com/rowanjove/Browsory.git
cd Browsory
pnpm install --frozen-lockfile
pnpm tauri dev
```

构建 Windows 安装包与便携版：

```powershell
pnpm build:windows
```

## 隐私与安全说明

- 可选的 **4 位数字 PIN** 仅用于锁定应用界面，不替代数据库加密；数据库加密由本机 DPAPI 或独立口令及恢复密钥保护。独立口令模式不会隐式写入本机自动解封。
- 从旧版明文库迁移后，原明文备份会保留到你在设置中手动退役。删除文件不等同于 SSD 物理擦除。
- CSV、JSON 和 Excel 导出文件不由保险库加密，请妥善保存；诊断支持包默认不包含原始日志，导出前可预览全部脱敏内容。
- Browsory 不会修改、删除或强制关闭你的浏览器。完整说明见 [隐私与安全说明](./docs/PRIVACY.md)。

## 许可证

Browsory 使用 Apache License 2.0，完整文本见 [LICENSE](./LICENSE)。第三方组件与随附原生库的许可及版权声明见 [NOTICE](./NOTICE) 和 [第三方组件与许可](./docs/THIRD_PARTY_NOTICES.md)。

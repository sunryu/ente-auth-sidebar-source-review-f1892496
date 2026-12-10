# Ente Auth Sidebar

Ente Auth Sidebar 是 Windows 11 x64 桌面侧栏。它通过 WebView2 打开 Ente Auth 官方网页，支持四边吸附、自由浮动、自动展开和收回。

## 编译 Windows x64

准备 Node.js 24 LTS、Rust stable x64 MSVC，以及含 C++ 桌面开发工具和 Windows SDK 的 Visual Studio 2022 Build Tools。以下命令在仓库根目录的 x64 Developer PowerShell 中运行。

```powershell
npm.cmd ci
npm.cmd run app:package
```

安装包、便携 ZIP 和 SHA-256 清单输出到 `src-tauri/target/release/artifacts`。只需编译应用时可运行 `npm.cmd run app:build`。首次打包需要联网下载 WiX 工具，运行应用需要 Microsoft Edge WebView2 Evergreen Runtime。

## 安装和数据目录

- **MSI 安装版** 默认安装到 `%ProgramFiles%\Ente Auth Sidebar`。安装时需管理员权限，平时从开始菜单以普通权限打开。每个 Windows 账户的设置和 WebView2 资料位于 `%LOCALAPPDATA%\io.github.enteauthsidebar\Data`。
- **便携版** 完整解压到可写目录，再打开 `ente-auth-sidebar.exe`。设置及 WebView2 资料位于程序旁的 `Data`。

从旧 EXE 安装版切换时，先卸载旧版并保留应用数据。新版从旧版默认位置尝试导入侧栏设置，首次使用时需重新登录 Ente。

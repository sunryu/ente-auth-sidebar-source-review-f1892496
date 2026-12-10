# Ente Auth Sidebar 便携版

适用于 Windows 11 x64，使用 Microsoft Edge WebView2 Evergreen Runtime。

1. 将 ZIP 完整解压到可写目录。
2. 运行 `ente-auth-sidebar.exe`。默认可从屏幕边缘或托盘图标打开侧栏。
3. 从托盘菜单选择「退出」结束运行。

程序根据同目录的空文件 `portable.mode` 使用便携模式，将窗口位置、设置和 WebView2 资料保存在 `Data`。升级前从托盘退出，再用新版 ZIP 的程序文件替换旧文件。保留原来的 `Data` 和 `portable.mode`，重新启动即可读取配置。

便携模式使用独立的单实例和数据目录。Windows 登录启动选项只在安装版提供。同一桌面同时打开多份程序时，全局快捷键可能被已运行的实例占用，托盘仍可使用。

WebView2 保存的密码和会话依赖 Windows 用户和设备的保护。换设备或 Windows 账户后，准备重新登录 Ente。便携目录中可能含有敏感信息，请在本人控制的可写位置使用。

系统缺少运行时时，请安装微软提供的 [WebView2 Evergreen Runtime](https://developer.microsoft.com/microsoft-edge/webview2/#download-section)。

DevKit v0.2.0 — 一键安装 / 更新 / 卸载开发环境

双击 DevKit.app 即可启动，浏览器会自动打开 http://localhost:8787/。
如需换端口：在终端执行 DEVKIT_PORT=8788 open /path/to/DevKit.app
停止服务：在 Dock 中退出 DevKit，或在终端执行 pkill -f 'DevKit.app/Contents/Resources/devkit'。

本 App 是编译好的独立程序：最终用户不需要安装 Rust、cargo、Node.js，
也不需要 web/dist 目录；页面已嵌入可执行文件。
安装 / 卸载 / 更新操作默认 dry-run，确认后才真正改动系统。

日志与缓存写在用户主目录下的 .devkit 文件夹。

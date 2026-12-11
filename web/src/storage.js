// 用户选择本地持久化：记住的是「用户上次主动选过的值」，不是系统预设默认。
// 首次访问时全部为空，刷新/重开页面后回填上次选择，减少重复操作。

const KEY = 'devkit:selections'

const DEFAULTS = {
  view: 'wizard',        // 视图：wizard（安装 / 更新向导）/ uninstall（卸载中心）
  network: '',           // 网络环境：domestic（国内）/ overseas（海外）
  target: '',            // 目标：sys:git / sys:brew / sys:xcode / sys:clt / node / go / java / python / rust
  operation: 'install',  // 操作：install / update（卸载已迁移到卸载中心）
  manager: '',           // 系统包管理器
  versionManager: '',    // 版本工具
  versionMajor: '',      // 大版本（版本线，如 22 / 1.24 / 3.12 / 21）
  versionMinor: '',      // 小版本（该版本线下的精确版本，为空表示使用大版本默认）
  version: '',           // 最终传给安装命令的版本
  source: '',            // 下载源
  installMethod: '',     // 版本工具安装方式
  brewSource: '',        // Homebrew 源
  gitMethod: '',         // Git 安装方式
  gitVersion: '',        // Git 版本
  xcodeVersion: '',      // Xcode 版本
  updateTarget: '',      // 更新项
  javaVersion: '21',     // Java 大版本
}

export function loadSelections() {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return { ...DEFAULTS }
    const parsed = JSON.parse(raw)
    return { ...DEFAULTS, ...parsed }
  } catch {
    return { ...DEFAULTS }
  }
}

export function saveSelections(partial) {
  try {
    const current = loadSelections()
    localStorage.setItem(KEY, JSON.stringify({ ...current, ...partial }))
  } catch {
    // localStorage 不可用时静默降级，不影响主流程
  }
}

<script setup>
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import ConfigForm from './components/ConfigForm.vue'
import CommandPreview from './components/CommandPreview.vue'
import LogPanel from './components/LogPanel.vue'
import UninstallCenter from './components/UninstallCenter.vue'
import { loadSelections, saveSelections } from './storage'

const saved = loadSelections()
const status = ref({ os: '检测中…', tools: [], managers: [], node: {}, go: {}, java: {}, python: {}, mac: null, brew_source: {}, system: {}, git: {}, uninstall: {}, update: {} })

// 视图：wizard（安装 / 更新向导）与 uninstall（卸载中心）。卸载不再混在向导里，避免两套机制并存。
const view = ref(saved.view === 'uninstall' ? 'uninstall' : 'wizard')
// 任务结束后递增，通知卸载中心重新扫描，让列表反映真实状态。
const uninstallRefreshKey = ref(0)

// 全局网络环境：domestic（国内镜像）/ overseas（海外官方）。切换时联动各源为对应推荐值。
const network = ref(saved.network === 'overseas' ? 'overseas' : 'domestic')

// 统一配置：目标（系统准备 + 各语言）、操作、以及各目标下的二级选项。
const target = ref(saved.target || '')
const operation = ref(saved.operation || 'install')
const manager = ref(saved.manager || '')
const versionManager = ref(saved.versionManager || '')
const versionMajor = ref(saved.versionMajor || '')
const versionMinor = ref(saved.versionMinor || '')
const version = ref(saved.version || '')
const source = ref(saved.source || '')
const installMethod = ref(saved.installMethod || '')
const brewSource = ref(saved.brewSource || '')
const gitMethod = ref(saved.gitMethod || '')
const gitVersion = ref(saved.gitVersion || '')
const xcodeVersion = ref(saved.xcodeVersion || '')
const updateTarget = ref(saved.updateTarget || '')
const javaVersion = ref(saved.javaVersion ? Number(saved.javaVersion) : 21)
const dryRun = ref(false)
const busy = ref(false)
const cancelling = ref(false)
const error = ref('')

// 预览结果：命令、说明、警告。
const plan = ref({ description: '', features: [], commands: [], warnings: [] })
const planLoading = ref(false)

// 任务 / 日志。
const activeJob = ref(null)
const viewedJob = ref(null)
const history = ref([])
const ACTIVE_JOB_KEY = 'devkit:active-job'
let timer = null

// 命令区空态提示：区分「确实没有可更新的项」与「配置未齐全」，避免用户对灰色按钮困惑。
const emptyHint = computed(() => {
  if (!target.value) return '请先在上方选择目标，命令会自动生成。'
  if (planLoading.value) return ''
  // Maven 没有版本管理器，不适用「检测可更新项」的判断。
  if (target.value === 'maven') return '正在生成命令…'
  if (operation.value === 'update') {
    const opts = (status.value.update?.options || []).filter(
      (o) => o.installed && o.supported && o.language === langName(target.value),
    )
    return opts.length ? '正在生成更新命令…' : '当前目标没有检测到可更新的版本管理器。可切换到已安装的语言，或先执行安装。'
  }
  return '正在生成命令…'
})

const isMac = computed(() => status.value.os === 'macOS')
const isWindows = computed(() => status.value.os === 'Windows')
const osLabel = computed(() => {
  if (status.value.os === 'macOS') {
    return `macOS${status.value.mac?.arch_label ? ' · ' + status.value.mac.arch_label : ''}`
  }
  return status.value.os || '检测中…'
})

// 版本列表由后端从国内镜像动态拉取并缓存；加载后合并进对应语言的 status。
const loadedVersions = ref({})
const versionLoading = ref(false)

async function loadVersions(lang, force = false) {
  if (!lang || (loadedVersions.value[lang] && !force)) return
  if (force) versionLoading.value = true
  try {
    const url = `/api/versions/${lang}${force ? '?refresh=1' : ''}`
    const response = await fetch(url)
    if (!response.ok) return
    const data = await response.json()
    const versions = (data.versions || []).map((v) => (typeof v === 'string' ? v : v.version))
    loadedVersions.value = { ...loadedVersions.value, [lang]: true }
    status.value = {
      ...status.value,
      [lang]: { ...(status.value[lang] || {}), versions, versionSource: data.source || '' },
    }
  } catch { /* 拉取失败保留内置兜底版本 */ }
  finally {
    if (force) versionLoading.value = false
  }
}

// 「获取全部版本」按钮：跳过缓存，实时重新拉取当前语言的全部版本。
function refreshVersions() {
  const lang = target.value && !target.value.startsWith('sys:') ? target.value : ''
  if (lang) loadVersions(lang, true)
}

// 下载源可达性探测：调用后端并发检测所有源，标记被墙 / 失效的项。
const sourceHealth = ref(null)
const sourceChecking = ref(false)
async function checkSources() {
  if (sourceChecking.value) return
  sourceChecking.value = true
  try {
    const response = await fetch('/api/sources/check')
    if (response.ok) {
      sourceHealth.value = await response.json()
      autoFixBlockedSource()
    }
  } catch { /* 探测失败时保留上次结果 */ }
  finally {
    sourceChecking.value = false
  }
}

// 若当前选中的源被检测为不可达，自动切换到同类可达源，避免"选了国内加速却连不上"。
// 只在国内环境、且确实存在可达替代时纠正；海外源和没有替代的情况保持用户原选择。
function autoFixBlockedSource() {
  if (network.value !== 'domestic' || operation.value !== 'install') return
  const results = sourceHealth.value?.results || []
  const bad = (category, id) => results.find((h) => h.category === category && h.id === id)?.reachable === false
  const okIds = (category) => results.filter((h) => h.category === category && h.reachable).map((h) => h.id)

  // 语言下载源
  const lang = target.value && !target.value.startsWith('sys:') ? target.value : ''
  if (lang && source.value && bad(lang, source.value)) {
    const replacement = okIds(lang).find((id) => id !== 'official') || okIds(lang)[0]
    if (replacement) source.value = replacement
  }
  // Homebrew 源
  if (target.value === 'sys:brew' && brewSource.value && bad('brew', brewSource.value)) {
    const replacement = okIds('brew').find((id) => id !== 'official') || okIds('brew')[0]
    if (replacement) brewSource.value = replacement
  }
}

async function loadStatus() {
  try {
    const response = await fetch(`/api/status?java_version=${javaVersion.value}`)
    if (!response.ok) throw new Error('状态接口请求失败')
    status.value = await response.json()
    // 为四种语言补充动态版本列表（不阻塞页面渲染）。
    ;['node', 'go', 'java', 'python'].forEach(loadVersions)
  } catch (requestError) {
    error.value = requestError.message
  }
}

// 从选项列表里挑一个兜底值（推荐项优先，否则第一项）。字段未带出时用它保证命令仍可生成。
function pickFrom(list) {
  if (!Array.isArray(list) || !list.length) return ''
  const item = list.find((x) => x.recommended) || list[0]
  return item.id || item.dir || item.version || ''
}

const LANG_NAMES = { node: 'Node', go: 'Go', java: 'Java', python: 'Python', rust: 'Rust' }
function langName(id) { return LANG_NAMES[id] || '' }

// 两级版本选择：Node / Java 按第一段（22、21）分组，Go / Python 按前两段（1.24、3.12）分组。
// 这样「大版本」是用户通常理解的版本线，「小版本」是该版本线下的精确发行版。
const VERSION_LANGUAGES = ['node', 'go', 'java', 'python']
function majorOf(lang, value) {
  const parts = String(value || '').split('.')
  if (lang === 'go' || lang === 'python') return parts.slice(0, 2).join('.')
  return parts[0] || ''
}
function compareVersionDesc(a, b) {
  const left = String(a).split('.').map(Number)
  const right = String(b).split('.').map(Number)
  for (let i = 0; i < Math.max(left.length, right.length); i += 1) {
    const diff = (right[i] || 0) - (left[i] || 0)
    if (diff) return diff
  }
  return 0
}

const currentVersionLang = computed(() =>
  target.value && !target.value.startsWith('sys:') && VERSION_LANGUAGES.includes(target.value) ? target.value : '',
)
const allVersionOptions = computed(() => status.value[currentVersionLang.value]?.versions || [])
const majorOptions = computed(() => {
  const lang = currentVersionLang.value
  const map = new Map()
  for (const value of allVersionOptions.value) {
    const major = majorOf(lang, value)
    if (!major) continue
    if (!map.has(major)) map.set(major, [])
    if (value !== major) map.get(major).push(value)
  }
  return Array.from(map.keys())
    .sort(compareVersionDesc)
    .map((value) => ({ value, label: value, exactCount: map.get(value).length }))
})
const minorOptions = computed(() => {
  const lang = currentVersionLang.value
  const major = versionMajor.value
  if (!lang || !major) return []
  return allVersionOptions.value
    .filter((value) => value !== major && majorOf(lang, value) === major)
    .sort(compareVersionDesc)
})
const exactVersionCount = computed(() => allVersionOptions.value.filter((value) => value !== majorOf(currentVersionLang.value, value)).length)
const versionSource = computed(() => status.value[currentVersionLang.value]?.versionSource || '')

// 版本列表或语言变化后，修正两级选择与最终版本的一致性。
// 已保存的精确版本仍有效时保留，否则回退到「使用大版本默认」。
watch(
  [target, versionManager, () => status.value[currentVersionLang.value]?.versions],
  () => {
    const lang = currentVersionLang.value
    if (!lang) return
    const majors = majorOptions.value.map((item) => item.value)
    if (!majors.length) return

    let major = versionMajor.value
    if (!major || !majors.includes(major)) {
      const derived = version.value ? majorOf(lang, version.value) : ''
      major = majors.includes(derived) ? derived : majors[0]
      versionMajor.value = major
    }

    const minors = minorOptions.value
    let minor = versionMinor.value
    if (minor && !minors.includes(minor)) minor = ''
    if (!minor && version.value && version.value !== major && majors.includes(majorOf(lang, version.value))) {
      minor = version.value
    }
    versionMinor.value = minor
    version.value = minor || major

    if (lang === 'java') {
      const number = Number(String(major).split('.')[0])
      if (number >= 8 && number <= 27) javaVersion.value = number
    }
  },
  { immediate: true },
)

function versionManagerList(lang) {
  if (lang === 'node') return status.value.node?.version_managers || []
  return status.value[lang]?.managers || []
}
function sourceList(lang) {
  if (lang === 'node') return status.value.node?.registries || []
  return status.value[lang]?.mirrors || []
}

// 根据当前目标/操作/环境，构造预览请求。返回 null 表示配置尚未齐全。
function buildRequest() {
  if (!target.value || !operation.value) return null
  const sys = target.value.startsWith('sys:')
  const lang = sys ? '' : target.value
  const q = (params) => new URLSearchParams(Object.entries(params).filter(([, v]) => v !== '' && v != null)).toString()

  // Maven 的「切换镜像源」：只重写 ~/.m2/settings.xml，不重装本体。
  if (operation.value === 'switch' && target.value === 'maven') {
    const mavenSource = source.value || pickFrom(status.value.maven?.mirrors)
    if (!mavenSource) return null
    return {
      endpoint: `/api/maven/plan?${q({ action: 'switch', mirror: mavenSource })}`,
      method: 'GET',
    }
  }
  // Maven 的「更新」：把本体升级到所选版本（强制重新获取）并同步镜像。
  if (operation.value === 'update' && target.value === 'maven') {
    const mavenSource = source.value || pickFrom(status.value.maven?.mirrors)
    if (!mavenSource) return null
    return {
      endpoint: `/api/maven/plan?${q({
        action: 'update',
        mirror: mavenSource,
        version: version.value || '3.9.16',
        method: installMethod.value || 'binary',
        network: network.value,
      })}`,
      method: 'GET',
    }
  }
  if (operation.value === 'update') {
    let upTarget = updateTarget.value
    if (!upTarget) {
      const match = (status.value.update?.options || []).find(
        (o) => o.installed && o.supported && o.language === langName(target.value),
      )
      if (match) upTarget = match.id
    }
    if (!upTarget) return null
    return {
      endpoint: '/api/update/plan',
      method: 'POST',
      body: { targets: [upTarget], dry_run: true },
    }
  }

  // 安装 - 系统准备
  if (target.value === 'sys:clt') return { endpoint: '/api/system/clt/plan', method: 'GET' }
  if (target.value === 'sys:brew') {
    const src = brewSource.value || pickFrom(status.value.brew_source?.sources)
    if (!src) return null
    return {
      endpoint: `/api/system/brew/plan`,
      method: 'POST',
      body: { source: src, dry_run: false },
    }
  }
  if (target.value === 'sys:xcode') {
    const ver = xcodeVersion.value || pickFrom(status.value.system?.xcode_options)
    if (!ver) return null
    return {
      endpoint: '/api/system/xcode/plan',
      method: 'POST',
      body: { version: ver, dry_run: false },
    }
  }
  if (target.value === 'sys:git') {
    const gm = gitMethod.value || pickFrom(status.value.git?.install_methods)
    if (!gm) return null
    const mirror = gm === 'mirror' ? (source.value || pickFrom(status.value.git?.mirrors)) : undefined
    const ver = gm === 'mirror' ? (gitVersion.value || pickFrom(status.value.git?.versions)) : undefined
    const bs = gm === 'brew' ? (brewSource.value || pickFrom(status.value.brew_source?.sources)) : undefined
    if (gm === 'mirror' && (!mirror || !ver)) return null
    if (gm === 'brew' && !bs) return null
    return {
      endpoint: '/api/system/git/plan',
      method: 'POST',
      body: {
        method: gm,
        mirror,
        version: ver,
        brew_source: bs,
        dry_run: false,
      },
    }
  }

  // 安装 - 语言：所有字段都从状态兜底，任何一项未带出也不置灰。
  // 注意：语言安装的 execute 是从预览 endpoint 的 query 解析参数的，故兜底值会自动带到执行。
  const mgr = manager.value || pickFrom(status.value.managers)
  const vm = versionManager.value || pickFrom(versionManagerList(lang))
  const src = source.value || pickFrom(sourceList(lang))
  if (!mgr) return null
  if (lang === 'node') {
    if (!vm || !src) return null
    const params = {
      manager: mgr,
      version_manager: vm,
      node_version: version.value || '22',
      registry: src,
      network: network.value,
    }
    if (mgr === 'brew') params.brew_source = brewSource.value || pickFrom(status.value.brew_source?.sources)
    // brew + fnm 未安装时需显式安装方式，新页面默认 binary（海外为 script 由后端兜底）
    if (mgr === 'brew' && vm === 'fnm' && !status.value.node?.fnm_installed) {
      params.fnm_install_method = installMethod.value || 'binary'
    }
    return { endpoint: `/api/node/plan?${q(params)}`, method: 'GET' }
  }
  if (lang === 'go') {
    if (!vm || !src) return null
    const params = {
      manager: mgr,
      version_manager: vm,
      go_version: version.value || '1.24.0',
      mirror: src,
      network: network.value,
    }
    if (vm === 'g') params.install_method = installMethod.value || 'binary'
    return { endpoint: `/api/go/plan?${q(params)}`, method: 'GET' }
  }
  if (lang === 'java') {
    if (!vm || !src) return null
    const params = {
      manager: mgr,
      version_manager: vm,
      java_version: String(javaVersion.value),
      mirror: src,
      network: network.value,
    }
    // 选了小版本时，用后端支持的 dist_version 覆盖默认的「21-tem / temurin@21」。
    const exact = version.value && version.value !== versionMajor.value ? version.value : ''
    if (exact && vm === 'sdkman') params.dist_version = `${exact}-tem`
    else if (exact && vm === 'jabba') params.dist_version = `temurin@${exact}`
    params.install_method = installMethod.value || 'proxy'
    return { endpoint: `/api/java/plan?${q(params)}`, method: 'GET' }
  }
  if (lang === 'maven') {
    const params = {
      method: installMethod.value || 'binary',
      version: version.value || '3.9.16',
      mirror: src,
      network: network.value,
    }
    return { endpoint: `/api/maven/plan?${q(params)}`, method: 'GET' }
  }
  if (lang === 'python') {
    if (!vm || !src) return null
    const params = {
      manager: mgr,
      version_manager: vm,
      python_version: version.value || '3.12',
      mirror: src,
      network: network.value,
    }
    params.install_method = installMethod.value || 'proxy'
    return { endpoint: `/api/python/plan?${q(params)}`, method: 'GET' }
  }
  // rust 及其他：通用安装。java_version 仅对 Java 有意义，
  // 传给其它工具会因残留的 Java 版本（如 16）触发后端 400。
  return {
    endpoint: `/api/plan?${q({ manager: mgr, tool: lang })}`,
    method: 'GET',
  }
}

let planSeq = 0
async function loadPlan() {
  const seq = ++planSeq
  const req = buildRequest()
  if (!req) {
    // 只有最后一次请求才允许清空，避免旧的空结果覆盖正在生成的新命令。
    if (seq === planSeq) plan.value = { description: '', features: [], commands: [], warnings: [] }
    return
  }
  planLoading.value = true
  try {
    const options = { method: req.method }
    if (req.method === 'POST') {
      options.headers = { 'Content-Type': 'application/json' }
      options.body = JSON.stringify(req.body)
    }
    const response = await fetch(req.endpoint, options)
    const data = await response.json()
    if (seq !== planSeq) return  // 已有更新的请求，丢弃本次过期结果
    if (!response.ok) throw new Error(data.error || '预览失败')
    plan.value = data
  } catch (requestError) {
    if (seq !== planSeq) return
    plan.value = { description: '', features: [], commands: [], warnings: [] }
    error.value = requestError.message
  } finally {
    if (seq === planSeq) planLoading.value = false
  }
}

function execute() {
  if (busy.value || cancelling.value || !plan.value.commands?.length) return
  const req = buildRequest()
  if (!req) return
  // 把预览请求转换成执行请求：plan 端点换成 setup/execute/install，注入 dry_run。
  let endpoint = req.endpoint
  let body = req.body || null
  let method = req.method
  const lang = target.value.startsWith('sys:') ? '' : target.value
  if (operation.value === 'switch' && target.value === 'maven') {
    endpoint = '/api/maven/switch'
    method = 'POST'
    body = Object.fromEntries(new URLSearchParams(req.endpoint.split('?')[1] || ''))
    body.dry_run = dryRun.value
  } else if (operation.value === 'update' && target.value === 'maven') {
    // Maven 更新走 setup（action=update）：强制重新获取本体并同步镜像。
    endpoint = '/api/maven/setup'
    method = 'POST'
    body = Object.fromEntries(new URLSearchParams(req.endpoint.split('?')[1] || ''))
    body.dry_run = dryRun.value
  } else if (operation.value === 'update') {
    endpoint = '/api/update/execute'
    body = { ...req.body, dry_run: dryRun.value }
  } else if (target.value === 'sys:clt') {
    endpoint = '/api/system/clt/install'
    method = 'POST'
    body = { dry_run: dryRun.value }
  } else if (target.value === 'sys:brew') {
    endpoint = '/api/system/brew/install'
    body = { ...req.body, dry_run: dryRun.value }
  } else if (target.value === 'sys:xcode') {
    endpoint = '/api/system/xcode/install'
    body = { ...req.body, dry_run: dryRun.value }
  } else if (target.value === 'sys:git') {
    endpoint = '/api/system/git/install'
    body = { ...req.body, dry_run: dryRun.value }
  } else if (lang === 'node') {
    endpoint = '/api/node/setup'
    method = 'POST'
    const query = new URLSearchParams(req.endpoint.split('?')[1] || '')
    body = Object.fromEntries(query)
    body.dry_run = dryRun.value
  } else if (lang === 'go') {
    endpoint = '/api/go/setup'
    method = 'POST'
    body = Object.fromEntries(new URLSearchParams(req.endpoint.split('?')[1] || ''))
    body.dry_run = dryRun.value
  } else if (lang === 'java') {
    endpoint = '/api/java/setup'
    method = 'POST'
    body = Object.fromEntries(new URLSearchParams(req.endpoint.split('?')[1] || ''))
    body.java_version = javaVersion.value
    body.dry_run = dryRun.value
  } else if (lang === 'python') {
    endpoint = '/api/python/setup'
    method = 'POST'
    body = Object.fromEntries(new URLSearchParams(req.endpoint.split('?')[1] || ''))
    body.dry_run = dryRun.value
  } else if (lang === 'maven') {
    endpoint = '/api/maven/setup'
    method = 'POST'
    body = Object.fromEntries(new URLSearchParams(req.endpoint.split('?')[1] || ''))
    body.dry_run = dryRun.value
  } else {
    endpoint = '/api/install'
    method = 'POST'
    // 与预览保持一致：从预览 query 解析兜底后的 manager，避免预览有命令但执行缺参。
    const query = Object.fromEntries(new URLSearchParams(req.endpoint.split('?')[1] || ''))
    body = {
      manager: query.manager || manager.value,
      tools: [lang],
      java_version: javaVersion.value,
      dry_run: dryRun.value,
    }
  }

  submitJob({ endpoint, method, body })
}

// 提交任务并接入轮询：向导执行与卸载中心共用同一套任务/日志链路。
function submitJob({ endpoint, method = 'POST', body = null }) {
  busy.value = true
  error.value = ''
  fetch(endpoint, {
    method,
    headers: method === 'POST' ? { 'Content-Type': 'application/json' } : undefined,
    body: method === 'POST' ? JSON.stringify(body) : undefined,
  })
    .then((response) => response.json().then((data) => ({ ok: response.ok, data })))
    .then(({ ok, data }) => {
      if (!ok) throw new Error(data.error || '任务提交失败')
      const next = { id: data.id, status: 'running', logs: [], title: '正在执行…', created_at: Math.floor(Date.now() / 1000) }
      activeJob.value = next
      viewedJob.value = next
      localStorage.setItem(ACTIVE_JOB_KEY, data.id)
      pollJob()
      loadHistory()
    })
    .catch((requestError) => {
      error.value = requestError.message
      busy.value = false
    })
}

// 卸载中心触发执行：请求体已由组件按勾选项组装好。
function runUninstall(payload) {
  if (busy.value || cancelling.value) return
  submitJob({ endpoint: payload.endpoint, method: 'POST', body: payload.body })
}

// 取消当前任务：后端会终止子进程并阻止后续步骤，返回时任务已处于 cancelled。
async function cancelExecution() {
  const id = activeJob.value?.id
  if (!id || cancelling.value || activeJob.value?.status !== 'running') return
  cancelling.value = true
  error.value = ''
  try {
    const response = await fetch(`/api/jobs/${id}/cancel`, { method: 'POST' })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || '取消失败')
    activeJob.value = { ...activeJob.value, ...data, id: data.id || id }
    if (viewedJob.value?.id === id) viewedJob.value = { ...viewedJob.value, ...data, id: data.id || id }
    clearTimeout(timer)
    busy.value = false
    uninstallRefreshKey.value += 1
    await loadHistory()
  } catch (requestError) {
    error.value = requestError.message
  } finally {
    cancelling.value = false
  }
}

async function fetchJob(id) {
  const response = await fetch(`/api/jobs/${id}`)
  if (!response.ok) throw new Error('任务状态获取失败')
  const data = await response.json()
  return { ...data, id: data.id || id }
}

function pollJob() {
  clearTimeout(timer)
  timer = setTimeout(async () => {
    const id = activeJob.value?.id
    if (!id) { busy.value = false; return }
    try {
      const data = await fetchJob(id)
      activeJob.value = { ...activeJob.value, ...data }
      if (viewedJob.value?.id === id) viewedJob.value = { ...viewedJob.value, ...data }
      if (data.status === 'running') {
        pollJob()
      } else {
        busy.value = false
        // 无论成败都重新扫描卸载清单：部分删除也可能已经发生，列表要反映真实状态。
        uninstallRefreshKey.value += 1
        await loadHistory()
        if (data.status === 'succeeded') await loadStatus()
      }
    } catch (requestError) {
      error.value = requestError.message
      busy.value = false
    }
  }, 600)
}

async function loadHistory() {
  try {
    const response = await fetch('/api/jobs')
    if (response.ok) history.value = await response.json()
  } catch { /* 历史失败不影响主流程 */ }
}

// 删除单条日志：成功后刷新历史；若删的是当前查看的，清空查看态避免还在显示已删内容。
async function deleteJobLog(id) {
  try {
    const response = await fetch(`/api/jobs/${encodeURIComponent(id)}`, { method: 'DELETE' })
    if (!response.ok) {
      const data = await response.json().catch(() => ({}))
      throw new Error(data.error || '删除失败')
    }
    if (viewedJob.value?.id === id) viewedJob.value = null
    if (activeJob.value?.id === id) activeJob.value = null
    localStorage.removeItem(ACTIVE_JOB_KEY)
    await loadHistory()
  } catch (requestError) {
    error.value = requestError.message
  }
}

// 一键清空已结束的历史日志（运行中的会被后端保留）。
async function clearJobLogs() {
  try {
    const response = await fetch('/api/jobs', { method: 'DELETE' })
    if (!response.ok) throw new Error('清空失败')
    viewedJob.value = null
    activeJob.value = null
    localStorage.removeItem(ACTIVE_JOB_KEY)
    await loadHistory()
  } catch (requestError) {
    error.value = requestError.message
  }
}

async function viewJob(id) {
  if (!id || id === viewedJob.value?.id) return
  try {
    viewedJob.value = await fetchJob(id)
  } catch (requestError) {
    error.value = requestError.message
  }
}

async function restoreJob() {
  const savedId = localStorage.getItem(ACTIVE_JOB_KEY)
  if (!savedId) return
  try {
    const data = await fetchJob(savedId)
    activeJob.value = data
    viewedJob.value = data
    if (data.status === 'running') {
      busy.value = true
      pollJob()
    }
  } catch {
    localStorage.removeItem(ACTIVE_JOB_KEY)
  }
}

// 用户选择持久化：刷新后回填。
watch(
  [view, network, target, operation, manager, versionManager, versionMajor, versionMinor, version, source, installMethod,
   brewSource, gitMethod, gitVersion, xcodeVersion, updateTarget, javaVersion],
  () => {
    saveSelections({
      view: view.value,
      network: network.value,
      target: target.value,
      operation: operation.value,
      manager: manager.value,
      versionManager: versionManager.value,
      versionMajor: versionMajor.value,
      versionMinor: versionMinor.value,
      version: version.value,
      source: source.value,
      installMethod: installMethod.value,
      brewSource: brewSource.value,
      gitMethod: gitMethod.value,
      gitVersion: gitVersion.value,
      xcodeVersion: xcodeVersion.value,
      updateTarget: updateTarget.value,
      javaVersion: String(javaVersion.value),
    })
  },
)

// 关键配置变化后自动刷新命令预览。
watch(
  [target, operation, manager, versionManager, versionMajor, versionMinor, version, source, installMethod,
   brewSource, gitMethod, gitVersion, xcodeVersion, updateTarget, javaVersion, network],
  () => { error.value = ''; loadPlan() },
  { deep: true },
)

// 切回向导时，卸载已迁移到卸载中心，残留的 uninstall 操作要回落为安装。
watch(view, (value) => {
  if (value === 'wizard' && operation.value === 'uninstall') operation.value = 'install'
})

onMounted(async () => {
  if (operation.value === 'uninstall') operation.value = 'install'
  await loadStatus()
  // 回填了上次选择时，主动预览一次命令（watch 默认非 immediate，首次不会触发）。
  if (target.value) await loadPlan()
  await loadHistory()
  await restoreJob()
  // 源探测较慢（约 8 秒），放后台执行不阻塞首屏；用户也可点「检测源」手动刷新。
  checkSources()
})
onUnmounted(() => clearTimeout(timer))
</script>

<template>
  <div class="app-shell">
    <header class="hero">
      <div class="brand-row">
        <div class="brand"><span class="brand-mark">dk</span> devkit</div>
        <span class="platform-chip">{{ osLabel }}</span>
      </div>
      <h1>开发环境，一步到位</h1>
      <p class="hero-sub">选择目标与操作，命令自动生成，确认后执行。全程考虑国内 / 海外网络环境。</p>
    </header>

    <main class="workspace">
      <nav class="view-tabs">
        <button :class="{ active: view === 'wizard' }" @click="view = 'wizard'">安装 / 更新</button>
        <button :class="{ active: view === 'uninstall' }" @click="view = 'uninstall'">卸载中心</button>
      </nav>

      <template v-if="view === 'wizard'">
        <ConfigForm
          :status="status"
          :network="network"
          :is-mac="isMac"
          :is-windows="isWindows"
          :target="target"
          :operation="operation"
          :manager="manager"
          :version-manager="versionManager"
          :version-major="versionMajor"
          :version-minor="versionMinor"
          :major-options="majorOptions"
          :minor-options="minorOptions"
          :version-source="versionSource"
          :exact-version-count="exactVersionCount"
          :version="version"
          :source="source"
          :install-method="installMethod"
          :brew-source="brewSource"
          :git-method="gitMethod"
          :git-version="gitVersion"
          :xcode-version="xcodeVersion"
          :update-target="updateTarget"
          :java-version="javaVersion"
          :dry-run="dryRun"
          :busy="busy"
          :source-health="sourceHealth"
          :source-checking="sourceChecking"
          :version-loading="versionLoading"
          @refresh-versions="refreshVersions"
          @check-sources="checkSources"
          @update:network="network = $event"
          @update:target="target = $event"
          @update:operation="operation = $event"
          @update:manager="manager = $event"
          @update:version-manager="versionManager = $event"
          @update:version-major="versionMajor = $event"
          @update:version-minor="versionMinor = $event"
          @update:version="version = $event"
          @update:source="source = $event"
          @update:install-method="installMethod = $event"
          @update:brew-source="brewSource = $event"
          @update:git-method="gitMethod = $event"
          @update:git-version="gitVersion = $event"
          @update:xcode-version="xcodeVersion = $event"
          @update:update-target="updateTarget = $event"
          @update:java-version="javaVersion = $event"
          @update:dry-run="dryRun = $event"
        />

        <CommandPreview
          :plan="plan"
          :loading="planLoading"
          :empty-hint="emptyHint"
          :can-execute="!!plan.commands?.length && !busy"
          :busy="busy"
          :cancelling="cancelling"
          :dry-run="dryRun"
          @execute="execute"
          @cancel="cancelExecution"
        />
      </template>

      <UninstallCenter
        v-else
        :is-mac="isMac"
        :busy="busy"
        :excluded="status.uninstall?.excluded || []"
        :refresh-key="uninstallRefreshKey"
        @run="runUninstall"
      />

      <LogPanel
        :job="viewedJob"
        :history="history"
        :active-id="activeJob?.id || ''"
        :error="error"
        :cancelling="cancelling"
        @select="viewJob"
        @cancel="cancelExecution"
        @delete="deleteJobLog"
        @clear="clearJobLogs"
      />
    </main>
  </div>
</template>

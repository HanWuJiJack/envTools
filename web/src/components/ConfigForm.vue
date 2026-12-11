<script setup>
import { computed, watch } from 'vue'

const props = defineProps({
  status: { type: Object, required: true },
  network: { type: String, default: 'domestic' },
  isMac: { type: Boolean, default: false },
  isWindows: { type: Boolean, default: false },
  target: { type: String, default: '' },
  operation: { type: String, default: 'install' },
  manager: { type: String, default: '' },
  versionManager: { type: String, default: '' },
  versionMajor: { type: String, default: '' },
  versionMinor: { type: String, default: '' },
  majorOptions: { type: Array, default: () => [] },
  minorOptions: { type: Array, default: () => [] },
  versionSource: { type: String, default: '' },
  exactVersionCount: { type: Number, default: 0 },
  version: { type: String, default: '' },
  source: { type: String, default: '' },
  installMethod: { type: String, default: '' },
  brewSource: { type: String, default: '' },
  gitMethod: { type: String, default: '' },
  gitVersion: { type: String, default: '' },
  xcodeVersion: { type: String, default: '' },
  updateTarget: { type: String, default: '' },
  javaVersion: { type: Number, default: 21 },
  dryRun: { type: Boolean, default: false },
  busy: { type: Boolean, default: false },
  // 源可达性探测结果（{ results: [{category,id,reachable,latency_ms}] }）与加载状态。
  sourceHealth: { type: Object, default: () => null },
  sourceChecking: { type: Boolean, default: false },
  versionLoading: { type: Boolean, default: false },
})
const emit = defineEmits([
  'update:network', 'update:target', 'update:operation', 'update:manager',
  'update:versionManager', 'update:versionMajor', 'update:versionMinor', 'update:version', 'update:source', 'update:installMethod',
  'update:brewSource', 'update:gitMethod', 'update:gitVersion', 'update:xcodeVersion',
  'update:updateTarget', 'update:javaVersion', 'update:dryRun',
  'refreshVersions', 'checkSources',
])

function set(key, value) {
  emit(`update:${key}`, value)
}

// 目标分组：系统准备 + 开发语言。Windows 无 Xcode / CLT / brew。
const systemTargets = computed(() => {
  const items = [{ id: 'sys:git', label: 'Git' }]
  if (props.isMac) {
    items.push(
      { id: 'sys:clt', label: '命令行工具 (CLT)' },
      { id: 'sys:brew', label: 'Homebrew' },
      { id: 'sys:xcode', label: 'Xcode' },
    )
  }
  return items
})
// Maven 作为 Java 生态的构建工具，紧跟在 Java 之后；后端 status.tools 不含它，前端单独插入。
const languageTargets = computed(() => {
  const list = (props.status.tools || []).map((t) => ({ id: t.id, label: t.name }))
  if (list.some((t) => t.id === 'maven')) return list
  const javaIndex = list.findIndex((t) => t.id === 'java')
  const maven = { id: 'maven', label: 'Maven' }
  if (javaIndex >= 0) list.splice(javaIndex + 1, 0, maven)
  else list.push(maven)
  return list
})

const isSystem = computed(() => props.target.startsWith('sys:'))
const currentLang = computed(() => (isSystem.value ? '' : props.target))
const langInfo = computed(() => props.status[currentLang.value] || {})

// 「更新」是否可用：语言需要已安装且支持更新的版本管理器；
// Maven 没有版本管理器，更新 = 升级 Maven 本体到所选版本，因此始终可用。
function canUpdate(value) {
  if (!value || value.startsWith('sys:')) return false
  if (value === 'maven') return true
  return updateOptionsFor(value) !== ''
}

// 「切换镜像源」只在 Maven 本体已安装时才有意义（没装就无从切源）。
function canSwitch(value) {
  return value === 'maven' && !!props.status.maven?.installed
}

// 操作可用性：Xcode / CLT / Git / brew 仅安装；其余按 canUpdate / canSwitch 给出后续操作。
// 卸载已整体迁移到「卸载中心」，这里不再提供，避免两套卸载机制并存。
const operations = computed(() => {
  const list = [{ id: 'install', label: '安装' }]
  if (canUpdate(props.target)) list.push({ id: 'update', label: '更新' })
  if (canSwitch(props.target)) list.push({ id: 'switch', label: '切换镜像源' })
  return list
})

// 包管理器：系统准备层用全局 managers；语言安装/卸载用全局 managers。
const managers = computed(() => (props.status.managers || []).filter((m) => m.id !== 'port' || props.isMac))

// 版本工具（各语言字段略有差异）。
const versionManagers = computed(() => {
  const key = currentLang.value
  if (key === 'node') return (props.status.node?.version_managers || []).filter((m) => !props.isWindows || m.id === 'fnm')
  return (langInfo.value.managers || []).filter((m) => m.supported !== false)
})

// 查某个源的探测结果：返回 'ok' / 'bad' / ''（未探测）。
function healthOf(category, id) {
  const results = props.sourceHealth?.results || []
  const hit = results.find((h) => h.category === category && h.id === id)
  if (!hit) return ''
  return hit.reachable ? 'ok' : 'bad'
}

// 把探测结果并入源选项，可达的排前面，并显示可达 / 被墙标记。
function withHealth(list, category) {
  const enriched = list.map((item) => {
    const health = healthOf(category, item.id)
    let label = item.label
    if (health === 'ok') label += ' ✓可达'
    else if (health === 'bad') label += ' ✗被墙/失效'
    else if (item.recommended) label += '（推荐）'
    return { ...item, label, health }
  })
  // 有探测结果时：可达优先，被墙沉底；同组内保持原有顺序。
  const hasHealth = props.sourceHealth?.results?.length > 0
  if (!hasHealth) return enriched
  const rank = (h) => (h === 'ok' ? 0 : h === '' ? 1 : 2)
  return enriched.sort((a, b) => rank(a.health) - rank(b.health))
}

// 源选项：node 用 registries，其余用 mirrors；git mirror 方式用 git.mirrors。
const sourceOptions = computed(() => {
  if (isSystem.value) {
    if (props.target === 'sys:git') {
      const list = (props.status.git?.mirrors || []).map((m) => ({ id: m.id, label: m.label, recommended: m.recommended }))
      return withHealth(list, 'git')
    }
    return []
  }
  if (currentLang.value === 'node') {
    const list = (props.status.node?.registries || []).map((r) => ({ id: r.id, label: r.id === 'npm' ? 'npm 官方（海外）' : r.id === 'taobao' || r.id === 'npmmirror' ? 'npmmirror（国内）' : r.url, recommended: r.id === 'taobao' || r.id === 'npmmirror' }))
    return withHealth(list, 'node')
  }
  const list = (langInfo.value.mirrors || []).map((m) => ({ id: m.id, label: m.label, recommended: m.recommended }))
  return withHealth(list, currentLang.value)
})

// Homebrew 源同样并入探测结果。
const brewSources = computed(() => {
  const list = (props.status.brew_source?.sources || []).map((s) => ({ id: s.id, label: s.label, recommended: s.recommended }))
  return withHealth(list, 'brew')
})

// 安装方式选项。
const installMethodOptions = computed(() =>
  (langInfo.value.install_methods || []).filter((m) => m.supported !== false),
)

// 网络环境切换：把各源切到对应推荐值。
function pickRecommended(list, env, lang = currentLang.value) {
  if (!list?.length) return ''
  const wanted = env === 'overseas' ? 'official' : 'tuna'
  const special = {
    node: env === 'overseas' ? 'npm' : 'npmmirror',
    go: env === 'overseas' ? 'official' : 'google-cn',
  }
  const targetId = special[lang] || (env === 'overseas' ? 'official' : null)
  const match = list.find((x) => x.id === targetId) || list.find((x) => x.id === wanted)
  if (match) return match.id
  if (env === 'overseas') return list[list.length - 1].id
  return list.find((x) => x.recommended)?.id || list[0].id
}

// 按当前网络环境，把各源切到推荐值。
function applySources(env) {
  const overseas = env === 'overseas'
  const brewSources = props.status.brew_source?.sources || []
  const bs = overseas ? brewSources.find((s) => s.id === 'official') : brewSources.find((s) => s.recommended)
  if (bs) set('brewSource', bs.id)
  if (sourceOptions.value.length) set('source', pickRecommended(sourceOptions.value, env))
  if (installMethodOptions.value.length) {
    const method = overseas
      ? installMethodOptions.value.find((m) => m.id === 'official' || m.id === 'script') || installMethodOptions.value[0]
      : installMethodOptions.value.find((m) => m.recommended) || installMethodOptions.value[0]
    set('installMethod', method.id)
  }
}

function changeNetwork(value) {
  set('network', value)
  applySources(value)
}

// 按指定目标取更新首选项（不依赖尚未更新的 props）。
function updateOptionsFor(value) {
  const name = languageName(value)
  const item = (props.status.update?.options || []).find((o) => o.installed && o.supported && o.language === name)
  return item?.id || ''
}

// Maven 没有版本工具，版本与安装方式要单独带出默认值（安装与更新都需要）。
function fillMavenDefaults() {
  const info = props.status.maven || {}
  const versions = info.versions || []
  if (!props.version && versions.length) {
    set('version', (versions.find((v) => v.recommended) || versions[0]).version)
  }
  if (!props.installMethod && installMethodOptions.value.length) {
    set('installMethod', (installMethodOptions.value.find((m) => m.recommended) || installMethodOptions.value[0]).id)
  }
}

// 操作可用性（供 changeTarget 校正用）。
function opsFor(value) {
  const allowed = ['install']
  if (canUpdate(value)) allowed.push('update')
  if (canSwitch(value)) allowed.push('switch')
  return allowed
}

// 语言/目标变化后重置二级选择，并自动带出推荐值，让「选完即出命令」。
function changeTarget(value) {
  set('target', value)
  set('updateTarget', '')
  set('versionManager', '')
  set('versionMajor', '')
  set('versionMinor', '')
  set('version', '')
  set('source', '')
  set('installMethod', '')
  // 校正操作：新目标不支持当前操作时回退到 install。
  const allowed = opsFor(value)
  const operation = allowed.includes(props.operation) ? props.operation : 'install'
  if (operation !== props.operation) set('operation', operation)
  if (!value || operation !== 'install') {
    // 更新：自动选中当前语言下第一个可选项，保证选完即出命令。
    if (operation === 'update') {
      const first = updateOptionsFor(value)
      if (first) set('updateTarget', first)
    }
    return
  }

  if (value === 'sys:brew') {
    applySources(props.network)
  } else if (value === 'sys:git') {
    // 按平台选默认安装方式：mac 为 brew/clt，Windows 为 mirror/winget/... 。
    const gms = props.status.git?.install_methods || []
    const preferred = props.isMac
      ? gms.find((m) => m.recommended) || gms.find((m) => m.id === 'brew') || gms[0]
      : gms.find((m) => m.id === 'mirror') || gms.find((m) => m.recommended) || gms[0]
    if (preferred) set('gitMethod', preferred.id)
    // Windows mirror 方式才需要下载源与版本；mac 走 brew 用 brewSource。
    const gm = props.status.git?.mirrors || []
    const gpick = props.network === 'overseas'
      ? gm.find((m) => m.id === 'official')
      : gm.find((m) => m.recommended)
    if (gpick) set('source', gpick.id)
    const gv = props.status.git?.versions || []
    if (gv.length) set('gitVersion', gv[0].dir)
    const bs = props.status.brew_source?.sources || []
    const bpick = props.network === 'overseas' ? bs.find((s) => s.id === 'official') : bs.find((s) => s.recommended)
    if (bpick) set('brewSource', bpick.id)
  } else if (value === 'sys:xcode') {
    const opts = props.status.system?.xcode_options || []
    const pick = opts.find((x) => x.recommended) || opts[0]
    if (pick) set('xcodeVersion', pick.version)
  } else if (value === 'maven') {
    // Maven 没有版本工具，需要单独带出源 / 安装方式 / 版本，保证选完即出命令。
    const info = props.status.maven || {}
    const srcList = info.mirrors || []
    if (srcList.length) set('source', pickRecommended(srcList, props.network === 'overseas' ? 'overseas' : 'domestic', 'maven'))
    const methods = (info.install_methods || []).filter((m) => m.supported !== false)
    if (methods.length) set('installMethod', (methods.find((m) => m.recommended) || methods[0]).id)
    const versions = info.versions || []
    if (versions.length) set('version', (versions.find((v) => v.recommended) || versions[0]).version)
  } else {
    // 语言：默认包管理器 + 推荐版本工具 + 推荐源/安装方式。
    // 直接按 value 取数据，避免依赖尚未随 props 更新的 computed。
    const ms = (props.status.managers || []).filter((m) => m.id !== 'port' || props.isMac)
    if (ms.length) set('manager', ms[0].id)
    const info = props.status[value] || {}
    let vms = []
    if (value === 'node') vms = (info.version_managers || []).filter((m) => !props.isWindows || m.id === 'fnm')
    else vms = (info.managers || []).filter((m) => m.supported !== false)
    const pickVm = vms.find((m) => m.recommended) || vms[0]
    if (pickVm) {
      set('versionManager', pickVm.id)
      // 源依赖 currentLang/props，emit 后再由 watcher 补齐；这里先按新语言的目标源直接推算。
      const overseas = props.network === 'overseas'
      let srcList = []
      if (value === 'node') srcList = (info.registries || []).map((r) => ({ id: r.id }))
      else srcList = (info.mirrors || []).map((m) => ({ id: m.id, recommended: m.recommended }))
      if (srcList.length) set('source', pickRecommended(srcList, overseas ? 'overseas' : 'domestic', value))
      const methodList = info.install_methods || []
      if (methodList.length && pickVm.id !== 'direct') {
        const method = overseas
          ? methodList.find((m) => m.id === 'official' || m.id === 'script') || methodList[0]
          : methodList.find((m) => m.recommended) || methodList[0]
        set('installMethod', method.id)
      }
    }
  }
}

function changeOperation(value) {
  set('operation', value)
  set('updateTarget', '')
  if (value === 'update') {
    const first = updateOptionsFor(props.target)
    if (first) set('updateTarget', first)
  }
}

function changeVersionManager(value) {
  set('versionManager', value)
  set('versionMajor', '')
  set('versionMinor', '')
  set('version', '')
  set('installMethod', '')
  if (sourceOptions.value.length) set('source', pickRecommended(sourceOptions.value, props.network))
  if (installMethodOptions.value.length) {
    const method = props.network === 'overseas'
      ? installMethodOptions.value.find((m) => m.id === 'official' || m.id === 'script') || installMethodOptions.value[0]
      : installMethodOptions.value.find((m) => m.recommended) || installMethodOptions.value[0]
    set('installMethod', method.id)
  }
}

// 选择大版本后，默认使用该版本线的最新版本；用户可再选小版本精确到某个发行版。
function changeMajor(value) {
  set('versionMajor', value)
  set('versionMinor', '')
  set('version', value)
  if (currentLang.value === 'java') {
    const number = Number(String(value).split('.')[0])
    if (number >= 8 && number <= 27) set('javaVersion', number)
  }
}

function changeMinor(value) {
  set('versionMinor', value)
  set('version', value || props.versionMajor)
}

// 更新项：当前语言已安装且支持的管理器。
const updateOptions = computed(() =>
  (props.status.update?.options || []).filter(
    (o) => o.installed && o.supported && currentLang.value && o.language === languageName(currentLang.value),
  ),
)

function languageName(id) {
  return { node: 'Node', go: 'Go', java: 'Java', python: 'Python', rust: 'Rust' }[id] || ''
}

// Xcode 版本（动态，来自 status.system.xcode_options）。
const xcodeOptions = computed(() => props.status.system?.xcode_options || [])
const gitMethods = computed(() => props.status.git?.install_methods || [])
const gitVersions = computed(() => props.status.git?.versions || [])

const showSource = computed(() =>
  ((props.operation === 'install' &&
    (currentLang.value === 'node' || currentLang.value === 'go' || currentLang.value === 'java' ||
     currentLang.value === 'python' || currentLang.value === 'maven' ||
     (props.target === 'sys:git' && props.gitMethod === 'mirror'))) ||
   ((props.operation === 'update' || props.operation === 'switch') && props.target === 'maven')) &&
  sourceOptions.value.length > 0,
)
const mavenVersions = computed(() => props.status.maven?.versions || [])

// 当前选中的下载源是否被检测为不可达（用于红色提示）。
const selectedSourceBad = computed(() => {
  const category = props.target === 'sys:git' ? 'git' : currentLang.value
  return healthOf(category, props.source) === 'bad'
})
// 当前 brew 源是否被检测为不可达。
const selectedBrewBad = computed(() => healthOf('brew', props.brewSource) === 'bad')

// 恢复兜底：status 异步加载完成后，若从 localStorage 恢复了 target 但二级字段仍为空，
// 自动带出推荐值，避免下拉框空白导致用户以为配置没生效。只填空值，不覆盖用户已做的选择。
watch(
  () => [props.status.tools?.length || 0, props.status.git?.install_methods?.length || 0, props.majorOptions.length, props.target, props.operation],
  () => {
    if (!props.target || !(props.status.tools?.length || props.status.git?.install_methods?.length)) return
    if (props.operation === 'update') {
      if (!props.updateTarget) {
        const first = updateOptionsFor(props.target)
        if (first) set('updateTarget', first)
      }
      // Maven 的「更新」要选目标版本与安装方式，同样需要带出默认值。
      if (props.target === 'maven') fillMavenDefaults()
      return
    }
    if (props.operation === 'switch') {
      if (!props.source && sourceOptions.value.length) set('source', pickRecommended(sourceOptions.value, props.network))
      return
    }
    // install
    if (props.target === 'sys:brew') {
      if (!props.brewSource) {
        const bs = props.status.brew_source?.sources || []
        const pick = props.network === 'overseas' ? bs.find((s) => s.id === 'official') : bs.find((s) => s.recommended)
        if (pick) set('brewSource', pick.id)
      }
    } else if (props.target === 'sys:git') {
      if (!props.gitMethod) {
        const gms = props.status.git?.install_methods || []
        const preferred = props.isMac
          ? gms.find((m) => m.recommended) || gms.find((m) => m.id === 'brew') || gms[0]
          : gms.find((m) => m.id === 'mirror') || gms.find((m) => m.recommended) || gms[0]
        if (preferred) set('gitMethod', preferred.id)
      }
    } else if (props.target === 'sys:xcode') {
      if (!props.xcodeVersion) {
        const opts = props.status.system?.xcode_options || []
        const pick = opts.find((x) => x.recommended) || opts[0]
        if (pick) set('xcodeVersion', pick.version)
      }
    } else if (!isSystem.value) {
      if (!props.manager && managers.value.length) set('manager', managers.value[0].id)
      if (!props.versionManager && versionManagers.value.length) {
        const pick = versionManagers.value.find((m) => m.recommended) || versionManagers.value[0]
        set('versionManager', pick.id)
      }
      if (!props.source && sourceOptions.value.length) set('source', pickRecommended(sourceOptions.value, props.network))
      if (!props.versionMajor && props.majorOptions.length) changeMajor(props.majorOptions[0].value)
      if (props.target === 'maven') fillMavenDefaults()
    }
  },
  { immediate: true },
)

// 状态刷新后（例如刚装完 / 刚在卸载中心卸掉 Maven），若当前选中的操作已不再可用，
// 就回落到「安装」，避免下拉框停在一个做不到的操作上。
watch(
  () => [
    props.target,
    props.operation,
    props.status.maven?.installed,
    props.status.update?.options?.length || 0,
    props.status.tools?.length || 0,
  ],
  () => {
    if (!props.target) return
    // 状态尚未加载完成时不做判断，否则会把用户上次的「更新」误判为不可用。
    if (!(props.status.tools?.length || props.status.git?.install_methods?.length)) return
    if (!opsFor(props.target).includes(props.operation)) set('operation', 'install')
  },
)
</script>

<template>
  <section class="config-card">
    <div class="card-title">
      <span class="step-no">1</span>
      <div>
        <h2>配置任务</h2>
        <p>全部用下拉框选择，命令会自动生成</p>
      </div>
    </div>

    <div class="form-grid">
      <!-- 网络环境 -->
      <label class="field">
        <span class="field-label">网络环境</span>
        <select :value="network" @change="changeNetwork($event.target.value)">
          <option value="domestic">国内（镜像加速）</option>
          <option value="overseas">海外（官方源）</option>
        </select>
      </label>

      <!-- 目标 -->
      <label class="field">
        <span class="field-label">目标</span>
        <select :value="target" @change="changeTarget($event.target.value)">
          <option value="" disabled>请选择目标</option>
          <optgroup label="系统准备">
            <option v-for="item in systemTargets" :key="item.id" :value="item.id">{{ item.label }}</option>
          </optgroup>
          <optgroup label="开发语言">
            <option v-for="item in languageTargets" :key="item.id" :value="item.id">{{ item.label }}</option>
          </optgroup>
        </select>
      </label>

      <!-- 操作 -->
      <label class="field" v-if="target">
        <span class="field-label">操作</span>
        <select :value="operation" @change="changeOperation($event.target.value)">
          <option v-for="op in operations" :key="op.id" :value="op.id">{{ op.label }}</option>
        </select>
      </label>

      <!-- 卸载已迁移到「卸载中心」，向导内不再提供卸载项与包级勾选 -->

      <!-- 更新目标（语言相关） -->
      <label class="field" v-if="target && operation === 'update' && updateOptions.length">
        <span class="field-label">更新项</span>
        <select :value="updateTarget" @change="set('updateTarget', $event.target.value)">
          <option value="" disabled>选择版本管理器</option>
          <option v-for="item in updateOptions" :key="item.id" :value="item.id">
            {{ item.label }}{{ item.current_version ? ' · ' + item.current_version : '' }}
          </option>
        </select>
      </label>
      <div class="empty-hint" v-else-if="target && operation === 'update' && !isSystem && target !== 'maven'">
        当前语言没有检测到已安装的版本管理器。
      </div>

      <!-- 安装：包管理器 -->
      <label class="field" v-if="operation === 'install' && target && !isSystem && currentLang !== 'maven' && managers.length">
        <span class="field-label">系统包管理器</span>
        <select :value="manager" @change="set('manager', $event.target.value)">
          <option value="" disabled>请选择</option>
          <option v-for="item in managers" :key="item.id" :value="item.id">{{ item.label }}</option>
        </select>
      </label>

      <!-- 安装：版本工具 -->
      <label class="field" v-if="operation === 'install' && target && versionManagers.length">
        <span class="field-label">版本工具</span>
        <select :value="versionManager" @change="changeVersionManager($event.target.value)">
          <option value="" disabled>请选择</option>
          <option v-for="item in versionManagers" :key="item.id" :value="item.id">
            {{ item.label }}{{ item.recommended ? '（推荐）' : '' }}
          </option>
        </select>
      </label>

      <!-- 安装：先选大版本，再在大版本里选小版本 -->
      <template v-if="operation === 'install' && versionManager && ['node','go','python','java'].includes(currentLang)">
        <label class="field">
          <span class="field-label">大版本</span>
          <select :value="versionMajor" @change="changeMajor($event.target.value)">
            <option value="" disabled>请选择</option>
            <option v-for="item in majorOptions" :key="item.value" :value="item.value">
              {{ item.label }}
            </option>
          </select>
        </label>

        <div class="field">
          <span class="field-label">小版本</span>
          <div class="field-inline">
            <select :value="versionMinor" @change="changeMinor($event.target.value)">
              <option value="">使用大版本默认（{{ versionMajor || '最新' }}）</option>
              <option v-for="item in minorOptions" :key="item" :value="item">{{ item }}</option>
            </select>
            <button
              type="button"
              class="mini-btn"
              :disabled="versionLoading || busy"
              @click="emit('refreshVersions')"
              :title="'实时从镜像拉取 ' + (currentLang || '') + ' 的全部可安装版本'"
            >{{ versionLoading ? '拉取中…' : '获取全部版本' }}</button>
          </div>
          <span class="field-hint" v-if="majorOptions.length">
            {{ majorOptions.length }} 个大版本 · {{ exactVersionCount }} 个精确版本 · {{ versionSource || '内置版本表' }}
          </span>
        </div>
      </template>

      <!-- 安装：下载源（可实时检测是否可达 / 被墙） -->
      <div class="field" v-if="showSource">
        <span class="field-label">下载源</span>
        <div class="field-inline">
          <select :value="source" @change="set('source', $event.target.value)">
            <option value="" disabled>请选择</option>
            <option v-for="item in sourceOptions" :key="item.id" :value="item.id">
              {{ item.label }}
            </option>
          </select>
          <button
            type="button"
            class="mini-btn"
            :disabled="sourceChecking || busy"
            @click="emit('checkSources')"
            title="实时检测各下载源是否可达（被墙的会标 ✗）"
          >{{ sourceChecking ? '检测中…' : '检测源' }}</button>
        </div>
        <span class="field-hint" v-if="selectedSourceBad">当前源检测为不可达，建议换一个 ✓可达 的源或切换网络环境</span>
      </div>

      <!-- 安装 / 更新：Maven 版本 -->
      <label class="field" v-if="(operation === 'install' || operation === 'update') && target === 'maven'">
        <span class="field-label">Maven 版本</span>
        <select :value="version" @change="set('version', $event.target.value)">
          <option value="" disabled>请选择</option>
          <option v-for="item in mavenVersions" :key="item.version" :value="item.version">
            {{ item.version }}{{ item.recommended ? '（推荐）' : '' }}
          </option>
        </select>
        <span class="field-hint">二进制包从国内 Apache 镜像直下，不经过 archive.apache.org</span>
      </label>

      <!-- 安装：版本工具安装方式 -->
      <label class="field" v-if="installMethodOptions.length && ((currentLang === 'maven' && (operation === 'install' || operation === 'update')) || (operation === 'install' && versionManager && versionManager !== 'direct'))">
        <span class="field-label">安装方式</span>
        <select :value="installMethod" @change="set('installMethod', $event.target.value)">
          <option value="" disabled>请选择</option>
          <option v-for="item in installMethodOptions" :key="item.id" :value="item.id">
            {{ item.label }}{{ item.recommended ? '（推荐）' : '' }}
          </option>
        </select>
      </label>

      <!-- 系统准备：Homebrew 源 -->
      <div class="field" v-if="operation === 'install' && target === 'sys:brew'">
        <span class="field-label">Homebrew 源</span>
        <div class="field-inline">
          <select :value="brewSource" @change="set('brewSource', $event.target.value)">
            <option value="" disabled>请选择</option>
            <option v-for="item in brewSources" :key="item.id" :value="item.id">
              {{ item.label }}
            </option>
          </select>
          <button
            type="button"
            class="mini-btn"
            :disabled="sourceChecking || busy"
            @click="emit('checkSources')"
            title="实时检测各 Homebrew 源是否可达"
          >{{ sourceChecking ? '检测中…' : '检测源' }}</button>
        </div>
        <span class="field-hint" v-if="selectedBrewBad">当前 brew 源检测为不可达，建议换一个 ✓可达 的源</span>
      </div>

      <!-- 系统准备：Git 安装方式 / 版本 -->
      <template v-if="operation === 'install' && target === 'sys:git'">
        <label class="field">
          <span class="field-label">Git 安装方式</span>
          <select :value="gitMethod" @change="set('gitMethod', $event.target.value)">
            <option value="" disabled>请选择</option>
            <option v-for="item in gitMethods" :key="item.id" :value="item.id">{{ item.label }}</option>
          </select>
        </label>
        <label class="field" v-if="gitMethod === 'mirror'">
          <span class="field-label">Git 版本</span>
          <select :value="gitVersion" @change="set('gitVersion', $event.target.value)">
            <option value="" disabled>请选择</option>
            <option v-for="item in gitVersions" :key="item.dir" :value="item.dir">{{ item.label || item.dir }}</option>
          </select>
        </label>
        <div v-if="status.git?.brew_no_bottle && gitMethod === 'brew'" class="field-notice">
          <strong>注意：</strong>当前 macOS 属于 Homebrew Tier 3，官方不再提供预编译包。选 Homebrew 会从源码编译并直连 GitHub，国内镜像无法加速，代理不可用时必定超时。建议改用「系统自带（CLT）」，或升级到 macOS 14+。
        </div>
      </template>

      <!-- 系统准备：Xcode 版本 -->
      <label class="field" v-if="operation === 'install' && target === 'sys:xcode'">
        <span class="field-label">Xcode 版本</span>
        <select :value="xcodeVersion" @change="set('xcodeVersion', $event.target.value)">
          <option value="" disabled>请选择</option>
          <option v-for="item in xcodeOptions" :key="item.version" :value="item.version">
            {{ item.label || item.version }}{{ item.recommended ? '（推荐）' : '' }}
          </option>
        </select>
      </label>

      <!-- 预览模式 -->
      <label class="field checkbox-field">
        <span class="field-label">执行方式</span>
        <span class="checkbox-line">
          <input type="checkbox" :checked="dryRun" @change="set('dryRun', $event.target.checked)" />
          <span>预览模式（只打印命令，不实际改动系统）</span>
        </span>
      </label>
    </div>
  </section>
</template>

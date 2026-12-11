<script setup>
import { computed, onMounted, ref, watch } from 'vue'

// 卸载中心：一次扫描列出全部可卸载项（工具本体 / Homebrew 包 / 各语言版本），
// 勾选后给出「将执行」摘要与风险标注，高危项必须单独确认才允许执行。
const props = defineProps({
  isMac: { type: Boolean, default: false },
  busy: { type: Boolean, default: false },
  excluded: { type: Array, default: () => [] },
  // 任务结束后由父组件递增，触发重新扫描，让列表反映真实状态。
  refreshKey: { type: Number, default: 0 },
})
const emit = defineEmits(['run'])

const inventory = ref({ tools: [], brew_packages: [], versions: [], total_bytes: 0, scanned_at: 0 })
const preflight = ref(null)
const preflightLoading = ref(false)
const loading = ref(false)
const error = ref('')
const query = ref('')
const selected = ref({})
const collapsed = ref({})
const confirmHighRisk = ref(false)
const dryRun = ref(false)
const preview = ref(null)
const previewLoading = ref(false)
const previewError = ref('')

// 版本管理器 id → 承载它的工具本体 id，用于「预计释放空间」去重。
const TOOL_OF_MANAGER = {
  fnm: 'fnm', nvm: 'nvm', g: 'g', gvm: 'gvm',
  sdkman: 'sdkman', jabba: 'jabba', uv: 'uv', pyenv: 'pyenv',
}

const toolItems = computed(() => (inventory.value.tools || []).map((tool) => ({
  key: `tool:${tool.id}`,
  title: tool.label,
  desc: tool.description,
  tags: [tool.category, tool.language].filter(Boolean),
  size: tool.size_bytes || 0,
  paths: tool.paths || [],
  high: true,
  medium: false,
  warn: tool.warning || '',
  target: tool.id,
})))

const packageItems = computed(() => (inventory.value.brew_packages || []).map((pkg) => {
  const dependents = pkg.dependents || []
  const notes = []
  if (dependents.length) notes.push(`被 ${dependents.length} 个已安装包依赖：${dependents.join('、')}`)
  if (pkg.installed_as_dependency) notes.push('作为依赖被自动安装（你并未主动安装）')
  return {
    key: `pkg:${pkg.id}`,
    title: pkg.name,
    desc: pkg.kind === 'cask' ? 'Homebrew cask' : 'Homebrew formula',
    tags: [pkg.kind],
    size: pkg.size_bytes || 0,
    paths: pkg.path ? [pkg.path] : [],
    high: false,
    medium: dependents.length > 0,
    warn: notes.join('；'),
    id: pkg.id,
  }
}))

const versionItems = computed(() => {
  const list = (inventory.value.versions || []).map((item) => ({
    key: `ver:${item.manager}|${item.version}`,
    title: `${item.manager_label} ${item.label}`,
    desc: `${item.language} 版本`,
    tags: [item.manager_label, item.language],
    size: item.size_bytes || 0,
    paths: item.path ? [item.path] : [],
    high: !!item.in_use,
    medium: false,
    warn: item.in_use ? '当前默认版本，删除后相关命令会立即失效' : '',
    manager: item.manager,
    version: item.version,
  }))
  return list.sort((left, right) =>
    left.tags[1] === right.tags[1]
      ? String(left.title).localeCompare(String(right.title))
      : String(left.tags[1]).localeCompare(String(right.tags[1])))
})

const allItems = computed(() => [...toolItems.value, ...packageItems.value, ...versionItems.value])

function matches(item) {
  const keyword = query.value.trim().toLowerCase()
  if (!keyword) return true
  return [item.title, item.desc, item.warn, ...(item.tags || [])]
    .filter(Boolean)
    .some((text) => String(text).toLowerCase().includes(keyword))
}

const groups = computed(() => [
  { id: 'tool', title: '工具本体', hint: '版本管理器 / 包管理器 / 语言工具链，卸载会连带删除其管理的全部版本', items: toolItems.value.filter(matches) },
  { id: 'pkg', title: 'Homebrew 已安装包', hint: '只卸选中的包，保留 Homebrew 本体', items: packageItems.value.filter(matches) },
  { id: 'ver', title: '版本管理器内已装版本', hint: '只卸选中的版本，保留版本工具本体', items: versionItems.value.filter(matches) },
])

const selectedItems = computed(() => allItems.value.filter((item) => selected.value[item.key]))
const highRiskItems = computed(() => selectedItems.value.filter((item) => item.high))
const needsConfirm = computed(() => highRiskItems.value.length > 0)
const canAct = computed(() =>
  selectedItems.value.length > 0 && (!needsConfirm.value || confirmHighRisk.value) && !props.busy)

// 预计释放空间：工具本体已覆盖其版本目录、Homebrew 本体已覆盖其包目录，不重复计入。
const freedBytes = computed(() => {
  const toolIds = new Set(
    selectedItems.value.filter((item) => item.key.startsWith('tool:')).map((item) => item.target),
  )
  let total = 0
  for (const item of selectedItems.value) {
    if (item.key.startsWith('tool:')) total += item.size
    else if (item.key.startsWith('pkg:')) {
      if (!toolIds.has('brew')) total += item.size
    } else {
      const owner = TOOL_OF_MANAGER[item.manager]
      if (!owner || !toolIds.has(owner)) total += item.size
    }
  }
  return total
})

const requestBody = computed(() => ({
  manager: props.isMac ? 'brew' : 'winget',
  java_version: 21,
  targets: toolItems.value.filter((item) => selected.value[item.key]).map((item) => item.target),
  brew_packages: packageItems.value.filter((item) => selected.value[item.key]).map((item) => item.id),
  versions: versionItems.value
    .filter((item) => selected.value[item.key])
    .map((item) => ({ manager: item.manager, version: item.version })),
  confirm_in_use: confirmHighRisk.value,
  dry_run: dryRun.value,
}))

function isSelected(key) {
  return !!selected.value[key]
}

function toggle(key) {
  const next = { ...selected.value }
  if (next[key]) delete next[key]
  else next[key] = true
  selected.value = next
}

function groupSelectedCount(items) {
  return items.filter((item) => selected.value[item.key]).length
}

function allSelected(items) {
  return items.length > 0 && items.every((item) => selected.value[item.key])
}

function toggleGroup(items) {
  const next = { ...selected.value }
  const clear = allSelected(items)
  for (const item of items) {
    if (clear) delete next[item.key]
    else next[item.key] = true
  }
  selected.value = next
}

function clearAll() {
  selected.value = {}
  confirmHighRisk.value = false
}

function toggleCollapse(id) {
  collapsed.value = { ...collapsed.value, [id]: !collapsed.value[id] }
}

function formatSize(bytes) {
  if (!bytes) return '—'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let value = bytes
  let index = 0
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024
    index += 1
  }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[index]}`
}

async function scan() {
  loading.value = true
  error.value = ''
  try {
    const response = await fetch('/api/uninstall/packages')
    if (!response.ok) throw new Error('卸载清单扫描失败')
    inventory.value = await response.json()
    preflight.value = inventory.value.preflight || null
    // 扫描后清掉已经不存在的勾选，避免把上次的选项带进新的执行请求。
    const alive = new Set(allItems.value.map((item) => item.key))
    const next = {}
    for (const key of Object.keys(selected.value)) {
      if (alive.has(key)) next[key] = true
    }
    selected.value = next
  } catch (requestError) {
    error.value = requestError.message
  } finally {
    loading.value = false
  }
}

async function recheckEnvironment() {
  preflightLoading.value = true
  error.value = ''
  try {
    const response = await fetch('/api/uninstall/preflight')
    if (!response.ok) throw new Error('环境检测失败')
    preflight.value = await response.json()
  } catch (requestError) {
    error.value = requestError.message
  } finally {
    preflightLoading.value = false
  }
}

async function loadPreview() {
  if (!selectedItems.value.length) {
    preview.value = null
    previewError.value = ''
    return
  }
  previewLoading.value = true
  previewError.value = ''
  try {
    const response = await fetch('/api/uninstall/plan', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ...requestBody.value, dry_run: true }),
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || '预览失败')
    preview.value = data
  } catch (requestError) {
    preview.value = null
    previewError.value = requestError.message
  } finally {
    previewLoading.value = false
  }
}

function run() {
  if (!canAct.value) return
  emit('run', { endpoint: '/api/uninstall/execute', body: { ...requestBody.value } })
}

watch([selected, confirmHighRisk], loadPreview)
watch(() => props.refreshKey, scan)
onMounted(scan)
</script>

<template>
  <section class="uninstall-card">
    <div class="card-title">
      <span class="step-no">卸</span>
      <div>
        <h2>卸载中心</h2>
        <p>一次列出全部可卸载项：工具本体、Homebrew 包、各语言版本。勾选后预览，确认无误再执行。</p>
      </div>
    </div>

    <div class="scan-bar">
      <div class="scan-summary">
        <span>工具本体 <b>{{ toolItems.length }}</b></span>
        <span>Homebrew 包 <b>{{ packageItems.length }}</b></span>
        <span>语言版本 <b>{{ versionItems.length }}</b></span>
        <span>总占用 <b>{{ formatSize(inventory.total_bytes) }}</b></span>
      </div>
      <div class="scan-actions">
        <input v-model="query" class="search-input" placeholder="搜索名称 / 语言 / 风险说明…" />
        <button class="mini-btn" :disabled="loading" @click="scan">{{ loading ? '扫描中…' : '重新扫描' }}</button>
      </div>
    </div>

    <div v-if="error" class="alert">{{ error }}</div>
    <ul v-if="inventory.warnings?.length" class="warning-list">
      <li v-for="(warning, index) in inventory.warnings" :key="index">{{ warning }}</li>
    </ul>
    <div v-if="loading && !allItems.length" class="empty-state">正在扫描已安装的工具、包与版本…</div>

    <!-- 卸载前环境预检：先看主机终端与命令可达性，再决定怎么执行 -->
    <div v-if="preflight" class="preflight-card">
      <div class="preflight-head">
        <div>
          <h3>环境预检</h3>
          <p>
            检测到主机终端 <b>{{ preflight.shell.name }}</b>（{{ preflight.shell.program }}），
            配置 {{ preflight.shell.profile }}；卸载命令会在登录 shell 中执行，并补齐用户工具目录。
          </p>
        </div>
        <button class="mini-btn" :disabled="preflightLoading" @click="recheckEnvironment">
          {{ preflightLoading ? '检测中…' : '重新检测环境' }}
        </button>
      </div>
      <div v-if="preflight.commands?.length" class="preflight-grid">
        <div
          v-for="check in preflight.commands"
          :key="check.name"
          class="preflight-item"
          :class="{ available: check.available, missing: !check.available }"
        >
          <span class="preflight-name">{{ check.label }}</span>
          <span class="preflight-status">{{ check.available ? '可用' : '不可直接调用' }}</span>
          <span class="preflight-detail">{{ check.detail }}</span>
          <span v-if="!check.available" class="preflight-fallback">兜底：{{ check.fallback }}</span>
        </div>
      </div>
      <ul v-if="preflight.warnings?.length" class="warning-list compact">
        <li v-for="(warning, index) in preflight.warnings" :key="index">{{ warning }}</li>
      </ul>
    </div>

    <div v-for="group in groups" :key="group.id" class="group">
      <div class="group-head">
        <button class="group-toggle" @click="toggleCollapse(group.id)">{{ collapsed[group.id] ? '▸' : '▾' }}</button>
        <div class="group-title">
          <strong>{{ group.title }}</strong>
          <small>{{ group.hint }}</small>
        </div>
        <span class="group-count">已选 {{ groupSelectedCount(group.items) }} / {{ group.items.length }}</span>
        <button class="link-btn" :disabled="!group.items.length" @click="toggleGroup(group.items)">
          {{ allSelected(group.items) ? '取消本组' : '全选本组' }}
        </button>
      </div>

      <div v-if="!collapsed[group.id]" class="item-list">
        <label
          v-for="item in group.items"
          :key="item.key"
          class="item"
          :class="{ selected: isSelected(item.key), high: item.high }"
          :title="item.paths.join('\n')"
        >
          <input type="checkbox" :checked="isSelected(item.key)" @change="toggle(item.key)" />
          <span class="item-main">
            <span class="item-title">{{ item.title }}</span>
            <span class="item-desc">{{ item.desc }}</span>
            <span v-if="item.warn" class="item-warn">{{ item.warn }}</span>
          </span>
          <span class="item-tags">
            <em v-for="tag in item.tags" :key="tag">{{ tag }}</em>
            <em v-if="item.high" class="tag-danger">高危</em>
            <em v-else-if="item.medium" class="tag-warn">有依赖</em>
          </span>
          <span class="item-size">{{ formatSize(item.size) }}</span>
        </label>
        <div v-if="!group.items.length" class="empty-hint">没有匹配的项目。</div>
      </div>
    </div>

    <div class="summary-card">
      <div class="summary-head">
        <h3>将执行</h3>
        <span>已选 <b>{{ selectedItems.length }}</b> 项 · 预计释放 <b>{{ formatSize(freedBytes) }}</b></span>
      </div>

      <ul v-if="selectedItems.length" class="summary-list">
        <li v-for="item in selectedItems" :key="item.key">
          <span class="summary-title">{{ item.title }}</span>
          <em v-if="item.high" class="tag-danger">高危</em>
          <em v-else-if="item.medium" class="tag-warn">有依赖</em>
          <span class="summary-size">{{ formatSize(item.size) }}</span>
        </li>
      </ul>
      <div v-else class="empty-hint">勾选上方任意项目后，这里会列出将被删除的内容与预计释放空间。</div>

      <div v-if="needsConfirm" class="confirm-box">
        <label class="checkbox-line">
          <input v-model="confirmHighRisk" type="checkbox" />
          <span>
            我已确认删除 {{ highRiskItems.length }} 个高危项（工具本体 / 正在使用的版本），了解相关命令会立即失效
          </span>
        </label>
      </div>

      <div class="execute-row">
        <label class="checkbox-line">
          <input v-model="dryRun" type="checkbox" />
          <span>Dry-run（只打印命令，不真实删除）</span>
        </label>
        <button class="execute-button" :disabled="!canAct" @click="run">
          {{ dryRun ? '开始 Dry-run' : '开始执行' }}
        </button>
        <button class="cancel-button" :disabled="!selectedItems.length || busy" @click="clearAll">清空选择</button>
        <span v-if="needsConfirm && !confirmHighRisk" class="execute-tip">请先勾选上方的高危确认框。</span>
      </div>

      <div v-if="previewLoading" class="empty-state">正在生成将执行的命令…</div>
      <div v-else-if="previewError" class="alert">{{ previewError }}</div>
      <template v-else-if="preview?.commands?.length">
        <div class="command-block">
          <div class="command-head">
            <span class="command-dots"><i></i><i></i><i></i></span>
            <span class="command-label">将执行的命令</span>
            <span class="command-count">{{ preview.commands.length }} 步</span>
          </div>
          <ol class="command-list">
            <li v-for="(command, index) in preview.commands" :key="index">
              <span class="cmd-no">{{ index + 1 }}</span>
              <code :class="{ comment: String(command).startsWith('#') }">{{ command }}</code>
            </li>
          </ol>
        </div>
        <ul v-if="preview.warnings?.length" class="warning-list">
          <li v-for="(warning, index) in preview.warnings" :key="index">{{ warning }}</li>
        </ul>
      </template>
    </div>

    <p v-for="(note, index) in excluded" :key="index" class="field-hint">{{ note }}</p>
  </section>
</template>

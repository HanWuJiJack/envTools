<script setup>
import { computed, nextTick, ref, watch } from 'vue'

const props = defineProps({
  job: { type: Object, default: null },
  history: { type: Array, default: () => [] },
  activeId: { type: String, default: '' },
  error: { type: String, default: '' },
  cancelling: { type: Boolean, default: false },
})
const emit = defineEmits(['select', 'cancel', 'delete', 'clear'])

const consoleRef = ref(null)

const state = computed(() => props.job?.status || 'idle')
const lines = computed(() => props.job?.logs || [])
// 当前查看的任务是否就是正在运行的任务（实时跟尾）；历史任务则从头看。
const isLive = computed(() => !!props.job?.id && props.job.id === props.activeId)

// 按任务标题推断动作类型，避免把「卸载 / 切源 / 切换版本」也写成「安装」。
const verb = computed(() => {
  const title = props.job?.title || ''
  if (title.includes('卸载')) return '卸载'
  if (title.includes('更新')) return '更新'
  if (title.includes('切换')) return '切换'
  if (title.includes('一键配置')) return '配置'
  if (title.includes('源')) return '切源'
  return '安装'
})

const text = computed(() => {
  if (state.value === 'running') return `${verb.value}任务进行中…`
  if (state.value === 'succeeded') return `${verb.value}完成`
  if (state.value === 'failed') return `${verb.value}失败`
  if (state.value === 'cancelled') return `${verb.value}已取消`
  return '等待开始'
})

function formatTime(seconds) {
  if (!seconds) return ''
  const date = new Date(seconds * 1000)
  return date.toLocaleString('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
  })
}

const statusLabel = {
  running: '运行中',
  succeeded: '成功',
  failed: '失败',
  cancelled: '已取消',
}

// 切换任务或日志增长时都要复位滚动位置：实时任务跟到尾部，历史任务回到顶部。
watch(
  [() => props.job?.id, () => lines.value.length],
  async ([id], [oldId]) => {
    await nextTick()
    const el = consoleRef.value
    if (!el) return
    const switched = id !== oldId
    el.scrollTop = switched && !isLive.value ? 0 : el.scrollHeight
  },
  { immediate: true, flush: 'post' },
)

</script>

<template>
  <section class="log-panel">
    <header class="log-header">
      <div>
        <h2>执行日志</h2>
        <span v-if="job?.id" class="job-id">{{ job.id }}</span>
      </div>
      <div class="log-header-actions">
        <span class="status-pill" :class="state">
          <span class="dot"></span>{{ text }}
        </span>
        <button
          v-if="state === 'running' && isLive"
          class="cancel-button"
          :disabled="cancelling"
          @click="emit('cancel')"
        >{{ cancelling ? '取消中…' : '取消' }}</button>
      </div>
    </header>

    <div class="job-history">
      <div class="history-head">
        <label>历史任务<span v-if="history.length" class="history-count">{{ history.length }}</span></label>
        <button
          v-if="history.length"
          class="clear-button"
          title="删除所有已结束的任务（运行中的会保留）"
          @click="emit('clear')"
        >一键清空</button>
      </div>
      <ul v-if="history.length" class="history-list">
        <li
          v-for="item in history"
          :key="item.id"
          class="history-item"
          :class="{ active: item.id === job?.id }"
        >
          <button class="history-select" @click="emit('select', item.id)">
            <span class="history-time">{{ formatTime(item.created_at) }}</span>
            <span class="history-title">{{ item.title }}</span>
            <span class="history-status" :class="item.status">{{ statusLabel[item.status] }}</span>
            <span v-if="item.id === activeId" class="history-current">当前</span>
          </button>
          <button
            class="history-delete"
            :disabled="item.status === 'running'"
            :title="item.status === 'running' ? '运行中的任务需先取消' : '删除这条日志'"
            @click="emit('delete', item.id)"
          >删除</button>
        </li>
      </ul>
      <div v-else class="history-empty">暂无历史任务</div>
    </div>

    <div v-if="job?.title" class="job-title">{{ job.title }}</div>
    <div v-if="error" class="alert">{{ error }}</div>

    <pre ref="consoleRef" class="console"><template v-if="lines.length"><span v-for="(line, index) in lines" :key="index" class="log-line">{{ line }}</span></template><template v-else>选择语言与包管理器后点击「开始安装」，日志会实时显示在这里。
刷新页面或重启服务后，可从上方「历史任务」下拉框查看过往日志。</template></pre>

    <p class="log-footer">
      日志保存在本机 ~/.devkit/jobs，刷新或重启都不会丢失；macOS 的 Command Line Tools 弹窗需手动确认。
    </p>
  </section>
</template>

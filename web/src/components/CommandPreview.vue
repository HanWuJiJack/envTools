<script setup>
defineProps({
  plan: { type: Object, default: () => ({ description: '', features: [], commands: [], warnings: [] }) },
  loading: { type: Boolean, default: false },
  emptyHint: { type: String, default: '' },
  canExecute: { type: Boolean, default: false },
  busy: { type: Boolean, default: false },
  cancelling: { type: Boolean, default: false },
  dryRun: { type: Boolean, default: false },
})
const emit = defineEmits(['execute', 'cancel'])
</script>

<template>
  <section class="command-card">
    <div class="card-title">
      <span class="step-no">2</span>
      <div>
        <h2>命令预览</h2>
        <p>选择配置后自动生成，确认无误再执行</p>
      </div>
    </div>

    <div v-if="loading" class="empty-state">正在生成命令…</div>
    <div v-else-if="!plan.commands?.length" class="empty-state">
      {{ emptyHint || '完善上方配置后，这里会显示将要执行的完整命令。' }}
    </div>
    <template v-else>
      <p v-if="plan.description" class="plan-description">{{ plan.description }}</p>
      <ul v-if="plan.features?.length" class="feature-list">
        <li v-for="(feature, index) in plan.features" :key="index">{{ feature }}</li>
      </ul>
      <div class="command-block">
        <div class="command-head">
          <span class="command-dots"><i></i><i></i><i></i></span>
          <span class="command-label">将执行的命令</span>
          <span class="command-count">{{ plan.commands.length }} 步</span>
        </div>
        <ol class="command-list">
          <li v-for="(command, index) in plan.commands" :key="index">
            <span class="cmd-no">{{ String(index + 1).padStart(2, '0') }}</span>
            <code :class="{ comment: command.startsWith('#') }">{{ command }}</code>
          </li>
        </ol>
      </div>
      <ul v-if="plan.warnings?.length" class="warning-list">
        <li v-for="(warning, index) in plan.warnings" :key="index">注意：{{ warning }}</li>
      </ul>
    </template>

    <div class="execute-row">
      <button class="execute-button" :disabled="!canExecute" @click="emit('execute')">
        {{ busy ? '正在执行…' : dryRun ? '预览执行' : '确认执行' }}
      </button>
      <button v-if="busy" class="cancel-button" :disabled="cancelling" @click="emit('cancel')">
        {{ cancelling ? '取消中…' : '取消执行' }}
      </button>
      <span v-if="busy" class="execute-tip">取消会终止当前命令，已完成的步骤不会自动回滚</span>
      <span v-else-if="dryRun" class="execute-tip">预览模式：仅打印命令，不会改动系统</span>
    </div>
  </section>
</template>

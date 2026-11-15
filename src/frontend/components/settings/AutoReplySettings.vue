<script setup lang="ts">
// 无人值守（ADR-0006）：模式在托盘「无人值守」子菜单切换，这里只调超时分钟数。
// 只写分钟数（后端先重读再写），不会盖掉托盘刚切的模式。
import { invoke } from '@tauri-apps/api/core'
import { computed, onMounted, ref } from 'vue'

type Mode = 'wait' | 'timeout' | 'full'
interface AutoReplyConfig {
  mode: Mode
  timeout_minutes: number
}

const config = ref<AutoReplyConfig>({ mode: 'wait', timeout_minutes: 60 })
const error = ref('')

const modeText = computed(() => ({
  wait: '一直等（和以前一样）',
  timeout: `超时按推荐（${config.value.timeout_minutes} 分钟）`,
  full: '全权（不弹卡片，立刻按推荐）',
}[config.value.mode]))

async function loadConfig() {
  try {
    config.value = await invoke<AutoReplyConfig>('auto_reply_get_config')
  }
  catch (e) {
    error.value = `读取失败：${e}`
  }
}

// 改完 0.5 秒自动保存：只靠失焦保存时，点 +/- 或直接关窗口都不会存
let saveTimer: ReturnType<typeof setTimeout> | undefined
function scheduleSave(value: number | null) {
  if (value == null)
    return
  clearTimeout(saveTimer)
  saveTimer = setTimeout(saveMinutes, 500)
}

async function saveMinutes() {
  try {
    config.value = await invoke<AutoReplyConfig>('auto_reply_set_timeout', { minutes: config.value.timeout_minutes })
    error.value = ''
  }
  catch (e) {
    error.value = `保存失败：${e}`
  }
}

onMounted(loadConfig)
</script>

<template>
  <n-space vertical size="large">
    <div class="flex items-center justify-between">
      <div>
        <div class="text-sm font-medium leading-relaxed">
          当前模式
        </div>
        <div class="text-xs opacity-60">
          在菜单栏托盘「无人值守」里切换
        </div>
      </div>
      <div class="flex items-center gap-2">
        <span class="text-sm">{{ modeText }}</span>
        <n-button size="tiny" quaternary @click="loadConfig">
          刷新
        </n-button>
      </div>
    </div>

    <div class="flex items-center justify-between">
      <div>
        <div class="text-sm font-medium leading-relaxed">
          超时分钟数
        </div>
        <div class="text-xs opacity-60">
          「超时按推荐」用，1–1440；你在卡片里打字会重新计时
        </div>
      </div>
      <n-input-number
        v-model:value="config.timeout_minutes"
        :min="1" :max="1440" size="small" style="width: 120px"
        @update:value="scheduleSave"
      />
    </div>

    <div class="text-xs opacity-60 leading-relaxed">
      自动回复只在第一个选项带「（推荐）」时选它；没有就让 agent 自己按推荐决定。push / 删除 / 部署等危险卡片只选「取消」类选项，没有就不选。每次自动回复都写进托盘「自动回复记录」。
    </div>

    <div v-if="error" class="text-xs text-red-500">
      {{ error }}
    </div>
  </n-space>
</template>

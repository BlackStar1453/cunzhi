<script setup lang="ts">
// 无人值守（ADR-0006）：配置单独存 auto_reply.json，托盘「无人值守」子菜单也能切换
import { invoke } from '@tauri-apps/api/core'
import { onMounted, ref } from 'vue'

type Mode = 'wait' | 'timeout' | 'full'
interface AutoReplyConfig {
  mode: Mode
  timeout_minutes: number
}

const config = ref<AutoReplyConfig>({ mode: 'wait', timeout_minutes: 60 })
const error = ref('')

const modeOptions = [
  { value: 'wait', label: '一直等', desc: '和以前一样，卡片一直等你回答' },
  { value: 'timeout', label: '超时按推荐', desc: '卡片等了下面设的分钟数没人答，就按推荐自动回复' },
  { value: 'full', label: '全权', desc: '不弹卡片，立刻按推荐自动回复（危险操作一律选「取消」）' },
]

async function loadConfig() {
  try {
    config.value = await invoke<AutoReplyConfig>('auto_reply_get_config')
  }
  catch (e) {
    error.value = `读取失败：${e}`
  }
}

async function saveConfig() {
  try {
    config.value = await invoke<AutoReplyConfig>('auto_reply_set_config', { config: config.value })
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
    <div>
      <div class="text-sm font-medium leading-relaxed mb-2">
        模式
      </div>
      <n-radio-group v-model:value="config.mode" @update:value="saveConfig">
        <n-space vertical>
          <n-radio v-for="opt in modeOptions" :key="opt.value" :value="opt.value">
            <span class="text-sm">{{ opt.label }}</span>
            <span class="text-xs opacity-60 ml-2">{{ opt.desc }}</span>
          </n-radio>
        </n-space>
      </n-radio-group>
    </div>

    <div class="flex items-center justify-between">
      <div>
        <div class="text-sm font-medium leading-relaxed">
          超时分钟数
        </div>
        <div class="text-xs opacity-60">
          「超时按推荐」用，1–1440；你在卡片里打字时不计时
        </div>
      </div>
      <n-input-number
        v-model:value="config.timeout_minutes"
        :min="1" :max="1440" size="small" style="width: 120px"
        @blur="saveConfig"
      />
    </div>

    <div class="text-xs opacity-60 leading-relaxed">
      自动回复只在第一个选项带「（推荐）」时选它；没有就让 agent 自己按推荐决定。push / 删除 / 部署等危险卡片只选「取消」。每次自动回复都写进托盘「自动回复记录」。
    </div>

    <div v-if="error" class="text-xs text-red-500">
      {{ error }}
    </div>
  </n-space>
</template>

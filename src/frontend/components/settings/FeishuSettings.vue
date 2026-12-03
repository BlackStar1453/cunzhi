<script setup lang="ts">
// 飞书机器人（ADR-0007）：手机上回答卡片。配置单独存 feishu.json，提问窗口每几秒重读，改完自动重连。
// 「本人」：先给机器人发一句话，这里会显示发消息的人，点「设为本人」；设之前谁的消息都不处理。
import { invoke } from '@tauri-apps/api/core'
import { onMounted, onUnmounted, ref } from 'vue'

interface FeishuConfig {
  enabled: boolean
  app_id: string
  app_secret: string
  user_open_id: string
}
interface LastSender {
  open_id: string
  text: string
  at: string
}

const config = ref<FeishuConfig>({ enabled: false, app_id: '', app_secret: '', user_open_id: '' })
const lastSender = ref<LastSender | null>(null)
const status = ref('')
const error = ref('')
const saved = ref(false)

async function load() {
  try {
    config.value = await invoke<FeishuConfig>('feishu_get_config')
  }
  catch (e) {
    error.value = `读取失败：${e}`
  }
}

async function refresh() {
  try {
    lastSender.value = await invoke<LastSender | null>('feishu_last_sender')
    status.value = await invoke<string>('feishu_status')
  }
  catch {}
}

async function save() {
  try {
    await invoke('feishu_save_config', { config: config.value })
    error.value = ''
    saved.value = true
    setTimeout(() => (saved.value = false), 1500)
  }
  catch (e) {
    error.value = `保存失败：${e}`
  }
}

async function setMe() {
  if (!lastSender.value)
    return
  config.value.user_open_id = lastSender.value.open_id
  await save()
}

// 连接状态、最近发消息的人由提问窗口写文件，这里轮询显示
let timer: ReturnType<typeof setInterval> | undefined
onMounted(async () => {
  await load()
  await refresh()
  timer = setInterval(refresh, 3000)
})
onUnmounted(() => clearInterval(timer))
</script>

<template>
  <n-space vertical size="large">
    <div class="flex items-center justify-between">
      <div>
        <div class="text-sm font-medium leading-relaxed">
          启用飞书
        </div>
        <div class="text-xs opacity-60">
          卡片同时推到飞书，谁先答算谁的；电脑上的提问窗口照常弹出
        </div>
      </div>
      <n-switch v-model:value="config.enabled" size="small" @update:value="save" />
    </div>

    <div>
      <div class="text-sm font-medium leading-relaxed mb-1">
        App ID / App Secret
      </div>
      <div class="text-xs opacity-60 mb-2">
        飞书开放平台 → 企业自建应用 → 凭证与基础信息
      </div>
      <n-space vertical size="small">
        <n-input v-model:value="config.app_id" placeholder="cli_xxxxxxxx" size="small" @blur="save" />
        <n-input
          v-model:value="config.app_secret" type="password" show-password-on="click"
          placeholder="App Secret" size="small" @blur="save"
        />
      </n-space>
    </div>

    <div>
      <div class="text-sm font-medium leading-relaxed mb-1">
        本人
      </div>
      <div class="text-xs opacity-60 mb-2">
        只处理本人的消息。先在飞书里给机器人发一句话，下面会显示发消息的人，确认是你再点「设为本人」
      </div>
      <div class="text-sm mb-2">
        当前：{{ config.user_open_id || '未设置（谁的消息都不处理）' }}
      </div>
      <div v-if="lastSender && lastSender.open_id !== config.user_open_id" class="flex items-center justify-between gap-2">
        <div class="text-xs">
          最近发消息：「{{ lastSender.text }}」<span class="opacity-60">（{{ lastSender.at }}，{{ lastSender.open_id }}）</span>
        </div>
        <n-button size="tiny" type="primary" @click="setMe">
          设为本人
        </n-button>
      </div>
    </div>

    <div class="flex items-center justify-between">
      <div class="text-sm font-medium leading-relaxed">
        连接状态
      </div>
      <span class="text-sm">{{ status || (config.enabled ? '等待提问窗口连接…' : '未启用') }}</span>
    </div>

    <div v-if="saved" class="text-xs text-green-600">
      已保存，提问窗口几秒内会重新连接
    </div>
    <div v-if="error" class="text-xs text-red-500">
      {{ error }}
    </div>
  </n-space>
</template>

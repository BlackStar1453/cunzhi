<script setup lang="ts">
import type { McpRequest } from '../../types/popup'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { useMessage } from 'naive-ui'
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { deliverResponse, useQuestionQueue } from '../../composables/useQuestionQueue'

import PopupActions from './PopupActions.vue'
import PopupContent from './PopupContent.vue'
import PopupInput from './PopupInput.vue'
import QueueCardBar from './QueueCardBar.vue'

interface AppConfig {
  theme: string
  window: {
    alwaysOnTop: boolean
    width: number
    height: number
    fixed: boolean
  }
  audio: {
    enabled: boolean
    url: string
  }
  reply: {
    enabled: boolean
    prompt: string
    detailEnabled?: boolean
    detailPrompt?: string
  }
}

interface Props {
  request: McpRequest | null
  appConfig: AppConfig
  mockMode?: boolean
  testMode?: boolean
}

interface Emits {
  response: [response: any]
  cancel: []
  themeChange: [theme: string]
  openMainLayout: []
  toggleAlwaysOnTop: []
  toggleAudioNotification: []
  updateAudioUrl: [url: string]
  testAudio: []
  stopAudio: []
  testAudioError: [error: any]
  updateWindowSize: [size: { width: number, height: number, fixed: boolean }]
}

const props = withDefaults(defineProps<Props>(), {
  mockMode: false,
  testMode: false,
})

const emit = defineEmits<Emits>()

// 使用消息提示
const message = useMessage()

// 提问窗口里显示来源 / 剩余张数 / 待会处理
const { isHost } = useQuestionQueue()

// 响应式状态
const loading = ref(false)
const submitting = ref(false)
const selectedOptions = ref<string[]>([])
const userInput = ref('')
const draggedImages = ref<string[]>([])
const inputRef = ref()

// 继续回复配置
const continueReplyEnabled = ref(true)
const continuePrompt = ref('请按照最佳实践继续')
// 详细查看配置（默认文案以 Rust 侧 DEFAULT_DETAIL_PROMPT 为准，这里只是拿不到配置时的兜底）
const detailViewEnabled = ref(true)
const detailPrompt = ref('我还没看懂这张卡片涉及的内容。请用 /show-me-html 把它做成可视化页面帮我理解，页面打开后把这张卡片原样重新提问一次。')

// 计算属性
const isVisible = computed(() => !!props.request)
const hasOptions = computed(() => (props.request?.predefined_options?.length ?? 0) > 0)
const canSubmit = computed(() => {
  if (hasOptions.value) {
    return selectedOptions.value.length > 0 || userInput.value.trim().length > 0 || draggedImages.value.length > 0
  }
  return userInput.value.trim().length > 0 || draggedImages.value.length > 0
})

// 无人值守（ADR-0006）：输入框里有没发出的内容（文字、勾选、图片）时，告诉提问窗口别自动回复
const hasDraft = computed(() => selectedOptions.value.length > 0 || userInput.value.trim().length > 0 || draggedImages.value.length > 0)
watch(hasDraft, (draft) => {
  const id = props.request?.id
  if (isHost.value && id)
    invoke('queue_set_draft', { id, hasDraft: draft }).catch(() => {})
}, { immediate: true })

// 获取输入组件的状态文本
const inputStatusText = computed(() => {
  return inputRef.value?.statusText || '等待输入...'
})

// 加载继续回复配置
async function loadReplyConfig() {
  try {
    // 提问窗口常驻：先从磁盘重读配置，设置进程里改过的继续提示词立即生效
    if (isHost.value)
      await invoke('reload_config').catch(() => {})
    const config = await invoke('get_reply_config')
    if (config) {
      const replyConfig = config as any
      continueReplyEnabled.value = replyConfig.enable_continue_reply ?? true
      continuePrompt.value = replyConfig.continue_prompt ?? '请按照最佳实践继续'
      detailViewEnabled.value = replyConfig.enable_detail_view ?? true
      if (replyConfig.detail_prompt)
        detailPrompt.value = replyConfig.detail_prompt
    }
  }
  catch (error) {
    console.log('加载继续回复配置失败，使用默认值:', error)
  }
}

// 监听配置变化（当从设置页面切换回来时）
watch(() => props.appConfig.reply, (newReplyConfig) => {
  if (newReplyConfig) {
    continueReplyEnabled.value = newReplyConfig.enabled
    continuePrompt.value = newReplyConfig.prompt
    if (newReplyConfig.detailEnabled !== undefined)
      detailViewEnabled.value = newReplyConfig.detailEnabled
    if (newReplyConfig.detailPrompt)
      detailPrompt.value = newReplyConfig.detailPrompt
  }
}, { deep: true, immediate: true })

// Telegram事件监听器
let telegramUnlisten: (() => void) | null = null
let telegramStatusUnlisten: (() => void) | null = null
let unmounted = false

// Telegram 监听状态（ADR-0003）：轮询出错 / 被别的进程占用时在卡片上提示，恢复后清掉
const telegramStatusText = ref('')

async function setupTelegramStatusListener() {
  try {
    const unlisten = await listen('telegram-status', (event) => {
      const payload = event.payload as any
      if (payload?.request_id && payload.request_id !== props.request?.id)
        return
      if (payload?.state === 'ok')
        telegramStatusText.value = ''
      else if (payload?.state === 'conflict')
        telegramStatusText.value = `Telegram 未监听：${payload.detail}`
      else
        telegramStatusText.value = `Telegram 监听异常：${payload?.detail ?? ''}`
    })
    if (unmounted) {
      unlisten()
      return
    }
    telegramStatusUnlisten = unlisten
  }
  catch (error) {
    console.error('🎯 [McpPopup] 设置Telegram状态监听器失败:', error)
  }
}

// 监听请求变化
watch(() => props.request, (newRequest) => {
  if (newRequest) {
    resetForm()
    loading.value = true
    // 每次显示弹窗时重新加载配置
    loadReplyConfig()
    setTimeout(() => {
      loading.value = false
    }, 300)
  }
}, { immediate: true })

// 设置Telegram事件监听
async function setupTelegramListener() {
  try {
    const unlisten = await listen('telegram-event', (event) => {
      console.log('🎯 [McpPopup] 收到Telegram事件:', event)
      console.log('🎯 [McpPopup] 事件payload:', event.payload)
      handleTelegramEvent(event.payload as any)
    })
    // 换卡片时组件可能在注册完成前就被卸载：立刻注销，免得旧卡片的监听留下来
    if (unmounted) {
      unlisten()
      return
    }
    telegramUnlisten = unlisten
    console.log('🎯 [McpPopup] Telegram事件监听器已设置')
  }
  catch (error) {
    console.error('🎯 [McpPopup] 设置Telegram事件监听器失败:', error)
  }
}

// 处理Telegram事件
function handleTelegramEvent(event: any) {
  // 只处理属于本张卡片的事件：换卡片前在途的旧事件不作数（ADR-0001）
  if (event.request_id && event.request_id !== props.request?.id)
    return
  console.log('🎯 [McpPopup] 开始处理事件:', event.type)

  switch (event.type) {
    case 'option_toggled':
      console.log('🎯 [McpPopup] 处理选项切换:', event.option)
      handleOptionToggle(event.option)
      break
    case 'text_updated':
      console.log('🎯 [McpPopup] 处理文本更新:', event.text)
      handleTextUpdate(event.text)
      break
    case 'continue_pressed':
      console.log('🎯 [McpPopup] 处理继续按钮')
      handleContinue()
      break
    case 'send_pressed':
      console.log('🎯 [McpPopup] 处理发送按钮')
      handleSubmit()
      break
    default:
      console.log('🎯 [McpPopup] 未知事件类型:', event.type)
  }
}

// 处理选项切换
function handleOptionToggle(option: string) {
  // 只接受本张卡片的选项：Telegram 里其他卡片的旧按钮不作数（ADR-0001）
  if (!props.request?.predefined_options?.includes(option))
    return
  const index = selectedOptions.value.indexOf(option)
  if (index > -1) {
    // 取消选择
    selectedOptions.value.splice(index, 1)
  }
  else {
    // 添加选择
    selectedOptions.value.push(option)
  }

  // 同步到PopupInput组件
  if (inputRef.value) {
    inputRef.value.updateData({ selectedOptions: selectedOptions.value })
  }
}

// 处理文本更新
function handleTextUpdate(text: string) {
  userInput.value = text

  // 同步到PopupInput组件
  if (inputRef.value) {
    inputRef.value.updateData({ userInput: text })
  }
}

// 组件挂载时设置监听器和加载配置
onMounted(() => {
  loadReplyConfig()
  setupTelegramListener()
  setupTelegramStatusListener()
})

// 组件卸载时清理监听器
onUnmounted(() => {
  unmounted = true
  if (telegramUnlisten) {
    telegramUnlisten()
  }
  if (telegramStatusUnlisten) {
    telegramStatusUnlisten()
  }
})

// 重置表单
function resetForm() {
  telegramStatusText.value = ''
  selectedOptions.value = []
  userInput.value = ''
  draggedImages.value = []
  submitting.value = false
}

// 处理提交
async function handleSubmit() {
  if (!canSubmit.value || submitting.value)
    return

  submitting.value = true

  try {
    // 使用新的结构化数据格式
    const response = {
      user_input: userInput.value.trim() || null,
      selected_options: selectedOptions.value,
      images: draggedImages.value.map(imageData => ({
        data: imageData.split(',')[1], // 移除 data:image/png;base64, 前缀
        media_type: 'image/png',
        filename: null,
      })),
      metadata: {
        timestamp: new Date().toISOString(),
        request_id: props.request?.id || null,
        source: 'popup',
      },
    }

    // 如果没有任何有效内容，设置默认用户输入
    if (!response.user_input && response.selected_options.length === 0 && response.images.length === 0) {
      response.user_input = '用户确认继续'
    }

    if (props.mockMode) {
      // 模拟模式下的延迟
      await new Promise(resolve => setTimeout(resolve, 1000))
      message.success('模拟响应发送成功')
    }
    else {
      // 实际发送响应
      await deliverResponse(props.request?.id, response)
    }

    emit('response', response)
  }
  catch (error) {
    console.error('提交响应失败:', error)
    message.error('提交失败，请重试')
  }
  finally {
    submitting.value = false
  }
}

// 处理输入更新
function handleInputUpdate(data: { userInput: string, selectedOptions: string[], draggedImages: string[] }) {
  userInput.value = data.userInput
  selectedOptions.value = data.selectedOptions
  draggedImages.value = data.draggedImages
}

// 处理图片添加 - 移除重复逻辑，避免双重添加
function handleImageAdd(_image: string) {
  // 这个函数现在只是为了保持接口兼容性，实际添加在PopupInput中完成
}

// 处理图片移除
function handleImageRemove(index: number) {
  draggedImages.value.splice(index, 1)
}

// 处理继续按钮点击
async function handleContinue() {
  if (submitting.value)
    return

  submitting.value = true

  try {
    // 使用新的结构化数据格式
    const response = {
      user_input: continuePrompt.value,
      selected_options: [],
      images: [],
      metadata: {
        timestamp: new Date().toISOString(),
        request_id: props.request?.id || null,
        source: 'popup_continue',
      },
    }

    if (props.mockMode) {
      // 模拟模式下的延迟
      await new Promise(resolve => setTimeout(resolve, 1000))
      message.success('继续请求发送成功')
    }
    else {
      // 实际发送继续请求
      await deliverResponse(props.request?.id, response)
    }

    emit('response', response)
  }
  catch (error) {
    console.error('发送继续请求失败:', error)
    message.error('继续请求失败，请重试')
  }
  finally {
    submitting.value = false
  }
}

// 处理详细查看按钮点击：把固定文案（加上输入框里已打的字）作为回答发回，
// agent 收到后用 show-me-html 讲明白，再重新提问同一张卡片
async function handleDetail() {
  if (submitting.value)
    return

  submitting.value = true

  try {
    const focus = userInput.value.trim()
    const response = {
      user_input: focus ? `${detailPrompt.value}\n\n我特别想弄清楚的是：${focus}` : detailPrompt.value,
      selected_options: [],
      images: [],
      metadata: {
        timestamp: new Date().toISOString(),
        request_id: props.request?.id || null,
        source: 'popup_detail',
      },
    }

    if (props.mockMode) {
      await new Promise(resolve => setTimeout(resolve, 1000))
      message.success('详细查看请求发送成功')
    }
    else {
      await deliverResponse(props.request?.id, response)
    }

    emit('response', response)
  }
  catch (error) {
    console.error('发送详细查看请求失败:', error)
    message.error('详细查看请求失败，请重试')
  }
  finally {
    submitting.value = false
  }
}

// 处理引用消息
function handleQuoteMessage(messageContent: string) {
  if (inputRef.value) {
    inputRef.value.handleQuoteMessage(messageContent)
  }
}

// 处理增强按钮点击
async function handleEnhance() {
  if (submitting.value)
    return

  submitting.value = true

  try {
    // 构建增强prompt
    const enhancePrompt = `Use the following prompt to optimize and enhance the context of the content in 《》, and return the enhanced result by calling the tool '寸止' after completion.Here is an instruction that I'd like to give you, but it needs to be improved. Rewrite and enhance this instruction to make it clearer, more specific, less ambiguous, and correct any mistakes. Reply immediately with your answer, even if you're not sure. Consider the context of our conversation history when enhancing the prompt. Reply with the following format:

### BEGIN RESPONSE ###
Here is an enhanced version of the original instruction that is more specific and clear:
<augment-enhanced-prompt>enhanced prompt goes here</augment-enhanced-prompt>

### END RESPONSE ###

Here is my original instruction:

《${userInput.value.trim()}》`

    // 使用新的结构化数据格式
    const response = {
      user_input: enhancePrompt,
      selected_options: [],
      images: [],
      metadata: {
        timestamp: new Date().toISOString(),
        request_id: props.request?.id || null,
        source: 'popup_enhance',
      },
    }

    if (props.mockMode) {
      // 模拟模式下的延迟
      await new Promise(resolve => setTimeout(resolve, 1000))
      message.success('增强请求发送成功')
    }
    else {
      // 实际发送增强请求
      await deliverResponse(props.request?.id, response)
    }

    emit('response', response)
  }
  catch (error) {
    console.error('发送增强请求失败:', error)
    message.error('增强请求失败，请重试')
  }
  finally {
    submitting.value = false
  }
}
</script>

<template>
  <div v-if="isVisible" class="flex flex-col flex-1">
    <!-- 内容区域 - 可滚动 -->
    <div class="flex-1 overflow-y-auto scrollbar-thin">
      <QueueCardBar v-if="isHost" />
      <div v-if="telegramStatusText" class="mx-2 mt-2 px-3 py-1.5 text-xs rounded-lg flex items-start gap-2 bg-warning/10 dark:bg-warning/20 border border-warning/20 dark:border-warning/30 text-warning">
        <div class="i-carbon-warning mt-0.5 flex-shrink-0" />
        <span>{{ telegramStatusText }}</span>
      </div>

      <!-- 消息内容 - 允许选中 -->
      <div class="mx-2 mt-2 mb-1 px-4 py-3 bg-black-100 rounded-lg select-text" data-guide="popup-content">
        <PopupContent :request="request" :loading="loading" :current-theme="props.appConfig.theme" @quote-message="handleQuoteMessage" />
      </div>

      <!-- 输入和选项 - 允许选中 -->
      <div class="px-4 pb-3 bg-black select-text">
        <PopupInput
          ref="inputRef" :request="request" :loading="loading" :submitting="submitting"
          @update="handleInputUpdate" @image-add="handleImageAdd" @image-remove="handleImageRemove"
        />
      </div>
    </div>

    <!-- 底部操作栏 - 固定在底部 -->
    <div class="flex-shrink-0 bg-black-100 border-t-2 border-black-200" data-guide="popup-actions">
      <PopupActions
        :request="request" :loading="loading" :submitting="submitting" :can-submit="canSubmit"
        :continue-reply-enabled="continueReplyEnabled" :detail-view-enabled="detailViewEnabled"
        :input-status-text="inputStatusText"
        @submit="handleSubmit" @continue="handleContinue" @enhance="handleEnhance" @detail="handleDetail"
      />
    </div>
  </div>
</template>

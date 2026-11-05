import type { McpRequest } from '../types/popup'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { computed, ref } from 'vue'

/**
 * 提问窗口的卡片队列（ADR-0001）：所有提问进同一个窗口，答完一张自动换下一张。
 * 只有 `等一下 --queue-host` 启动的进程是提问窗口；独立弹窗仍是答完即退出。
 */
export interface QueueCard {
  id: string
  request: McpRequest
  enqueued_at_ms: number
}

const isHost = ref(false)
const cards = ref<QueueCard[]>([])
const head = computed(() => cards.value[0] ?? null)
let started: Promise<boolean> | null = null

/** 判断本进程是不是提问窗口；是则开始跟随队列。 */
export function startQuestionQueue(): Promise<boolean> {
  started ??= (async () => {
    try {
      isHost.value = await invoke<boolean>('queue_is_host')
    }
    catch (error) {
      console.error('判断提问窗口失败:', error)
      isHost.value = false
    }
    if (!isHost.value)
      return false
    let pushes = 0
    await listen<QueueCard[]>('queue-updated', (event) => {
      pushes++
      cards.value = event.payload
    })
    // 读快照期间收到过推送就丢弃快照：推送带的是完整的最新队列，快照可能更旧
    const pushesBefore = pushes
    const snapshot = await invoke<QueueCard[]>('queue_snapshot')
    if (pushes === pushesBefore)
      cards.value = snapshot
    return true
  })()
  return started
}

/** 送出回答：提问窗口里交回队列，独立弹窗里写 stdout 后退出。 */
export async function deliverResponse(requestId: string | null | undefined, response: any) {
  if (isHost.value) {
    if (requestId)
      await invoke('queue_answer', { id: requestId, response })
    return
  }
  await invoke('send_mcp_response', { response })
  await invoke('exit_app')
}

/** 待会处理：这张移出队列，放进托盘「待会处理（N）」，在那里点回来（ADR-0005）。 */
export async function parkForLater(id: string) {
  await invoke('queue_park', { id })
}

/** 来源：工作目录 `path:branch` 或 `path` → 项目名与分支。 */
export function describeSource(sessionId?: string | null): { project: string, branch: string | null } {
  if (!sessionId || sessionId.startsWith('session_'))
    return { project: '未知项目', branch: null }
  // 分支名可以带斜杠（feature/x），按最后一个冒号切；位置 1 是 Windows 盘符不算
  const colon = sessionId.lastIndexOf(':')
  const hasBranch = colon > 1 && colon < sessionId.length - 1
  const path = hasBranch ? sessionId.slice(0, colon) : sessionId
  const project = path.replace(/\/+$/, '').split('/').pop() || path
  return { project, branch: hasBranch ? sessionId.slice(colon + 1) : null }
}

/** 已等待多久。 */
export function describeWaited(enqueuedAtMs: number, nowMs: number): string {
  const minutes = Math.floor(Math.max(0, nowMs - enqueuedAtMs) / 60000)
  if (minutes < 1)
    return '刚刚'
  if (minutes < 60)
    return `已等 ${minutes} 分钟`
  return `已等 ${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分`
}

export function useQuestionQueue() {
  return { isHost, cards, head }
}

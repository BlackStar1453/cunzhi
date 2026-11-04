<script setup lang="ts">
// 寄存窗口（ADR-0004）：左边寄存列表，右边交接文档，「开始」开新终端接着做，「删除」只删登记。
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import MarkdownIt from 'markdown-it'
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { useTheme } from '../../composables/useTheme'

interface StashEntry {
  id: string
  project: string
  doc: string
  title: string
  summary: string
  branch: string
  created_at: string
}

const { naiveTheme, loadTheme } = useTheme()
// 不自动识别链接（`HANDOFF.md` 会被当成域名）；文档里的链接点了也不跳转，否则整个寄存窗口会被导航走
const md = new MarkdownIt({ html: false, linkify: false, breaks: false })

function blockLinks(e: MouseEvent) {
  if ((e.target as HTMLElement | null)?.closest('a'))
    e.preventDefault()
}

const entries = ref<StashEntry[]>([])
const selectedId = ref<string | null>(null)
const docHtml = ref('')
const docError = ref('')
const notice = ref<{ type: 'error' | 'success', text: string } | null>(null)
const starting = ref(false)
const confirmDelete = ref(false)

const selected = computed(() => entries.value.find(e => e.id === selectedId.value) ?? null)

function projectName(p: string) {
  return p.split('/').filter(Boolean).pop() ?? p
}

function formatDate(s: string) {
  const d = new Date(s)
  if (Number.isNaN(d.getTime()))
    return s
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}

function applyEntries(list: StashEntry[]) {
  entries.value = list
  if (!list.some(e => e.id === selectedId.value))
    selectedId.value = list[0]?.id ?? null
}

// 读取期间收到过推送，就丢弃这次读到的列表（推送更新，lessons 第二节）
let pushVersion = 0
async function refresh() {
  const version = pushVersion
  try {
    const list = await invoke<StashEntry[]>('stash_list')
    if (version === pushVersion)
      applyEntries(list)
  }
  catch (e) {
    notice.value = { type: 'error', text: String(e) }
  }
}

watch(selectedId, async (id) => {
  confirmDelete.value = false
  docHtml.value = ''
  docError.value = ''
  if (!id)
    return
  try {
    const text = await invoke<string>('stash_read_doc', { id })
    if (selectedId.value === id)
      docHtml.value = md.render(text)
  }
  catch (e) {
    if (selectedId.value === id)
      docError.value = String(e)
  }
})

async function start() {
  const entry = selected.value
  if (!entry || starting.value)
    return
  starting.value = true
  notice.value = null
  try {
    await invoke('stash_start', { id: entry.id })
    notice.value = { type: 'success', text: `已在新终端开始「${entry.title}」，已从寄存移除` }
    await refresh()
  }
  catch (e) {
    notice.value = { type: 'error', text: String(e) }
  }
  finally {
    starting.value = false
  }
}

async function remove() {
  const entry = selected.value
  if (!entry)
    return
  if (!confirmDelete.value) {
    confirmDelete.value = true
    return
  }
  notice.value = null
  try {
    await invoke('stash_delete', { id: entry.id })
    notice.value = { type: 'success', text: `已删除寄存「${entry.title}」（交接文档仍在项目里）` }
    await refresh()
  }
  catch (e) {
    notice.value = { type: 'error', text: String(e) }
  }
}

let unlisten: (() => void) | null = null
let unmounted = false
onMounted(async () => {
  loadTheme()
  refresh()
  const off = await listen<StashEntry[]>('stash-updated', (e) => {
    pushVersion++
    applyEntries(e.payload)
  })
  // 卸载后才注册完成的监听要立即注销（lessons 第二节）
  if (unmounted)
    off()
  else
    unlisten = off
})
onUnmounted(() => {
  unmounted = true
  unlisten?.()
})
</script>

<template>
  <div class="min-h-screen bg-surface text-on-surface transition-colors duration-200">
    <n-config-provider :theme="naiveTheme">
      <div class="h-screen flex">
        <!-- 列表 -->
        <aside class="w-72 shrink-0 border-r border-gray-500/20 flex flex-col">
          <div class="px-4 pt-8 pb-2 text-sm font-semibold opacity-80">
            寄存（{{ entries.length }}）
          </div>
          <n-scrollbar class="flex-1">
            <div
              v-for="e in entries" :key="e.id"
              class="mx-2 mb-1 px-3 py-2 rounded-lg cursor-pointer transition-colors"
              :class="e.id === selectedId ? 'bg-primary-500/15' : 'hover:bg-gray-500/10'"
              @click="selectedId = e.id"
            >
              <div class="text-sm font-medium truncate">
                {{ e.title }}
              </div>
              <div v-if="e.summary" class="text-xs opacity-70 line-clamp-2 mt-0.5">
                {{ e.summary }}
              </div>
              <div class="text-xs opacity-50 mt-1 truncate">
                {{ projectName(e.project) }}<template v-if="e.branch">
                  · {{ e.branch }}
                </template> · {{ formatDate(e.created_at) }}
              </div>
            </div>
          </n-scrollbar>
        </aside>

        <!-- 详情 -->
        <main class="flex-1 min-w-0 flex flex-col">
          <div v-if="notice" class="px-5 pt-8">
            <n-alert :type="notice.type" closable @close="notice = null">
              {{ notice.text }}
            </n-alert>
          </div>
          <div v-if="!selected" class="flex-1 flex items-center justify-center">
            <n-empty description="没有寄存。在终端里运行 /stash 寄存一件没做完的事。" />
          </div>
          <template v-else>
            <header class="px-5 pt-8 pb-3 border-b border-gray-500/20">
              <div class="flex items-start gap-3">
                <div class="min-w-0 flex-1">
                  <div class="text-base font-semibold truncate">
                    {{ selected.title }}
                  </div>
                  <div class="text-xs opacity-60 mt-1 break-all">
                    {{ selected.project }}/{{ selected.doc }}
                  </div>
                </div>
                <n-button type="primary" :loading="starting" @click="start">
                  开始
                </n-button>
                <n-button :type="confirmDelete ? 'error' : 'default'" :disabled="starting" @click="remove">
                  {{ confirmDelete ? '确认删除' : '删除' }}
                </n-button>
              </div>
              <div v-if="starting" class="text-xs opacity-60 mt-2">
                正在开新终端，最多等 20 秒确认 claude 起来…
              </div>
            </header>
            <n-scrollbar class="flex-1">
              <div class="px-5 py-4">
                <n-alert v-if="docError" type="warning">
                  {{ docError }}
                </n-alert>
                <!-- eslint-disable-next-line vue/no-v-html -- markdown-it 已关闭 html，正文来自本机交接文档 -->
                <div v-else class="markdown-content prose prose-sm max-w-none" @click="blockLinks" v-html="docHtml" />
              </div>
            </n-scrollbar>
          </template>
        </main>
      </div>
    </n-config-provider>
  </div>
</template>

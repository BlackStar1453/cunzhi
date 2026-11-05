<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { describeSource, describeWaited, parkForLater, useQuestionQueue } from '../../composables/useQuestionQueue'

// 提问窗口里卡片顶部一行：来源、已等待多久、还有几张、待会处理（ADR-0001、ADR-0005）
const { cards, head } = useQuestionQueue()
const now = ref(Date.now())
let timer: ReturnType<typeof setInterval> | null = null
onMounted(() => {
  timer = setInterval(() => (now.value = Date.now()), 30000)
})
onUnmounted(() => {
  if (timer)
    clearInterval(timer)
})

const source = computed(() => describeSource(head.value?.request.session_id))
const waited = computed(() => head.value ? describeWaited(head.value.enqueued_at_ms, now.value) : '')
const remaining = computed(() => Math.max(0, cards.value.length - 1))
const laterPending = ref(false)

async function handleLater() {
  if (!head.value || laterPending.value)
    return
  laterPending.value = true
  try {
    await parkForLater(head.value.id)
  }
  finally {
    laterPending.value = false
  }
}
</script>

<template>
  <div v-if="head" class="mx-2 mt-2 flex items-center justify-between gap-2 text-xs opacity-80 select-none">
    <div class="flex items-center gap-2 min-w-0">
      <div class="i-carbon-folder w-3.5 h-3.5 flex-shrink-0" />
      <span class="truncate font-medium">{{ source.project }}</span>
      <span v-if="source.branch" class="truncate opacity-70">{{ source.branch }}</span>
      <span class="opacity-70 flex-shrink-0">· {{ waited }}</span>
    </div>
    <div class="flex items-center gap-2 flex-shrink-0">
      <span>{{ remaining > 0 ? `后面还有 ${remaining} 张` : '只剩这一张' }}</span>
      <n-button size="tiny" secondary :disabled="laterPending" title="先放进托盘「待会处理」，agent 继续等；在托盘里点它回来" @click="handleLater">
        待会处理
      </n-button>
    </div>
  </div>
</template>

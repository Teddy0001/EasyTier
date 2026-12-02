<script setup lang="ts">
import { ref } from 'vue'
import { RemoteManagement } from 'easytier-frontend-lib'
import { Toast, ConfirmDialog, DynamicDialog } from 'primevue'
import { HttpRemoteClient } from './httpClient'

const api = new HttpRemoteClient()
const instanceId = ref<string | undefined>(undefined)
</script>

<template>
  <Toast position="bottom-right" />
  <ConfirmDialog />
  <DynamicDialog />
  <div class="h-screen w-screen flex flex-col bg-surface-0 dark:bg-surface-950 text-surface-900 dark:text-surface-0">
    <header class="flex items-center gap-3 px-4 py-3 border-b border-surface-200 dark:border-surface-800 shrink-0">
      <span class="font-semibold">EasyTier 本机控制台</span>
      <span class="text-xs opacity-60">本地网页版（复用官方 UI）</span>
    </header>
    <RemoteManagement class="flex-1 overflow-y-auto" :api="api" v-model:instance-id="instanceId" />
  </div>
</template>

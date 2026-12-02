<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!--
  publik edition (publik/README.md): "Sign in with publik", over the whole window until the person
  is signed in. The Rust gate (src-tauri/src/publik.rs, publik_gate.rs) decides what to show and what
  each button does; this shows its current screen and reports presses. The words are publik's own.
-->
<template>
  <div
    v-if="open"
    class="fixed inset-0 z-[1000] flex items-center justify-center bg-base-100 text-base-content"
    role="dialog"
    aria-modal="true"
    aria-labelledby="publik-gate-title"
  >
    <div class="absolute inset-x-0 top-0 h-12" data-tauri-drag-region aria-hidden="true"/>
    <div v-if="screen" class="flex w-full max-w-sm flex-col items-center gap-4 px-8 text-center">
      <app-mark class="size-14 text-base-content"/>
      <h1 id="publik-gate-title" class="text-2xl font-semibold tracking-tight">{{ screen.title }}</h1>
      <p class="text-base-content/70">{{ screen.body }}</p>
      <div class="mt-2 flex w-full flex-col gap-2">
        <button
          v-for="([id, label], i) in screen.buttons"
          :key="id"
          class="btn w-full"
          :class="i === 0 ? 'btn-primary' : 'btn-ghost'"
          @click="press(id)"
        >{{ label }}</button>
      </div>
      <p v-if="screen.note" class="text-sm text-base-content/60" role="status">{{ screen.note }}</p>
    </div>
    <span v-else class="loading loading-spinner loading-md opacity-60" aria-label="Loading"/>
  </div>
</template>

<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import AppMark from '../components/AppMark.vue';

type Screen = {
  id: string;
  title: string;
  body: string;
  note: string | null;
  buttons: [string, string][];
};

const open = ref(true);
const screen = ref<Screen | null>(null);
let timer: ReturnType<typeof setInterval> | undefined;
const unlisten: Promise<UnlistenFn>[] = [];

const read = async () => {
  try {
    const view = await invoke<{ open: boolean; screen: Screen | null }>('publik_gate_screen');
    open.value = view.open;
    screen.value = view.screen;
  } catch {
    // The browser test build has no gate; the real app always has it, so keep the cover there.
    if (__E2E__) open.value = false;
  }
  if (!open.value && timer) {
    clearInterval(timer);
    timer = undefined;
  }
};

const press = (id: string) => void invoke('publik_gate_press', { id }).catch(() => {});

onMounted(() => {
  void read();
  timer = setInterval(() => void read(), 500);
  const reread = () => void read();
  unlisten.push(listen('publik-gate', reread), listen('publik-signed-in', reread));
});

onBeforeUnmount(() => {
  if (timer) clearInterval(timer);
  unlisten.forEach(u => void u.then(f => f()));
});
</script>

<template>
  <router-view/>
  <the-toaster/>
  <publik-gate/><!-- publik edition: Sign in with publik -->
</template>

<script setup lang="ts">
import TheToaster from './components/TheToaster.vue';
import PublikGate from './publik/PublikGate.vue'; // publik edition
import { useBinariesStore } from './stores/binaries';
import { useRouter } from 'vue-router';
import { useToastStore } from './stores/toast';
import { invoke } from '@tauri-apps/api/core';
import { useI18n } from 'vue-i18n';

const { t } = useI18n();
const router = useRouter();
const binariesStore = useBinariesStore();
const toastStore = useToastStore();

const checkTools = async () => {
  const toolsToEnsure = await binariesStore.check();
  if (toolsToEnsure.length > 0) {
    await router.push('/install');
  }
};

// Updates install silently in the background; after one, say so once.
const showUpdateNotice = async () => {
  try {
    const version = await invoke<string | null>('updater_take_notice');
    if (version) {
      toastStore.showToast(t('updater.updated', { version }), { style: 'subtle', duration: 5000 });
    }
  } catch (e) {
    console.warn('Unable to read the update notice:', e);
  }
};

checkTools().catch(console.error);
void showUpdateNotice();
</script>

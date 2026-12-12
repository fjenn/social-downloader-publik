<template>
  <article class="relative w-full rounded-box bg-base-100 border border-base-300 p-3">
    <button
        type="button"
        class="absolute top-2 right-2 z-10 w-8 h-8 grid place-items-center rounded-full text-base-content/45 hover:text-base-content hover:bg-base-200 transition-colors"
        :aria-label="t('preview.close')"
        @click="emit('close')"
    >
      <x-mark-icon class="w-4 h-4"/>
    </button>

    <div v-if="isLoading" class="flex gap-4 items-center" aria-busy="true">
      <div class="skeleton w-48 shrink-0 aspect-video rounded-xl bg-base-200"></div>
      <div class="flex-1 flex flex-col gap-2.5 pr-10">
        <div class="skeleton h-4 w-3/4 bg-base-200"></div>
        <div class="skeleton h-3 w-1/3 bg-base-200"></div>
        <p class="text-sm text-base-content/50 mt-1">{{ t('preview.loading') }}</p>
      </div>
    </div>

    <div v-else-if="isError" class="flex flex-col items-center text-center gap-3 py-6 px-10">
      <p class="font-medium">{{ t('home.errors.fetchFailed') }}</p>
      <p v-if="errorReason" class="text-sm text-base-content/50 max-w-md line-clamp-2" :title="errorDetail">{{ errorReason }}</p>
      <button type="button" class="btn btn-primary rounded-full px-6 h-10 min-h-0 border-0" @click="emit('retry')">
        {{ t('preview.tryAgain') }}
      </button>
    </div>

    <div v-else class="flex gap-4">
      <figure class="relative w-56 max-sm:w-40 self-start shrink-0 aspect-video rounded-xl overflow-hidden bg-base-200">
        <img
            v-if="group.thumbnail && !thumbFailed"
            :src="group.thumbnail"
            :alt="t('preview.thumbnailAlt')"
            class="w-full h-full object-cover"
            @error="thumbFailed = true"
        />
        <platform-icon v-else-if="platform" :platform="platform" class="absolute inset-0 m-auto w-8 h-8 opacity-25"/>
        <span v-if="duration" class="absolute bottom-1.5 right-1.5 px-1.5 py-0.5 rounded-md bg-black/70 text-white text-xs tabular-nums">
          {{ duration }}
        </span>
      </figure>

      <div class="flex-1 min-w-0 flex flex-col gap-1">
        <p v-if="source" class="flex items-center gap-1.5 text-xs text-base-content/50 pr-8">
          <platform-icon v-if="platform" :platform="platform" class="w-3.5 h-3.5"/>
          {{ source }}
        </p>
        <h2 class="font-semibold leading-snug line-clamp-2 break-words pr-8" :title="title">{{ title }}</h2>
        <p v-if="subline" class="text-sm text-base-content/55 truncate pr-8">{{ subline }}</p>

        <div class="mt-auto pt-3 flex items-center justify-between gap-3 flex-wrap">
          <mode-toggle v-model="qualityStore.mode"/>
          <div class="flex items-center gap-2">
            <button
                v-if="canTranscribe"
                type="button"
                class="h-11 px-4 rounded-full text-[15px] font-medium flex items-center gap-2 transition-colors"
                :class="transcriptOpen ? 'bg-base-200 text-base-content' : 'text-base-content/70 hover:text-base-content hover:bg-base-200'"
                :aria-expanded="transcriptOpen"
                @click="transcriptOpen = !transcriptOpen"
            >
              <document-text-icon class="w-4.5 h-4.5"/>
              {{ t('transcript.button') }}
            </button>
            <button
                type="button"
                class="btn btn-primary h-11 min-h-0 px-7 rounded-full border-0 text-[15px] font-medium gap-2"
                @click="emit('download')"
            >
              <arrow-down-tray-icon class="w-4.5 h-4.5"/>
              {{ t('preview.download') }}
            </button>
          </div>
        </div>
      </div>
    </div>

    <transcript-panel
        v-if="transcriptOpen && canTranscribe"
        :key="group.id"
        :url="group.url"
        :title="title"
    />
  </article>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { ArrowDownTrayIcon, DocumentTextIcon, XMarkIcon } from '@heroicons/vue/24/outline';
import PlatformIcon from './PlatformIcon.vue';
import ModeToggle from './ModeToggle.vue';
import TranscriptPanel from './TranscriptPanel.vue';
import { Group } from '../../tauri/types/group';
import { MediaState } from '../../stores/media/state';
import { useQualityStore } from '../../stores/quality';
import { useGroupInfo } from '../../composables/useGroupInfo';

const props = defineProps<{ group: Group; state?: MediaState }>();
const emit = defineEmits<{ download: []; close: []; retry: [] }>();

const { t } = useI18n();
const qualityStore = useQualityStore();
const thumbFailed = ref(false);
const transcriptOpen = ref(false);
watch(() => props.group.id, () => transcriptOpen.value = false);

const { platform, title, duration, source, errorReason, errorDetail } = useGroupInfo(() => props.group);

const isError = computed(() => props.state === MediaState.error);
const isLoading = computed(() => !isError.value && props.state !== MediaState.configure);

// One video only: playlists and multi-item posts have no single transcript.
const canTranscribe = computed(() => !props.group.isCombined && props.group.total <= 1
  && (props.group.entries?.length ?? 0) <= 1);

const subline = computed(() => {
  const parts: string[] = [];
  if (props.group.uploader) parts.push(props.group.uploader);
  if (props.group.isCombined || props.group.total > 1) {
    parts.push(t('preview.items', { n: props.group.entries?.length ?? props.group.total }));
  }
  return parts.join(' · ');
});
</script>

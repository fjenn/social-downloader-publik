<template>
  <section class="mt-3 pt-3 border-t border-base-300" :aria-label="t('transcript.title')">
    <div v-if="phase === 'finding'" class="flex items-center gap-2.5 py-3 text-sm text-base-content/55" aria-busy="true">
      <span class="loading loading-spinner loading-xs"></span>
      {{ t('transcript.finding') }}
    </div>

    <div v-else-if="phase === 'none'" class="flex flex-col items-center text-center gap-2 py-4 px-6">
      <p class="font-medium">{{ t('transcript.noCaptions') }}</p>
      <p class="text-sm text-base-content/55 max-w-md">
        {{ modelReady ? t('transcript.localNote') : t('transcript.localNoteFirst', { size: modelSize }) }}
      </p>
      <button type="button" class="btn btn-primary rounded-full px-6 h-10 min-h-0 border-0 mt-1" @click="runLocal">
        {{ t('transcript.transcribeHere') }}
      </button>
    </div>

    <div v-else-if="phase === 'local'" class="flex flex-col gap-2.5 py-3" aria-busy="true">
      <div class="flex items-center justify-between gap-3 text-sm">
        <span class="text-base-content/70">{{ stageLabel }}</span>
        <button type="button" class="text-base-content/55 hover:text-base-content px-2 h-7 rounded-full hover:bg-base-200" @click="cancel">
          {{ t('transcript.cancel') }}
        </button>
      </div>
      <progress
          class="progress progress-primary w-full h-1.5"
          :value="percent ?? undefined"
          max="100"
      ></progress>
    </div>

    <div v-else-if="phase === 'error'" class="flex flex-col items-center text-center gap-2 py-4 px-6">
      <p class="font-medium">{{ t('transcript.failed') }}</p>
      <p v-if="error" class="text-sm text-base-content/50 max-w-md line-clamp-2" :title="error">{{ error }}</p>
      <button type="button" class="btn btn-ghost rounded-full px-5 h-9 min-h-0 mt-1" @click="start">
        {{ t('preview.tryAgain') }}
      </button>
    </div>

    <div v-else-if="phase === 'ready' && transcript" class="flex flex-col gap-2">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <p class="text-xs text-base-content/50">{{ sourceLine }}</p>
        <div class="flex items-center gap-1">
          <button
              type="button"
              class="flex items-center gap-1.5 h-8 px-3 rounded-full text-sm transition-colors"
              :class="showTimes ? 'bg-base-200 text-base-content' : 'text-base-content/55 hover:text-base-content hover:bg-base-200'"
              :aria-pressed="showTimes"
              @click="showTimes = !showTimes"
          >
            <clock-icon class="w-4 h-4"/>
            {{ t('transcript.timestamps') }}
          </button>
          <button
              type="button"
              class="flex items-center gap-1.5 h-8 px-3 rounded-full text-sm text-base-content/55 hover:text-base-content hover:bg-base-200 transition-colors"
              @click="save"
          >
            <arrow-down-tray-icon class="w-4 h-4"/>
            {{ t('transcript.save') }}
          </button>
          <button
              type="button"
              class="flex items-center gap-1.5 h-8 px-3.5 rounded-full text-sm bg-base-content text-base-100 hover:opacity-90 transition-opacity"
              @click="copy"
          >
            <component :is="copied ? CheckIcon : DocumentDuplicateIcon" class="w-4 h-4"/>
            {{ copied ? t('transcript.copied') : t('transcript.copy') }}
          </button>
        </div>
      </div>
      <div
          class="max-h-72 overflow-y-auto rounded-xl bg-base-200/60 px-4 py-3 text-sm leading-relaxed whitespace-pre-wrap break-words select-text cursor-text"
          tabindex="0"
      >{{ text }}</div>
    </div>
  </section>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { save as saveDialog } from '@tauri-apps/plugin-dialog';
import { ArrowDownTrayIcon, CheckIcon, ClockIcon, DocumentDuplicateIcon } from '@heroicons/vue/24/outline';
import { buildTranscriptText, Transcript } from '../../helpers/transcript';
import { useToastStore } from '../../stores/toast';

const props = defineProps<{ url: string; title?: string }>();

const { t, locale } = useI18n();
const toastStore = useToastStore();

type Phase = 'finding' | 'none' | 'local' | 'ready' | 'error';
type CaptionsResult = { transcript: Transcript | null; modelReady: boolean; modelBytes: number };
type ProgressPayload = { requestId: string; stage: 'model' | 'audio' | 'transcribing'; percent: number | null };

const phase = ref<Phase>('finding');
const transcript = ref<Transcript>();
const error = ref('');
const modelReady = ref(false);
const modelBytes = ref(0);
const stage = ref<ProgressPayload['stage']>('audio');
const percent = ref<number | null>(null);
const showTimes = ref(false);
const copied = ref(false);
let requestId = '';
let unlisten: UnlistenFn | undefined;
let copiedTimer: ReturnType<typeof setTimeout> | undefined;

const text = computed(() => transcript.value ? buildTranscriptText(transcript.value.segments, showTimes.value) : '');
const modelSize = computed(() => `${Math.round(modelBytes.value / 1_000_000)} MB`);

const sourceLabel = computed(() => {
  switch (transcript.value?.source) {
    case 'captions': return t('transcript.sourceCaptions');
    case 'autoCaptions': return t('transcript.sourceAuto');
    default: return t('transcript.sourceLocal');
  }
});

const languageName = computed(() => {
  const code = transcript.value?.language;
  if (!code) return '';
  try {
    return new Intl.DisplayNames([locale.value], { type: 'language' }).of(code) ?? code;
  } catch {
    return code;
  }
});

const sourceLine = computed(() => [sourceLabel.value, languageName.value].filter(Boolean).join(' · '));

const stageLabel = computed(() => {
  const p = percent.value;
  switch (stage.value) {
    case 'model': return t('transcript.stageModel', { percent: Math.round(p ?? 0) });
    case 'audio': return t('transcript.stageAudio');
    default: return p ? t('transcript.stageTranscribing', { percent: Math.round(p) }) : t('transcript.stageStarting');
  }
});

function newRequest() {
  requestId = crypto.randomUUID();
  return requestId;
}

function isCancelled(e: unknown) {
  return String(e) === 'cancelled';
}

async function start() {
  const id = newRequest();
  phase.value = 'finding';
  error.value = '';
  try {
    const result = await invoke<CaptionsResult>('transcript_captions', {
      requestId: id,
      url: props.url,
      uiLanguage: locale.value,
    });
    if (id !== requestId) return;
    modelReady.value = result.modelReady;
    modelBytes.value = result.modelBytes;
    if (result.transcript) {
      transcript.value = result.transcript;
      phase.value = 'ready';
    } else {
      phase.value = 'none';
    }
  } catch (e) {
    if (id !== requestId || isCancelled(e)) return;
    error.value = String(e);
    phase.value = 'error';
  }
}

async function runLocal() {
  const id = newRequest();
  stage.value = modelReady.value ? 'audio' : 'model';
  percent.value = modelReady.value ? null : 0;
  phase.value = 'local';
  try {
    const result = await invoke<Transcript>('transcript_local', { requestId: id, url: props.url });
    if (id !== requestId) return;
    modelReady.value = true;
    if (result.segments.length === 0) {
      error.value = t('transcript.noSpeech');
      phase.value = 'error';
      return;
    }
    transcript.value = result;
    phase.value = 'ready';
  } catch (e) {
    if (id !== requestId) return;
    if (isCancelled(e)) {
      phase.value = 'none';
      return;
    }
    error.value = String(e);
    phase.value = 'error';
  }
}

function cancel() {
  void invoke('transcript_cancel', { requestId });
}

async function copy() {
  try {
    await writeText(text.value);
    copied.value = true;
    clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => copied.value = false, 1800);
  } catch (e) {
    console.error(e);
    toastStore.showToast(t('transcript.copyFailed'), { style: 'error' });
  }
}

function fileName() {
  const base = (props.title ?? 'Transcript').replace(/[\\/:*?"<>|\n\r]+/g, ' ').trim().slice(0, 100);
  return `${base || 'Transcript'}.txt`;
}

async function save() {
  try {
    const path = await saveDialog({
      defaultPath: fileName(),
      filters: [{ name: t('transcript.title'), extensions: ['txt'] }],
    });
    if (!path) return;
    await invoke('transcript_save', { path, text: text.value + '\n' });
    toastStore.showToast(t('transcript.saved'), { style: 'success' });
  } catch (e) {
    console.error(e);
    toastStore.showToast(t('transcript.saveFailed'), { style: 'error' });
  }
}

onMounted(async () => {
  unlisten = await listen<ProgressPayload>('transcript_progress', ({ payload }) => {
    if (payload.requestId !== requestId) return;
    stage.value = payload.stage;
    percent.value = payload.percent;
  });
  void start();
});

onBeforeUnmount(() => {
  unlisten?.();
  clearTimeout(copiedTimer);
  if (phase.value === 'finding' || phase.value === 'local') cancel();
});
</script>

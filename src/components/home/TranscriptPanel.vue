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
      <button type="button" class="btn btn-primary rounded-full px-6 h-10 min-h-0 border-0 mt-1" @click="runLocal()">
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
        <div class="flex items-center gap-2 min-w-0">
          <select
              v-if="languageOptions.length > 1"
              class="select select-sm rounded-full w-auto max-w-56"
              :aria-label="t('transcript.language')"
              :value="selectedOption"
              :disabled="switching"
              @change="changeLanguage"
          >
            <option v-for="option in languageOptions" :key="option.value" :value="option.value">{{ option.label }}</option>
          </select>
          <span v-if="switching" class="loading loading-spinner loading-xs text-base-content/55"></span>
          <p class="text-xs text-base-content/50" aria-live="polite">{{ translationStatus || sourceLine }}</p>
          <button v-if="translationStatus" type="button" class="text-xs text-base-content/55 hover:text-base-content px-2 h-7 rounded-full hover:bg-base-200" @click="cancelTranslation">
            {{ t('transcript.cancel') }}
          </button>
        </div>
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
          dir="auto"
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
import {
  buildTranscriptText,
  CaptionTrack,
  languageName,
  TrackId,
  trackId,
  Transcript,
} from '../../helpers/transcript';
import { LanguagePair, translationRoute, translationTargets, Translator, translatorCode } from '../../helpers/translate';
import { useToastStore } from '../../stores/toast';

const props = defineProps<{ url: string; title?: string }>();

const { t, locale } = useI18n();
const toastStore = useToastStore();

type Phase = 'finding' | 'none' | 'local' | 'ready' | 'error';
type CaptionsResult = {
  transcript: Transcript | null;
  tracks: CaptionTrack[];
  selected: TrackId | null;
  modelReady: boolean;
  modelBytes: number;
};
type ProgressPayload = { requestId: string; stage: 'model' | 'audio' | 'transcribing' | 'translator'; percent: number | null };

const phase = ref<Phase>('finding');
const transcript = ref<Transcript>();
const error = ref('');
const modelReady = ref(false);
const modelBytes = ref(0);
const stage = ref<ProgressPayload['stage']>('audio');
const percent = ref<number | null>(null);
const showTimes = ref(false);
const copied = ref(false);
const tracks = ref<CaptionTrack[]>([]);
const selectedTrack = ref('');
/** The transcript as found, while `transcript` shows a translation of it. */
const original = ref<Transcript>();
const translatedTo = ref('');
const pairs = ref<LanguagePair[]>([]);
const translationStatus = ref('');
const translator = new Translator();
const switching = ref(false);
let requestId = '';
let unlisten: UnlistenFn | undefined;
let copiedTimer: ReturnType<typeof setTimeout> | undefined;

const text = computed(() => transcript.value ? buildTranscriptText(transcript.value.segments, showTimes.value) : '');
const modelSize = computed(() => `${Math.round(modelBytes.value / 1_000_000)} MB`);

const isLocal = computed(() => transcript.value?.source === 'local');

const sourceLabel = computed(() => {
  switch (transcript.value?.source) {
    case 'captions': return t('transcript.sourceCaptions');
    case 'autoCaptions': return t('transcript.sourceAuto');
    default: return t('transcript.sourceLocal');
  }
});

// Sites with captions in several languages bring their own translations.
// Otherwise (one caption track, or transcribed here) this computer translates.
const usesTracks = computed(() => original.value?.source !== 'local' && tracks.value.length > 1);

const sourceCode = computed(() => translatorCode(original.value?.language ?? ''));

function byLabel(a: { label: string }, b: { label: string }) {
  return a.label.localeCompare(b.label, locale.value);
}

const languageOptions = computed(() => {
  if (!usesTracks.value) {
    const targets = translationTargets(pairs.value, sourceCode.value);
    if (targets.length === 0) return [];
    const language = languageName(sourceCode.value, locale.value);
    return [
      { value: '', label: t('transcript.trackOriginal', { language }) },
      ...targets.map(code => ({ value: code, label: languageName(code, locale.value) })).sort(byLabel),
    ];
  }
  return tracks.value.map((track) => {
    const name = languageName(track.key, locale.value);
    let label = name;
    if (track.translated) label = t('transcript.trackTranslated', { language: name });
    else if (track.auto) label = t('transcript.trackAuto', { language: name });
    return { value: trackId(track), label };
  });
});

const selectedOption = computed(() => usesTracks.value ? selectedTrack.value : translatedTo.value);

// The caption menu already says the language and whether it is auto-generated.
const sourceLine = computed(() => {
  if (translatedTo.value) return t('transcript.translatedHere');
  if (languageOptions.value.length > 1) return isLocal.value ? sourceLabel.value : '';
  const code = transcript.value?.language;
  return [sourceLabel.value, code ? languageName(code, locale.value) : ''].filter(Boolean).join(' · ');
});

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

function fetchCaptions(id: string, track?: TrackId) {
  return invoke<CaptionsResult>('transcript_captions', {
    requestId: id,
    url: props.url,
    uiLanguage: locale.value,
    track,
  });
}

async function start() {
  const id = newRequest();
  phase.value = 'finding';
  error.value = '';
  try {
    const result = await fetchCaptions(id);
    if (id !== requestId) return;
    modelReady.value = result.modelReady;
    modelBytes.value = result.modelBytes;
    tracks.value = result.tracks;
    selectedTrack.value = result.selected ? trackId(result.selected) : '';
    if (result.transcript) {
      show(result.transcript);
    } else {
      phase.value = 'none';
    }
  } catch (e) {
    if (id !== requestId || isCancelled(e)) return;
    error.value = String(e);
    phase.value = 'error';
  }
}

function show(found: Transcript) {
  original.value = found;
  transcript.value = found;
  translatedTo.value = '';
  phase.value = 'ready';
  if (!usesTracks.value) void loadPairs();
}

async function loadPairs() {
  if (pairs.value.length) return;
  try {
    pairs.value = await invoke<LanguagePair[]>('translation_languages');
  } catch (e) {
    // Offline with nothing downloaded yet: the transcript stays as it is.
    console.error(e);
  }
}

async function translateTo(code: string) {
  const source = original.value;
  if (!source) return;
  const id = newRequest();
  const previous = translatedTo.value;
  translatedTo.value = code;
  const route = translationRoute(pairs.value, sourceCode.value, code);
  if (!route) {
    transcript.value = source;
    translatedTo.value = '';
    return;
  }
  const language = languageName(code, locale.value);
  switching.value = true;
  translationStatus.value = t('transcript.stageTranslating', { percent: 0 });
  try {
    const segments = await translator.translate(
      id,
      route,
      source.segments,
      (value) => {
        if (id === requestId) translationStatus.value = t('transcript.stageTranslating', { percent: value });
      },
      () => id === requestId,
    );
    if (id !== requestId) return;
    transcript.value = { ...source, language: code, segments };
  } catch (e) {
    if (id !== requestId) return;
    translatedTo.value = previous;
    if (!isCancelled(e)) {
      console.error(e);
      translator.stop();
      toastStore.showToast(t('transcript.languageFailed') + ` (${language})`, { style: 'error' });
    }
  } finally {
    if (id === requestId) {
      switching.value = false;
      translationStatus.value = '';
    }
  }
}

function cancelTranslation() {
  cancel();
  translator.stop();
  // Whatever was on screen stays; the menu goes back to it.
  translatedTo.value = transcript.value === original.value ? '' : transcript.value?.language ?? '';
  requestId = '';
  switching.value = false;
  translationStatus.value = '';
}

async function switchTrack(track: CaptionTrack) {
  const id = newRequest();
  const previous = selectedTrack.value;
  selectedTrack.value = trackId(track);
  switching.value = true;
  try {
    const result = await fetchCaptions(id, { key: track.key, auto: track.auto });
    if (id !== requestId) return;
    if (!result.transcript) throw new Error('empty caption track');
    original.value = result.transcript;
    transcript.value = result.transcript;
  } catch (e) {
    if (id !== requestId) return;
    console.error(e);
    // Keep the transcript that was already there.
    selectedTrack.value = previous;
    toastStore.showToast(t('transcript.languageFailed'), { style: 'error' });
  } finally {
    if (id === requestId) switching.value = false;
  }
}

function changeLanguage(event: Event) {
  const value = (event.target as HTMLSelectElement).value;
  if (!usesTracks.value) {
    void translateTo(value);
    return;
  }
  const track = tracks.value.find(item => trackId(item) === value);
  if (track) void switchTrack(track);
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
    show(result);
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
    if (payload.stage === 'translator') {
      translationStatus.value = t('transcript.stageTranslator', { percent: Math.round(payload.percent ?? 0) });
    }
  });
  void start();
});

onBeforeUnmount(() => {
  unlisten?.();
  clearTimeout(copiedTimer);
  if (phase.value === 'finding' || phase.value === 'local' || switching.value) cancel();
  requestId = '';
  translator.stop();
});
</script>

<template>
  <div class="max-w-xl mx-auto px-6 pt-6 pb-12">
    <h1 class="text-2xl font-semibold tracking-[-0.03em] mb-6 px-1">{{ t('settings.title') }}</h1>

    <div class="rounded-box bg-base-100 border border-base-300 divide-y divide-base-300">
      <settings-row :label="t('settings.folder')" :hint="folderHint">
        <button type="button" :class="pill" @click="chooseFolder">{{ t('settings.change') }}</button>
      </settings-row>

      <settings-row :label="t('settings.theme')">
        <div class="inline-flex p-1 rounded-full bg-base-200" role="radiogroup" :aria-label="t('settings.theme')">
          <button
              v-for="option in themeOptions"
              :key="option.value"
              type="button"
              role="radio"
              class="h-7 px-3 rounded-full text-sm transition-colors"
              :class="theme === option.value ? 'bg-base-100 text-base-content shadow-[0_1px_2px_rgba(0,0,0,0.08)]' : 'text-base-content/55 hover:text-base-content'"
              :aria-checked="theme === option.value"
              @click="setTheme(option.value)"
          >
            {{ option.label }}
          </button>
        </div>
      </settings-row>

      <settings-row :label="t('settings.quality')">
        <label for="max-quality" class="sr-only">{{ t('settings.quality') }}</label>
        <select
            id="max-quality"
            class="select select-sm rounded-full w-32"
            :value="qualityStore.maxHeight ?? 'best'"
            @change="onQuality"
        >
          <option v-for="cap in qualityCaps" :key="cap ?? 'best'" :value="cap ?? 'best'">
            {{ cap === null ? t('settings.best') : `${cap}p` }}
          </option>
        </select>
      </settings-row>

      <settings-row v-if="isMac" :label="t('settings.applePlayback')">
        <input
            v-model="applePlayback"
            type="checkbox"
            class="toggle toggle-sm"
            :aria-label="t('settings.applePlayback')"
        />
      </settings-row>

      <settings-row :label="t('settings.signIn')" :hint="t('settings.signInHint')">
        <label for="sign-in-browser" class="sr-only">{{ t('settings.signIn') }}</label>
        <select id="sign-in-browser" v-model="signInBrowser" class="select select-sm rounded-full w-32">
          <option value="none">{{ t('settings.signInOff') }}</option>
          <option v-for="option in browserOptions" :key="option.value" :value="option.value">{{ option.label }}</option>
        </select>
      </settings-row>

      <settings-row :label="t('settings.language')">
        <label for="language" class="sr-only">{{ t('settings.language') }}</label>
        <select id="language" v-model="language" class="select select-sm rounded-full w-44">
          <option value="system">{{ t('settings.system') }}</option>
          <option v-for="option in languageOptions" :key="option.value" :value="option.value">{{ option.label }}</option>
        </select>
      </settings-row>
    </div>

    <router-link
        :to="{ name: 'about' }"
        class="mt-4 flex items-center justify-between rounded-box bg-base-100 border border-base-300 min-h-14 px-5 hover:bg-base-100/60 transition-colors"
    >
      <span class="text-[15px]">{{ t('about.title', { name: BRAND.name }) }}</span>
      <chevron-right-icon class="w-4 h-4 text-base-content/40"/>
    </router-link>
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import { ChevronRightIcon } from '@heroicons/vue/24/outline';
import SettingsRow from '../../components/settings/SettingsRow.vue';
import { useSettingsStore } from '../../stores/settings';
import { useToastStore } from '../../stores/toast';
import { qualityCaps, QualityCap, useQualityStore } from '../../stores/quality';
import { useTheme } from '../../composables/useTheme';
import { open } from '@tauri-apps/plugin-dialog';
import { availableLocales } from '../../i18n';
import { languageOptionsLookup } from '../../helpers/subtitles/languages';
import { LocaleOption, Theme } from '../../tauri/types/config';
import { BRAND } from '../../brand';

const { t } = useI18n();
const settingsStore = useSettingsStore();
const toastStore = useToastStore();
const qualityStore = useQualityStore();
const { theme, setTheme } = useTheme();

const pill = 'btn btn-sm h-8 min-h-0 px-4 rounded-full border-0 font-medium bg-base-content text-base-100 hover:bg-base-content/85';

const folderHint = computed(() => settingsStore.settings.output.downloadDir ?? t('settings.defaultFolder'));

const themeOptions = computed<{ value: Theme; label: string }[]>(() => [
  { value: 'system', label: t('settings.themes.system') },
  { value: 'light', label: t('settings.themes.light') },
  { value: 'dark', label: t('settings.themes.dark') },
]);

const languageOptions = computed(() => Object.keys(availableLocales)
  .map((code) => {
    const language = languageOptionsLookup.get(code);
    return { value: code, label: language?.nativeName || language?.englishName || code };
  })
  .sort((a, b) => a.label.localeCompare(b.label)));

const isMac = navigator.userAgent.includes('Mac');

const applePlayback = computed<boolean>({
  get: () => settingsStore.settings.output.applePlayback ?? true,
  set: value => void patch({ output: { applePlayback: value } }),
});

// Browsers yt-dlp can read a sign-in from (Safari only exists on Mac).
const browserOptions = [
  { value: 'chrome', label: 'Chrome' },
  ...(isMac ? [{ value: 'safari', label: 'Safari' }] : []),
  { value: 'firefox', label: 'Firefox' },
  { value: 'edge', label: 'Edge' },
  { value: 'brave', label: 'Brave' },
  { value: 'opera', label: 'Opera' },
  { value: 'vivaldi', label: 'Vivaldi' },
  { value: 'chromium', label: 'Chromium' },
];

const signInBrowser = computed<string>({
  get: () => settingsStore.settings.auth.cookieBrowser || 'none',
  set: value => void patch({ auth: { cookieBrowser: value } }),
});

const language = computed<LocaleOption>({
  get: () => settingsStore.settings.appearance.language,
  set: value => void patch({ appearance: { language: value } }),
});

async function patch(partial: Parameters<typeof settingsStore.patch>[0]) {
  try {
    await settingsStore.patch(partial);
  } catch (e) {
    console.error(e);
    toastStore.showToast(t('settings.saveError'), { style: 'error' });
  }
}

async function chooseFolder() {
  const path = await open({ directory: true, multiple: false });
  if (path) await patch({ output: { downloadDir: path } });
}

function onQuality(event: Event) {
  const raw = (event.target as HTMLSelectElement).value;
  qualityStore.setMaxHeight((raw === 'best' ? null : Number(raw)) as QualityCap);
}
</script>

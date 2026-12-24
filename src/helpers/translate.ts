// Translates a transcript on this computer with Firefox's translator (bergamot,
// WebAssembly) in a worker. The language files come from the Rust side.
import { invoke } from '@tauri-apps/api/core';
import { TranscriptSegment } from './transcript';

export type LanguagePair = { from: string; to: string };

/** The translator's code for a language, from a site's or the recognizer's. */
export function translatorCode(code: string): string {
  const lower = code.toLowerCase().replace(/-orig$/, '');
  if (/^zh-(hant|tw|hk|mo)/.test(lower)) return 'zh-Hant';
  const base = lower.split('-')[0];
  switch (base) {
    case 'zh': return 'zh-Hans';
    case 'no': return 'nb';
    case 'iw': return 'he';
    case 'in': return 'id';
    case 'fil': return 'tl';
    default: return base;
  }
}

/** The steps from one language to another: direct, or by way of English. */
export function translationRoute(pairs: LanguagePair[], from: string, to: string): LanguagePair[] | null {
  const has = (a: string, b: string) => pairs.some(p => p.from === a && p.to === b);
  if (from === to) return null;
  if (has(from, to)) return [{ from, to }];
  if (has(from, 'en') && has('en', to)) return [{ from, to: 'en' }, { from: 'en', to }];
  return null;
}

export function translationTargets(pairs: LanguagePair[], from: string): string[] {
  const codes = [...new Set(pairs.map(p => p.to))];
  return codes.filter(to => translationRoute(pairs, from, to));
}

const SENTENCE_END = /[.!?…。！？؟۔।]["'”’)\]]?$/;
const SENTENCE_CHARS = 350;

/**
 * Captions and speech recognition cut sentences into pieces, which translate
 * badly one by one. Joins them back; each keeps the time of its first piece.
 */
export function toSentences(segments: TranscriptSegment[]): TranscriptSegment[] {
  const out: TranscriptSegment[] = [];
  let open: TranscriptSegment | undefined;
  let lastStart = 0;
  for (const segment of segments) {
    if (open && segment.start - lastStart > 12) open = undefined;
    if (open) open.text = `${open.text} ${segment.text}`;
    else {
      open = { ...segment };
      out.push(open);
    }
    lastStart = segment.start;
    if (SENTENCE_END.test(open.text) || open.text.length >= SENTENCE_CHARS) open = undefined;
  }
  return out;
}

const BATCH = 8;

type Reply = { id: number; result?: unknown; error?: { message?: string } };

export class Translator {
  private worker?: Worker;
  private ready?: Promise<unknown>;
  private loaded = new Set<string>();
  private pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  private nextId = 0;

  private call(name: string, ...args: unknown[]): Promise<unknown> {
    const id = ++this.nextId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.worker!.postMessage({ id, name, args });
    });
  }

  private start() {
    if (this.ready) return this.ready;
    this.worker = new Worker('/translator/translator-worker.js');
    this.worker.onmessage = ({ data }: MessageEvent<Reply>) => {
      const waiting = this.pending.get(data.id);
      this.pending.delete(data.id);
      if (data.error) waiting?.reject(new Error(data.error.message));
      else waiting?.resolve(data.result);
    };
    this.worker.onerror = event => this.stop(new Error(event.message || 'translator failed'));
    this.ready = this.call('initialize', { cacheSize: 0 });
    return this.ready;
  }

  /** Downloads (once) and loads the model for one step of a route. */
  private async load(requestId: string, { from, to }: LanguagePair) {
    const kinds = await invoke<string[]>('translation_model', { requestId, from, to });
    await this.start();
    if (this.loaded.has(`${from}_${to}`)) return;
    const file = (kind: string) => invoke<ArrayBuffer>('translation_file', { from, to, kind });
    const vocabKinds = kinds.includes('vocab') ? ['vocab'] : ['srcvocab', 'trgvocab'];
    const [model, shortlist, ...vocabs] = await Promise.all(['model', 'lex', ...vocabKinds].map(file));
    await this.call('loadTranslationModel', { from, to }, { model, shortlist, vocabs });
    this.loaded.add(`${from}_${to}`);
  }

  async translate(
    requestId: string,
    route: LanguagePair[],
    segments: TranscriptSegment[],
    onProgress: (percent: number) => void,
    isCurrent: () => boolean,
  ): Promise<TranscriptSegment[]> {
    for (const step of route) await this.load(requestId, step);
    const sentences = toSentences(segments);
    const out: TranscriptSegment[] = [];
    for (let i = 0; i < sentences.length; i += BATCH) {
      if (!isCurrent()) throw new Error('cancelled');
      const batch = sentences.slice(i, i + BATCH);
      const texts = batch.map(s => ({ text: s.text, html: false }));
      const results = await this.call('translate', { models: route, texts }) as { target: { text: string } }[];
      batch.forEach((s, n) => out.push({ start: s.start, text: results[n].target.text }));
      onProgress(Math.round(out.length * 100 / sentences.length));
    }
    return out;
  }

  stop(reason = new Error('cancelled')) {
    this.worker?.terminate();
    this.worker = undefined;
    this.ready = undefined;
    this.loaded.clear();
    this.pending.forEach(p => p.reject(reason));
    this.pending.clear();
  }
}

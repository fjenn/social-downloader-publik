export type TranscriptSegment = { start: number; text: string };

export type Transcript = {
  source: 'captions' | 'autoCaptions' | 'local';
  language: string | null;
  segments: TranscriptSegment[];
};

export type CaptionTrack = { key: string; auto: boolean; translated: boolean };

export type TrackId = Pick<CaptionTrack, 'key' | 'auto'>;

export function trackId(track: TrackId): string {
  return `${track.auto ? 'auto' : 'manual'}:${track.key}`;
}

/** "English", "Portuguese (Brazil)"; the site's own key if it isn't a language code. */
export function languageName(code: string, locale: string): string {
  // yt-dlp marks the original as "en-orig"; YouTube names extra manual tracks "en-eEY6OEpapPo".
  const clean = code.replace(/-orig$/, '').replace(/-[A-Za-z0-9_-]{11}$/, '');
  try {
    return new Intl.DisplayNames([locale], { type: 'language' }).of(clean) ?? code;
  } catch {
    return code;
  }
}

export function formatTimestamp(seconds: number): string {
  const total = Math.max(0, Math.floor(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = String(total % 60).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${s}` : `${m}:${s}`;
}

const SENTENCE_END = /[.!?…。！？]["'”’)\]]?$/;
const PARAGRAPH_CHARS = 450;

/**
 * Plain text for reading and copying. Without timestamps, lines flow into
 * paragraphs that break at a sentence end once they are long enough (or after
 * a long pause); with timestamps, one "[m:ss] line" per caption.
 */
export function buildTranscriptText(segments: TranscriptSegment[], withTimes: boolean): string {
  if (withTimes) {
    return segments.map(seg => `[${formatTimestamp(seg.start)}] ${seg.text}`).join('\n');
  }
  const paragraphs: string[] = [];
  let current = '';
  let lastStart = 0;
  for (const seg of segments) {
    const longPause = current && seg.start - lastStart > 12;
    if (current && (longPause || (current.length >= PARAGRAPH_CHARS && SENTENCE_END.test(current)))) {
      paragraphs.push(current);
      current = '';
    }
    current = current ? `${current} ${seg.text}` : seg.text;
    lastStart = seg.start;
  }
  if (current) paragraphs.push(current);
  return paragraphs.join('\n\n');
}

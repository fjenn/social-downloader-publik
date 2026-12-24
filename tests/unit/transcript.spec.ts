import { describe, expect, it } from 'vitest';
import { toSentences, translationRoute, translationTargets, translatorCode } from '../../src/helpers/translate';
import { buildTranscriptText, formatTimestamp, languageName } from '../../src/helpers/transcript';

describe('formatTimestamp', () => {
  it('uses m:ss and h:mm:ss', () => {
    expect(formatTimestamp(5.9)).toBe('0:05');
    expect(formatTimestamp(125)).toBe('2:05');
    expect(formatTimestamp(3723)).toBe('1:02:03');
  });
});

describe('buildTranscriptText', () => {
  const segs = [
    { start: 0, text: 'Hello there.' },
    { start: 2, text: 'This is a test' },
    { start: 30, text: 'after a pause.' },
  ];

  it('lists lines with timestamps', () => {
    expect(buildTranscriptText(segs, true)).toBe('[0:00] Hello there.\n[0:02] This is a test\n[0:30] after a pause.');
  });

  it('flows lines into paragraphs, breaking on long pauses', () => {
    expect(buildTranscriptText(segs, false)).toBe('Hello there. This is a test\n\nafter a pause.');
  });

  it('breaks long paragraphs at sentence ends only', () => {
    const long = Array.from({ length: 40 }, (_, i) => ({ start: i, text: i % 10 === 9 ? 'end of sentence.' : 'word word word' }));
    const paragraphs = buildTranscriptText(long, false).split('\n\n');
    expect(paragraphs.length).toBeGreaterThan(1);
    for (const p of paragraphs.slice(0, -1)) expect(p.endsWith('.')).toBe(true);
  });
});

describe('languageName', () => {
  it('names site keys, including original and extra manual tracks', () => {
    expect(languageName('en-orig', 'en')).toBe('English');
    expect(languageName('en-eEY6OEpapPo', 'en')).toBe('English');
    expect(languageName('ar', 'de')).toBe('Arabisch');
  });
});

describe('translation', () => {
  const pairs = [{ from: 'en', to: 'de' }, { from: 'en', to: 'ar' }, { from: 'de', to: 'en' }];

  it('maps language codes to the translator\'s', () => {
    expect(translatorCode('en-orig')).toBe('en');
    expect(translatorCode('pt-BR')).toBe('pt');
    expect(translatorCode('zh')).toBe('zh-Hans');
    expect(translatorCode('zh-TW')).toBe('zh-Hant');
    expect(translatorCode('no')).toBe('nb');
  });

  it('goes by way of English when there is no direct model', () => {
    expect(translationRoute(pairs, 'de', 'ar')).toEqual([{ from: 'de', to: 'en' }, { from: 'en', to: 'ar' }]);
    expect(translationRoute(pairs, 'en', 'en')).toBeNull();
    expect(translationTargets(pairs, 'de').sort()).toEqual(['ar', 'en']);
    expect(translationTargets(pairs, 'sw')).toEqual([]);
  });

  it('joins caption pieces into sentences that keep their start time', () => {
    const pieces = [
      { start: 0, text: 'And so my fellow Americans' },
      { start: 3, text: 'ask not.' },
      { start: 5, text: 'Ask what you can do' },
      { start: 40, text: 'After a pause.' },
    ];
    expect(toSentences(pieces)).toEqual([
      { start: 0, text: 'And so my fellow Americans ask not.' },
      { start: 5, text: 'Ask what you can do' },
      { start: 40, text: 'After a pause.' },
    ]);
  });
});

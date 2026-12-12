import { describe, expect, it } from 'vitest';
import { buildTranscriptText, formatTimestamp } from '../../src/helpers/transcript';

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

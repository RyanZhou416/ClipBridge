import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  capacity,
  documentText,
  makePatch,
  maxLine,
  recordSpans,
  recordsAtCaret,
  recordsIntersecting,
  selectedText,
  selectionDirection,
  validLines
} from '../projection.js';

function verify(old, removeHead, append) {
  const text = old.join('\n');
  const offsets = [0];
  for (const line of old) offsets.push(offsets.at(-1) + line.length + 1);
  const edits = makePatch(old.length, { removeHead, append }, (n) => (old[n - 1]?.length ?? 0) + 1);
  let current = text;
  for (const { range: [a, b, c, d], text: added } of [...edits].reverse()) {
    current = current.slice(0, offsets[a - 1] + b - 1) + added + current.slice(offsets[c - 1] + d - 1);
  }
  assert.equal(current, [...old.slice(removeHead), ...append].join('\n'));
}

test('LF document text and half-open record spans exclude separators', () => {
  const lines = ['时间 😀', '级别', 'a\u0301', '分类🙂'];
  const text = documentText(lines);
  const spans = recordSpans(lines);
  assert.equal(text, lines.join('\n'));
  assert.equal(spans.length, lines.length);
  assert.equal(spans[0].start, 0);
  for (let i = 0; i < spans.length; i++) {
    assert.equal(text.slice(spans[i].start, spans[i].end), lines[i]);
    if (i + 1 < spans.length) {
      assert.equal(spans[i + 1].start, spans[i].end + 1);
      assert.equal(text[spans[i].end], '\n');
    }
  }
  assert.equal(spans.at(-1).end, text.length);

  const cross = selectedText(lines, spans[0].start, spans[2].end);
  assert.equal(cross, text.slice(0, spans[2].end));
  assert.ok(cross.includes('\n'));
  assert.equal(selectedText(lines, spans[1].start, spans[1].end), '级别');
  assert.equal(selectedText([], 0, 0), '');
});

test('record intersection is half-open and a separator-only selection has no target', () => {
  const lines = ['one', 'two', 'three'];
  const spans = recordSpans(lines);
  assert.deepEqual(recordsIntersecting(lines, spans[0].start, spans[0].end), [0]);
  assert.deepEqual(recordsIntersecting(lines, spans[0].end, spans[1].start), []);
  assert.deepEqual(recordsIntersecting(lines, spans[0].start, spans[1].start), [0]);
  assert.deepEqual(recordsIntersecting(lines, spans[1].start, spans[1].start + 1), [1]);
  assert.deepEqual(recordsIntersecting(lines, spans[0].end + 1, spans[2].start), [1]);
  assert.deepEqual(recordsIntersecting(lines, spans[0].start, spans[2].end), [0, 1, 2]);
});

test('empty selections use the caret record inclusively at both edges', () => {
  const lines = ['a', 'bb', 'ccc'];
  const spans = recordSpans(lines);
  assert.deepEqual(recordsAtCaret(lines, spans[0].start), [0]);
  assert.deepEqual(recordsAtCaret(lines, spans[0].end), [0]);
  assert.deepEqual(recordsAtCaret(lines, spans[1].start), [1]);
  assert.deepEqual(recordsAtCaret(lines, spans[1].end), [1]);
  assert.deepEqual(recordsAtCaret(lines, documentText(lines).length), [2]);
  assert.deepEqual(recordsAtCaret([], 0), []);
});

test('caret keeps selection direction after start/end normalization', () => {
  assert.equal(selectionDirection(2, 8, 8), 'forward');
  assert.equal(selectionDirection(2, 8, 2), 'backward');
  assert.equal(selectionDirection(4, 4, 4), 'none');
});

test('rolling UTF-16 ranges, empty transitions, and full trim', () => {
  for (const old of [[], ['时间 😀'], ['级别', 'a\u0301', '分类🙂']]) {
    for (let remove = 0; remove <= old.length; remove++) {
      for (const append of [[], ['来源'], ['来源', '消息😀']]) verify(old, remove, append);
    }
  }
  const full = Array.from({ length: capacity }, (_, i) => `ID:${i} 中文`);
  verify(full, 40, Array(40).fill('下一批'));
  verify(full, capacity, full);
});

test('rejects embedded line separators, controls, oversize, overflow, and stale edits', () => {
  for (const line of ['', 'a\rb', 'a\nb', '\u2028', '\0', 'x'.repeat(maxLine + 1)]) {
    assert.equal(validLines([line]), false);
  }
  assert.equal(validLines(['😀'.repeat(maxLine / 2)]), true);
  assert.equal(validLines(Array(capacity).fill('x')), true);
  assert.equal(validLines(Array(capacity + 1).fill('x')), false);
  assert.throws(() => makePatch(capacity, { removeHead: 0, append: ['extra'] }, () => 2), /capacity/);
  assert.throws(() => makePatch(1, { removeHead: 2, append: [] }, () => 2), /bad-patch/);
  assert.throws(() => selectedText(['a'], 1, 2), RangeError);
});

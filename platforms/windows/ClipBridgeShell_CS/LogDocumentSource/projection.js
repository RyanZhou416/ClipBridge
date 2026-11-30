// Pure projection logic shared by the page bundle and Node tests.
// The document is LF-only and has no trailing separator.  Every record span is
// half-open [start,end) in UTF-16 code units and excludes the separator.

export const capacity = 5000;
export const maxLine = 1024;

// A displayed record is one logical line.  Control characters are escaped by
// the host before they reach this layer; CR/LF and the Unicode line separators
// would silently break the one-record-per-line contract.
const forbidden = /[\u0000-\u001f\u007f-\u009f\u2028\u2029]/;

export function validLines(lines) {
  return Array.isArray(lines) && lines.length <= capacity && lines.every((line) =>
    typeof line === 'string' && line.length > 0 && line.length <= maxLine && !forbidden.test(line));
}

export function documentText(lines) {
  return lines.join('\n');
}

export function recordSpans(lines) {
  const spans = [];
  let offset = 0;
  for (const line of lines) {
    spans.push({ start: offset, end: offset + line.length });
    offset += line.length + 1; // the LF separator is not part of any record
  }
  return spans;
}

export function selectedText(lines, start, end) {
  const text = documentText(lines);
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end < start || end > text.length) {
    throw new RangeError('bad-selection');
  }
  return text.slice(start, end);
}

export function recordsIntersecting(lines, start, end) {
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end < start) {
    throw new RangeError('bad-selection');
  }
  if (start === end) return [];
  return recordSpans(lines)
    .map((span, index) => ({ span, index }))
    .filter(({ span }) => span.start < end && span.end > start)
    .map(({ index }) => index);
}

// Empty selections use the caret record.  The end offset is inclusive here so
// a caret at the end of a record still addresses that record; a caret at the
// start of the next record addresses the next one.
export function recordsAtCaret(lines, caret) {
  if (!Number.isSafeInteger(caret) || caret < 0) throw new RangeError('bad-caret');
  return recordSpans(lines)
    .map((span, index) => ({ span, index }))
    .filter(({ span }) => span.start <= caret && caret <= span.end)
    .map(({ index }) => index);
}

export function selectionDirection(start, end, caret) {
  if (start === end) return 'none';
  if (caret === start) return 'backward';
  if (caret === end) return 'forward';
  return 'unknown';
}

export function makePatch(count, message, getMaxColumn) {
  const { removeHead, append } = message;
  if (!Number.isInteger(removeHead) || removeHead < 0 || removeHead > count || !validLines(append)) {
    throw new Error('bad-patch');
  }
  const kept = count - removeHead;
  if (kept + append.length > capacity) throw new Error('capacity');
  const last = Math.max(1, count);
  const pastLast = getMaxColumn(last);
  if (removeHead === count) {
    return count || append.length ? [{ range: [1, 1, last, pastLast], text: append.join('\n') }] : [];
  }
  const edits = [];
  if (removeHead) edits.push({ range: [1, 1, removeHead + 1, 1], text: '' });
  if (append.length) edits.push({ range: [last, pastLast, last, pastLast], text: '\n' + append.join('\n') });
  return edits;
}

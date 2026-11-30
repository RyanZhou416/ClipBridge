import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { makePatch } from '../projection.js';
import * as protocol from '../protocol.js';

// Exercise the actual WebView message entry point with the real protocol parser.
// Only the browser/Monaco drawing APIs are faked; no window or clipboard is used.
async function makeEditorBridge() {
  const messages = [];
  let handleMessage;
  let text = '';
  let eol = '\r\n'; // Windows Monaco model default before the page asserts LF.
  let selection;
  let selectionChanges = 0;
  let height = 400;
  let scrollTop = 0;
  let onScroll;
  let onLayout;
  let onSelection;
  const input = new Map();
  const windowInput = new Map();
  const html = { dataset: {} };
  const frames = [];
  const scrollHeight = () => Math.max(height, text.split('\n').length * 20);
  function setScroll(top, dimensions = false) {
    const next = Math.max(0, Math.min(top, scrollHeight() - height));
    const changed = next !== scrollTop;
    scrollTop = next;
    onScroll?.({ scrollTop, scrollHeight: scrollHeight(), scrollTopChanged: changed, scrollHeightChanged: dimensions });
  }
  const lineCount = () => text.split('\n').length;
  // Monaco offsets count the model's text EOL, so a CRLF model shifts every
  // position after the first line by one UTF-16 unit relative to LF records.
  const lfOffsetAt = ({ lineNumber, column }) => text.split('\n').slice(0, lineNumber - 1)
    .reduce((total, line) => total + line.length + 1, column - 1);
  const model = {
    // Windows Monaco defaults models to CRLF.  setValue redetects the EOL from
    // the new value and falls back to that platform default when the value has
    // no separator, so empty and single-row replacements reset the model to
    // CRLF until the page reasserts LF.
    setEOL(sequence) { eol = sequence === 0 ? '\n' : '\r\n'; },
    setValue(value) { text = value; eol = value.includes('\n') ? '\n' : '\r\n'; },
    getEOL: () => eol,
    getValueLength: () => text.length + (eol.length - 1) * (lineCount() - 1),
    getLineCount: lineCount,
    getLineMaxColumn: line => text.split('\n')[line - 1].length + 1,
    getOffsetAt: position => text.split('\n').slice(0, position.lineNumber - 1)
      .reduce((total, line) => total + line.length + eol.length, position.column - 1),
    applyEdits(edits) {
      for (const { range, text: value } of edits.reverse()) {
        const [sl, sc, el, ec] = range;
        text = text.slice(0, lfOffsetAt({ lineNumber: sl, column: sc })) + value +
          text.slice(lfOffsetAt({ lineNumber: el, column: ec }));
      }
    }
  };
  const root = { addEventListener: (name, fn) => input.set(name, fn), setAttribute() {},
    get clientHeight() { return height; } };
  const menu = { ...root, querySelectorAll: () => [], hidden: true };
  const editor = {
    onDidChangeCursorSelection(fn) { onSelection = fn; }, onDidChangeCursorPosition() {},
    onDidScrollChange(fn) { onScroll = fn; }, onDidLayoutChange(fn) { onLayout = fn; },
    updateOptions() {}, setScrollTop: top => setScroll(top), getScrollTop: () => scrollTop, getScrollHeight: scrollHeight,
    getScrollWidth: () => 100, getLayoutInfo: () => ({ height, contentWidth: 200, horizontalScrollbarHeight: 12 }),
    getTopForLineNumber: line => (line - 1) * 20,
    getScrolledVisiblePosition: ({ lineNumber }) => ({ top: (lineNumber - 1) * 20 - scrollTop, height: 20 }),
    getVisibleRanges: () => [{ startLineNumber: 1 + Math.floor(scrollTop / 20),
      endLineNumber: Math.min(model.getLineCount(), Math.ceil((scrollTop + height) / 20)) }],
    setSelection(value) { selection = value; selectionChanges++; }, getSelection: () => selection,
    getSelections: () => selection ? [selection] : []
  };
  const monaco = {
    Range: class extends Array { constructor(...args) { super(...args); } },
    Selection: class {
      constructor(lineNumber, column) { this.position = { lineNumber, column }; }
      getPosition() { return this.position; }
      getStartPosition() { return this.position; }
      getEndPosition() { return this.position; }
    },
    editor: { createModel: () => model, create: () => editor, setTheme() {},
      EndOfLineSequence: { LF: 0 }, ScrollType: { Immediate: 1 } }
  };
  const bridge = {
    addEventListener(type, fn) { assert.equal(type, 'message'); handleMessage = fn; },
    postMessage(message) { messages.push(structuredClone(message)); }
  };
  const source = await readFile(new URL('../editor.js', import.meta.url), 'utf8');
  runInNewContext(source.replace(/^import\s[\s\S]*?;\r?\n/gm, ''), {
    ...protocol, makePatch, monaco, performance, setTimeout, clearTimeout,
    requestAnimationFrame(fn) { frames.push(fn); },
    window: { chrome: { webview: bridge }, addEventListener: (name, fn) => windowInput.set(name, fn) }, self: {},
    location: { href: 'https://clipbridge-log.invalid/index.html' },
    document: { querySelector: name => name === '#logs' ? root : menu,
      addEventListener() {}, documentElement: html }
  });
  return { messages, getText: () => text, getEOL: () => eol, getLanguage: () => html.lang,
    getSelectionChanges: () => selectionChanges, receive: data => handleMessage({data}),
    select(lineNumber, column) {
      selection = new monaco.Selection(lineNumber, column);
      selectionChanges++;
      onSelection?.();
    },
    scrollTop: () => scrollTop,
    wheel(deltaY, top) { input.get('wheel')({ deltaY }); setScroll(top); },
    startDrag: () => input.get('pointerdown')({ button: 0 }),
    endDrag: () => windowInput.get('pointerup')(),
    resize(value) { height = value; setScroll(scrollTop); onLayout?.(); },
    settle() { for (let i = 0; i < 4; i++) frames.splice(0).forEach(frame => frame()); } };
}

test('real editor message handlers apply validated init, patch, replace and view payloads', async () => {
  const { messages, receive, getText, getLanguage, getSelectionChanges } = await makeEditorBridge();
  const session = 'bridge-test-01';
  assert.deepEqual(messages.shift(), { type: 'ready', protocol: 1 });
  receive({ type: 'init', protocol: 1, session, version: 1, lines: ['时间 😀', '级别'],
    locale: 'zh-CN', theme: 'light', follow: false });
  assert.equal(getText(), '时间 😀\n级别');
  assert.equal(messages[0].type, 'applied');
  assert.equal(getLanguage(), 'zh-CN');
  const beforeView = getSelectionChanges();
  receive({ type: 'view', session, version: 1, clearSelection: true, locale: 'en-US' });
  assert.equal(getLanguage(), 'en-US');
  assert.equal(getSelectionChanges(), beforeView + 1);
  receive({ type: 'patch', session, baseVersion: 1, version: 2, removeHead: 1, append: ['new'],
    live: false, follow: false });
  assert.equal(getText(), '级别\nnew');
  receive({ type: 'replace', session, baseVersion: 2, version: 3, lines: ['替换', 'line'],
    live: false, follow: false, locale: 'zh-CN' });
  assert.equal(getText(), '替换\nline');
  const applied = messages.filter(message => message.type === 'applied');
  assert.deepEqual(applied.map(({version, lineCount, chars}) => [version, lineCount, chars]), [[1, 2, 8], [2, 2, 6], [3, 2, 7]]);
  assert.equal(messages.filter(message => message.type === 'rejected').length, 0);
});

async function makeFollowingEditor() {
  const bridge = await makeEditorBridge();
  const session = 'scroll-test-01';
  bridge.receive({ type: 'init', protocol: 1, session, version: 1,
    lines: Array.from({ length: 50 }, (_, i) => 'row ' + i), locale: 'en-US', theme: 'light', follow: true });
  bridge.settle();
  return { ...bridge, patch: (version, line) => bridge.receive({ type: 'patch', session,
    baseVersion: version - 1, version, removeHead: 0, append: [line], follow: true, live: true }) };
}

test('when the viewport grows or shrinks, layout changes do not turn off following', async () => {
  const bridge = await makeFollowingEditor();
  assert.equal(bridge.scrollTop(), 600);
  bridge.resize(500); // scrollTop is clamped upwards, without any user scroll
  bridge.settle();
  bridge.resize(300);
  bridge.settle();
  assert.equal(bridge.scrollTop(), 700);
  bridge.patch(2, 'new tail');
  bridge.settle();
  assert.ok(bridge.messages.some(m => m.type === 'visible' && m.version === 2 && m.visible));
});

test('scrolling away holds live commits, and scrolling to the bottom resumes them', async () => {
  const bridge = await makeFollowingEditor();
  bridge.wheel(-120, 360);
  bridge.settle();
  bridge.patch(2, 'queued tail');
  assert.ok(bridge.messages.some(m => m.type === 'rejected' && m.reason === 'not-following'));
  bridge.resize(450);
  bridge.settle();
  assert.equal(bridge.scrollTop(), 360, 'do not steal the viewport while browsing');
  bridge.wheel(120, 550);
  bridge.patch(2, 'queued tail');
  bridge.settle();
  assert.ok(bridge.messages.findLast(m => m.type === 'interaction').following);
  assert.ok(bridge.messages.some(m => m.type === 'visible' && m.version === 2 && m.visible));
});

test('dragging still holds live updates and a non-scrolling refresh does not disable follow', async () => {
  const bridge = await makeFollowingEditor();
  bridge.startDrag();
  bridge.patch(2, 'held tail');
  assert.equal(bridge.messages.findLast(m => m.type === 'rejected').reason, 'held');
  bridge.endDrag();
  bridge.receive({ type: 'replace', session: 'scroll-test-01', baseVersion: 1, version: 2,
    lines: Array.from({ length: 50 }, () => 'refreshed'), live: false, follow: false });
  bridge.patch(3, 'new tail');
  bridge.settle();
  assert.ok(bridge.messages.some(m => m.type === 'visible' && m.version === 3 && m.visible));
});

test('Windows Monaco EOL reset after an empty or single-row init keeps LF counts and offsets', async () => {
  for (const initial of [[], ['solo']]) {
    const bridge = await makeEditorBridge();
    const session = 'eol-init-01';
    bridge.receive({ type: 'init', protocol: 1, session, version: 1, lines: initial,
      locale: 'en-US', theme: 'light', follow: false });
    assert.equal(bridge.getEOL(), '\n');
    const init = bridge.messages.find((message) => message.type === 'applied');
    assert.deepEqual(Object.keys(init).sort(),
      ['chars', 'commitMs', 'lineCount', 'session', 'type', 'version']);
    assert.deepEqual([init.version, init.lineCount, init.chars],
      [1, initial.length, initial.join('\n').length]);

    bridge.receive({ type: 'patch', session, baseVersion: 1, version: 2, removeHead: 0,
      append: ['two', 'three'], live: false, follow: false });
    const lines = [...initial, 'two', 'three'];
    assert.equal(bridge.getText(), lines.join('\n'));
    assert.equal(bridge.getEOL(), '\n');
    const patch = bridge.messages.findLast((message) => message.type === 'applied');
    assert.deepEqual([patch.version, patch.lineCount, patch.chars],
      [2, lines.length, lines.join('\n').length]);

    const lastStart = lines.slice(0, lines.length - 1).join('\n').length + 1;
    bridge.select(lines.length, 2);
    const interaction = bridge.messages.findLast((message) => message.type === 'interaction');
    assert.deepEqual([interaction.start, interaction.end, interaction.caret, interaction.held],
      [lastStart + 1, lastStart + 1, lastStart + 1, false]);
    assert.deepEqual(Object.keys(interaction).sort(),
      ['anchorLine', 'anchorOffset', 'caret', 'end', 'following', 'held', 'session', 'start', 'type', 'version']);
  }
});

test('Windows Monaco EOL reset after an empty or single-row replace keeps LF counts and offsets', async () => {
  const bridge = await makeEditorBridge();
  const session = 'eol-replace-01';
  bridge.receive({ type: 'init', protocol: 1, session, version: 1, lines: ['a', 'b'],
    locale: 'en-US', theme: 'light', follow: false });
  assert.equal(bridge.messages.find((message) => message.type === 'applied').chars, 3);

  bridge.receive({ type: 'replace', session, baseVersion: 1, version: 2, lines: [],
    live: false, follow: false });
  assert.equal(bridge.getText(), '');
  assert.equal(bridge.getEOL(), '\n');
  let applied = bridge.messages.findLast((message) => message.type === 'applied');
  assert.deepEqual([applied.version, applied.lineCount, applied.chars], [2, 0, 0]);

  bridge.receive({ type: 'patch', session, baseVersion: 2, version: 3, removeHead: 0,
    append: ['x', 'y'], live: false, follow: false });
  assert.equal(bridge.getText(), 'x\ny');
  assert.equal(bridge.getEOL(), '\n');
  applied = bridge.messages.findLast((message) => message.type === 'applied');
  assert.deepEqual([applied.version, applied.lineCount, applied.chars], [3, 2, 3]);
  bridge.select(2, 1);
  let interaction = bridge.messages.findLast((message) => message.type === 'interaction');
  assert.deepEqual([interaction.start, interaction.end, interaction.caret], [2, 2, 2]);

  bridge.receive({ type: 'replace', session, baseVersion: 3, version: 4, lines: ['solo'],
    live: false, follow: false });
  assert.equal(bridge.getText(), 'solo');
  assert.equal(bridge.getEOL(), '\n');
  bridge.receive({ type: 'patch', session, baseVersion: 4, version: 5, removeHead: 0,
    append: ['tail', 'end'], live: false, follow: false });
  assert.equal(bridge.getText(), 'solo\ntail\nend');
  assert.equal(bridge.getEOL(), '\n');
  applied = bridge.messages.findLast((message) => message.type === 'applied');
  assert.deepEqual([applied.version, applied.lineCount, applied.chars], [5, 3, 13]);
  bridge.select(3, 2);
  interaction = bridge.messages.findLast((message) => message.type === 'interaction');
  assert.deepEqual([interaction.start, interaction.end, interaction.caret], [11, 11, 11]);
});

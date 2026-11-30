import * as monaco from 'monaco-editor/editor/editor.api.js';
import { makePatch } from './projection.js';
import {
  ANCHOR_MAX,
  ANCHOR_MIN,
  PROTOCOL_VERSION,
  REASONS,
  interactionMessage,
  intentMessage,
  menuFor,
  parseInit,
  parsePatch,
  parseReplace,
  parseView
} from './protocol.js';

const HOST_URL = 'https://clipbridge-log.invalid/index.html';
const INTERACTION_SCROLL_MS = 100;
const bridge = window.chrome?.webview;
if (!bridge || location.href !== HOST_URL) throw new Error('unexpected-host');

self.MonacoEnvironment = {
  getWorker: () => new Worker(new URL('./worker.js', location.href), { type: 'module' })
};

const root = document.querySelector('#logs');
const menu = document.querySelector('#log-menu');
const model = monaco.editor.createModel('', 'plaintext');
model.setEOL(monaco.editor.EndOfLineSequence.LF);

// Monaco picks the platform default EOL whenever setValue receives text without
// a line separator, so an empty or single-row projection silently switches a
// Windows model to CRLF.  Record spans, offsets and character counts assume LF;
// reassert LF after every full replacement so later patches cannot drift.
function setDocument(lines) {
  model.setValue(lines.join('\n'));
  model.setEOL(monaco.editor.EndOfLineSequence.LF);
}

const editor = monaco.editor.create(root, {
  model,
  readOnly: true,
  domReadOnly: true,
  accessibilitySupport: 'auto',
  ariaLabel: 'Logs',
  automaticLayout: true,
  fontSize: 13,
  lineHeight: 20,
  fontFamily: 'Consolas, monospace',
  wordWrap: 'off',
  lineNumbers: 'off',
  glyphMargin: false,
  folding: false,
  minimap: { enabled: false },
  scrollBeyondLastLine: false,
  smoothScrolling: false,
  overviewRulerLanes: 0,
  renderLineHighlight: 'none',
  contextmenu: false,
  selectionHighlight: false,
  occurrencesHighlight: 'off',
  multiCursorModifier: 'alt',
  matchBrackets: 'never',
  bracketPairColorization: { enabled: false },
  guides: { indentation: false, bracketPairs: false },
  stickyScroll: { enabled: false },
  colorDecorators: false,
  links: false,
  hover: { enabled: false },
  dragAndDrop: false,
  dropIntoEditor: { enabled: false },
  emptySelectionClipboard: false,
  selectionClipboard: false,
  copyWithSyntaxHighlighting: false,
  roundedSelection: false,
  renderValidationDecorations: 'off',
  padding: { top: 0, bottom: 0 },
  scrollbar: { verticalScrollbarSize: 12, horizontalScrollbarSize: 12 }
});

let session = null;
let version = 0;
let lineCount = 0;
let applying = false;
let dragging = false;
let following = true;
let userScrollUntil = 0;
let tailLayoutQueued = false;
let pointerOffset = null;
let menuKeyboard = false;
let locale = 'en-US';
let theme = 'light';
let markerEpoch = 0;
let lastInteractionKey = '';
let lastSentInteraction = null;
let interactionTimer = 0;
let lastCopyAt = 0;
let programmaticDepth = 0;
let programmaticScroll = false;
let lastScrollTop = 0;
let normalizingSelection = false;

const menuButtons = () => Array.from(menu.querySelectorAll('button'));

function emit(type, data = {}) {
  bridge.postMessage({ type, session, version, ...data });
}

function reject(targetVersion, reason, sessionOverride = session) {
  const message = {
    type: 'rejected',
    version: Number.isSafeInteger(targetVersion) ? targetVersion : -1,
    reason
  };
  if (typeof sessionOverride === 'string') message.session = sessionOverride;
  bridge.postMessage(message);
}

function offsets() {
  const value = editor.getSelection();
  if (!value) return { start: 0, end: 0, caret: 0 };
  const caret = value.getPosition();
  return {
    start: model.getOffsetAt(value.getStartPosition()),
    end: model.getOffsetAt(value.getEndPosition()),
    caret: model.getOffsetAt(caret)
  };
}

function hasHold(value = offsets()) {
  return dragging || value.start !== value.end;
}

// First line that has any pixels in the viewport.  A negative offset means its
// top is above the viewport (the first line is only partially visible).
function visibleAnchor() {
  if (!lineCount) return { anchorLine: 0, anchorOffset: 0 };
  const range = editor.getVisibleRanges()[0];
  const line = range ? Math.min(Math.max(1, range.startLineNumber), lineCount) : 1;
  const offset = editor.getTopForLineNumber(line) - editor.getScrollTop();
  return {
    anchorLine: line,
    anchorOffset: Math.round(Math.max(ANCHOR_MIN, Math.min(ANCHOR_MAX, offset)) * 10) / 10
  };
}

function lineGeometry(targetLine = lineCount) {
  if (!targetLine) return { visible: false, reason: 'empty' };
  const ranges = editor.getVisibleRanges();
  const modelContains = ranges.some((range) => range.startLineNumber <= targetLine && range.endLineNumber >= targetLine);
  const rect = editor.getScrolledVisiblePosition({ lineNumber: targetLine, column: 1 });
  const layout = editor.getLayoutInfo();
  // LayoutInfo reports the configured horizontal scrollbar thickness even when
  // the document is narrower than the viewport and that bar is hidden.
  const scrollWidth = editor.getScrollWidth();
  const horizontalOverflow = scrollWidth > layout.contentWidth + 1;
  const clipHeight = Math.min(root.clientHeight, layout.height) - (horizontalOverflow ? layout.horizontalScrollbarHeight : 0);
  const fullHeight = !!rect && rect.height > 0 && rect.top >= -1 && rect.top + rect.height <= clipHeight + 1;
  const visible = modelContains && fullHeight;
  return {
    visible,
    reason: visible ? '' : 'out-of-viewport',
    clipHeight,
    top: rect?.top ?? null,
    bottom: rect ? rect.top + rect.height : null,
    lastRange: ranges.at(-1)?.endLineNumber ?? 0,
    scrollWidth,
    viewportWidth: layout.contentWidth,
    horizontalOverflow
  };
}

function reportVisible(targetVersion, targetLine = lineCount) {
  const epoch = markerEpoch;
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (!session || targetVersion !== version || epoch !== markerEpoch) return;
    emit('visible', {
      lastLine: lineCount,
      targetLine,
      ...lineGeometry(targetLine),
      scrollTop: editor.getScrollTop(),
      scrollHeight: editor.getScrollHeight()
    });
  }));
}

function applyLocale(next) {
  locale = next;
  const labels = menuFor(next);
  document.documentElement.lang = next;
  document.title = labels.title;
  root.setAttribute('aria-label', labels.editor);
  editor.updateOptions({ ariaLabel: labels.editor });
  menu.setAttribute('aria-label', labels.menu);
  for (const button of menuButtons()) {
    const label = labels[button.dataset.action];
    if (label) button.textContent = label;
  }
}

function applyTheme(next) {
  theme = next;
  document.documentElement.dataset.theme = next;
  monaco.editor.setTheme(next === 'dark' ? 'vs-dark' : 'vs');
}

function beginProgrammaticScroll() {
  programmaticDepth++;
  programmaticScroll = true;
}

function endProgrammaticScroll() {
  programmaticDepth = Math.max(0, programmaticDepth - 1);
  if (programmaticDepth) return;
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (programmaticDepth) return;
    programmaticScroll = false;
    lastScrollTop = editor.getScrollTop();
  }));
}

function scrollTo(top) {
  beginProgrammaticScroll();
  try {
    editor.setScrollTop(Math.max(0, top), monaco.editor.ScrollType.Immediate);
  } finally {
    lastScrollTop = editor.getScrollTop();
    endProgrammaticScroll();
  }
}

function scrollToEnd() {
  if (!lineCount) return;
  const layout = editor.getLayoutInfo();
  scrollTo(editor.getScrollHeight() - layout.height + layout.horizontalScrollbarHeight);
}

function scrollToAnchor(anchor) {
  if (!anchor) return;
  scrollTo(editor.getTopForLineNumber(anchor.line) - anchor.offset);
}

function noteUserScroll() {
  userScrollUntil = performance.now() + 300;
  if (!programmaticDepth) programmaticScroll = false;
}

function keepTailAfterLayout() {
  if (!session || !lineCount || !following || applying || hasHold() || tailLayoutQueued) return;
  tailLayoutQueued = true;
  requestAnimationFrame(() => {
    tailLayoutQueued = false;
    if (following && !hasHold() && !lineGeometry().visible) scrollToEnd();
  });
}

function buildInteraction() {
  const value = offsets();
  const anchor = visibleAnchor();
  return interactionMessage({
    ...value,
    held: hasHold(value),
    following,
    ...anchor
  }, lineCount, model.getValueLength());
}

function sendInteraction(state) {
  if (!state) return;
  lastSentInteraction = state;
  lastInteractionKey = JSON.stringify(state);
  emit('interaction', state);
}

function interactionIsImportant(state) {
  const last = lastSentInteraction;
  if (!last) return true;
  return state.start !== last.start || state.end !== last.end || state.caret !== last.caret ||
    state.held !== last.held || state.following !== last.following;
}

function flushInteraction() {
  interactionTimer = 0;
  if (!session || applying) return;
  const state = buildInteraction();
  if (!state || JSON.stringify(state) === lastInteractionKey) return;
  sendInteraction(state);
}

function queueInteraction(immediate = false) {
  if (!session || applying) return;
  const state = buildInteraction();
  if (!state) return;
  if (JSON.stringify(state) === lastInteractionKey) return;
  if (immediate || interactionIsImportant(state)) {
    if (interactionTimer) {
      clearTimeout(interactionTimer);
      interactionTimer = 0;
    }
    sendInteraction(state);
    return;
  }
  // Scroll-only changes are coalesced; selection/held/following changes are
  // always immediate so the host can freeze publishing before it races us.
  if (!interactionTimer) interactionTimer = setTimeout(flushInteraction, INTERACTION_SCROLL_MS);
}

function updateMenuItems() {
  const value = offsets();
  const empty = value.start === value.end;
  const none = lineCount === 0;
  for (const button of menuButtons()) {
    button.disabled = none || (button.dataset.action === 'copySelection' && empty);
  }
}

function positionMenu(clientX, clientY, keyboard) {
  let left = clientX;
  let top = clientY;
  if (keyboard) {
    const selection = editor.getSelection();
    const position = selection?.getPosition();
    const rect = position ? editor.getScrolledVisiblePosition(position) : null;
    const rootRect = root.getBoundingClientRect();
    left = rootRect.left + (rect ? rect.left : 8);
    top = rootRect.top + (rect ? rect.top + rect.height : 8);
  }
  const maxLeft = Math.max(0, window.innerWidth - menu.offsetWidth - 4);
  const maxTop = Math.max(0, window.innerHeight - menu.offsetHeight - 4);
  menu.style.left = Math.max(0, Math.min(left, maxLeft)) + 'px';
  menu.style.top = Math.max(0, Math.min(top, maxTop)) + 'px';
}

function openMenu(clientX, clientY, keyboard) {
  if (!lineCount) return;
  menuKeyboard = keyboard;
  updateMenuItems();
  menu.hidden = false;
  positionMenu(clientX, clientY, keyboard);
  if (keyboard) {
    const first = menuButtons().find((button) => !button.disabled);
    first?.focus({ preventScroll: true });
  }
}

function closeMenu(restoreFocus = false) {
  const restore = restoreFocus && menuKeyboard;
  menu.hidden = true;
  menuKeyboard = false;
  pointerOffset = null;
  if (restore) editor.focus();
}

function sendIntent(action) {
  if (!session || applying) return;
  const value = offsets();
  if (!lineCount || (action === 'copySelection' && value.start === value.end)) return;
  const message = intentMessage(action, value, action === 'copySelection' ? null : pointerOffset, model.getValueLength());
  if (message) emit('intent', message);
}

function copyIntent() {
  const value = offsets();
  if (value.start === value.end) return;
  const now = performance.now();
  if (now - lastCopyAt < 100) return;
  lastCopyAt = now;
  sendIntent('copySelection');
}

function clearSelection() {
  const selection = editor.getSelection();
  const position = selection?.getPosition() ?? { lineNumber: 1, column: 1 };
  dragging = false;
  editor.setSelection(new monaco.Selection(position.lineNumber, position.column, position.lineNumber, position.column));
  queueInteraction(true);
}

editor.onDidChangeCursorSelection(() => {
  if (applying || normalizingSelection) return;
  const selections = editor.getSelections();
  // production limits the document to one readable contiguous selection.
  if (selections && selections.length > 1) {
    normalizingSelection = true;
    try {
      editor.setSelections([selections[0]]);
    } finally {
      normalizingSelection = false;
    }
  }
  if (!menu.hidden) closeMenu(false);
  queueInteraction(true);
});

editor.onDidChangeCursorPosition(() => {
  if (!applying) queueInteraction(true);
});

editor.onDidScrollChange((event) => {
  if (!session) return;
  if (event.scrollTopChanged) {
    const delta = event.scrollTop - lastScrollTop;
    lastScrollTop = event.scrollTop;
    const userScroll = !applying && !programmaticScroll && !event.scrollHeightChanged &&
      (dragging || performance.now() < userScrollUntil);
    if (userScroll && delta !== 0) {
      const atTail = event.scrollTop + editor.getLayoutInfo().height >= event.scrollHeight - 1;
      if (delta < 0 && !atTail) following = false;
      else if (delta > 0 && atTail) following = true;
    }
    queueInteraction(false);
  }
  if (event.scrollHeightChanged && !applying) keepTailAfterLayout();
});
editor.onDidLayoutChange(keepTailAfterLayout);

root.addEventListener('pointerdown', (event) => {
  closeMenu(false);
  if (event.button !== 0) return;
  dragging = true;
  queueInteraction(true);
}, true);

function finishDrag() {
  if (!dragging) return;
  dragging = false;
  noteUserScroll(); // Touch inertia can continue briefly after pointerup.
  queueInteraction(true);
}

window.addEventListener('pointerup', finishDrag, true);
window.addEventListener('pointercancel', finishDrag, true);
window.addEventListener('blur', finishDrag);
root.addEventListener('lostpointercapture', finishDrag);

root.addEventListener('wheel', (event) => {
  if (event.deltaY !== 0 && !event.shiftKey && !event.ctrlKey) noteUserScroll();
}, { capture: true, passive: true });

root.addEventListener('contextmenu', (event) => {
  event.preventDefault();
  event.stopImmediatePropagation();
  if (!session || !lineCount) return;
  // Keyboard context menus (Menu/Shift+F10) report (0,0); the explicit keydown
  // path may already have opened the menu, in which case leave it in place.
  if (event.clientX === 0 && event.clientY === 0) {
    if (menu.hidden) {
      pointerOffset = null;
      openMenu(0, 0, true);
    }
    return;
  }
  const target = editor.getTargetAtClientPoint(event.clientX, event.clientY);
  const targetOffset = target?.type === monaco.editor.MouseTargetType.CONTENT_TEXT && target.position
    ? model.getOffsetAt(target.position)
    : null;
  const value = offsets();
  if (targetOffset === null && value.start === value.end) {
    closeMenu(false);
    return;
  }
  pointerOffset = value.start === value.end ? targetOffset : null;
  openMenu(event.clientX, event.clientY, false);
}, true);

menu.addEventListener('contextmenu', (event) => event.preventDefault(), true);

menu.addEventListener('click', (event) => {
  const button = event.target.closest?.('button');
  if (!button || button.disabled) return;
  const action = button.dataset.action;
  const keyboard = menuKeyboard;
  sendIntent(action);
  closeMenu(keyboard);
});

menu.addEventListener('keydown', (event) => {
  const buttons = menuButtons().filter((button) => !button.disabled);
  const index = buttons.indexOf(document.activeElement);
  if (event.key === 'Escape') {
    event.preventDefault();
    event.stopPropagation();
    closeMenu(true);
    return;
  }
  if (event.key === 'ArrowDown') {
    event.preventDefault();
    buttons[(index + 1 + buttons.length) % buttons.length]?.focus();
  } else if (event.key === 'ArrowUp') {
    event.preventDefault();
    buttons[(index - 1 + buttons.length) % buttons.length]?.focus();
  } else if (event.key === 'Home') {
    event.preventDefault();
    buttons[0]?.focus();
  } else if (event.key === 'End') {
    event.preventDefault();
    buttons.at(-1)?.focus();
  } else if (event.key === 'Tab') {
    closeMenu(false);
  }
});

document.addEventListener('pointerdown', (event) => {
  if (!menu.hidden && !menu.contains(event.target)) closeMenu(false);
}, true);

document.addEventListener('keydown', (event) => {
  const ctrl = event.ctrlKey || event.metaKey;
  if (ctrl && !event.altKey && !event.shiftKey && (event.key === 'c' || event.key === 'C')) {
    event.preventDefault();
    event.stopImmediatePropagation();
    copyIntent();
    return;
  }
  if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
    event.preventDefault();
    event.stopImmediatePropagation();
    if (!lineCount) return;
    if (!menu.hidden) closeMenu(false);
    pointerOffset = null;
    openMenu(0, 0, true);
    return;
  }
  if (event.key === 'Escape') {
    if (!menu.hidden) {
      event.preventDefault();
      event.stopImmediatePropagation();
      closeMenu(true);
      return;
    }
    const value = offsets();
    if (value.start !== value.end) {
      event.preventDefault();
      event.stopImmediatePropagation();
      clearSelection();
    }
    return;
  }
  if (menu.hidden && ['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End'].includes(event.key)) {
    noteUserScroll();
  }
}, true);

document.addEventListener('copy', (event) => {
  event.preventDefault();
  event.stopImmediatePropagation();
  copyIntent();
}, true);
document.addEventListener('cut', (event) => {
  event.preventDefault();
  event.stopImmediatePropagation();
}, true);
document.addEventListener('paste', (event) => {
  event.preventDefault();
  event.stopImmediatePropagation();
}, true);
document.addEventListener('dragover', (event) => event.preventDefault(), true);
document.addEventListener('drop', (event) => {
  event.preventDefault();
  event.stopImmediatePropagation();
}, true);
document.addEventListener('dragstart', (event) => event.preventDefault(), true);
document.addEventListener('contextmenu', (event) => {
  if (!root.contains(event.target) && !menu.contains(event.target)) event.preventDefault();
}, true);
document.addEventListener('click', (event) => {
  const anchor = event.target.closest?.('a[href]');
  if (!anchor) return;
  event.preventDefault();
  event.stopImmediatePropagation();
}, true);
window.addEventListener('auxclick', (event) => event.preventDefault(), true);

function initialize(message) {
  if (session !== null) {
    reject(message?.version, REASONS.alreadyInitialized, typeof message?.session === 'string' ? message.session : null);
    return;
  }
  const result = parseInit(message);
  const requestedSession = typeof message?.session === 'string' ? message.session : null;
  if (!result.ok) {
    reject(message?.version, result.reason, requestedSession);
    return;
  }
  const parsed = result.value;
  const started = performance.now();
  applying = true;
  try {
    markerEpoch++;
    setDocument(parsed.lines);
    editor.setSelection(new monaco.Selection(1, 1, 1, 1));
    lineCount = parsed.lines.length;
    session = parsed.session;
    version = parsed.version;
    following = parsed.follow;
    userScrollUntil = 0;
    lastInteractionKey = '';
    lastSentInteraction = null;
    applyLocale(parsed.locale);
    applyTheme(parsed.theme);
    lastScrollTop = editor.getScrollTop();
    emit('applied', { commitMs: performance.now() - started, lineCount, chars: model.getValueLength() });
    if (following) scrollToEnd();
    reportVisible(version);
  } catch {
    reject(message.version, 'init-apply-failed', requestedSession);
    return;
  } finally {
    applying = false;
  }
  queueInteraction(true);
}

function update(message) {
  if (session === null) {
    reject(message?.version, REASONS.notInitialized, typeof message?.session === 'string' ? message.session : null);
    return;
  }
  if (message.session !== session) return;
  const replace = message.type === 'replace';
  const result = replace ? parseReplace(message, version) : parsePatch(message, version, lineCount);
  if (!result.ok) {
    reject(message.version, result.reason);
    return;
  }
  const parsed = result.value;
  const current = offsets();
  if (parsed.live && (dragging || current.start !== current.end)) {
    reject(message.version, REASONS.held);
    return;
  }
  if (parsed.live && !following) {
    reject(message.version, REASONS.notFollowing);
    return;
  }
  const started = performance.now();
  applying = true;
  if (!menu.hidden) closeMenu(false);
  try {
    if (replace) {
      markerEpoch++;
      setDocument(parsed.lines);
      // An explicit replacement never maps the old character selection onto
      // new text; clear it before reporting the new generation.
      editor.setSelection(new monaco.Selection(1, 1, 1, 1));
      lineCount = parsed.lines.length;
      version = parsed.version;
      if (!parsed.live) {
        // An explicit reload can skip scrolling because the host is paused or a
        // selection was held. That does not change the user's follow intent.
        if (parsed.follow) following = true;
        userScrollUntil = 0;
      }
      if (parsed.locale !== undefined) applyLocale(parsed.locale);
      if (parsed.theme !== undefined) applyTheme(parsed.theme);
      emit('applied', { commitMs: performance.now() - started, lineCount, chars: model.getValueLength() });
      if (parsed.anchor) scrollToAnchor(parsed.anchor);
      else if (parsed.follow) scrollToEnd();
    } else {
      const edits = makePatch(lineCount, { removeHead: parsed.removeHead, append: parsed.append },
        (line) => model.getLineMaxColumn(line));
      if (edits.length) {
        model.applyEdits(edits.map((edit) => ({ range: new monaco.Range(...edit.range), text: edit.text })));
      }
      const expected = lineCount - parsed.removeHead + parsed.append.length;
      if (model.getLineCount() !== Math.max(1, expected)) throw new Error('line-count');
      lineCount = expected;
      version = parsed.version;
      if (parsed.locale !== undefined) applyLocale(parsed.locale);
      if (parsed.theme !== undefined) applyTheme(parsed.theme);
      emit('applied', { commitMs: performance.now() - started, lineCount, chars: model.getValueLength() });
      if (parsed.follow) scrollToEnd();
    }
    reportVisible(version, replace && parsed.anchor ? parsed.anchor.line : lineCount);
  } catch (error) {
    reject(message.version, String(error?.message ?? 'bad-message').slice(0, 100));
  } finally {
    applying = false;
    queueInteraction(false);
  }
}

function view(message) {
  if (session === null) {
    reject(message?.version, REASONS.notInitialized, typeof message?.session === 'string' ? message.session : null);
    return;
  }
  if (message.session !== session) return;
  const result = parseView(message, version, lineCount);
  if (!result.ok) {
    reject(message.version, result.reason);
    return;
  }
  const parsed = result.value;
  if ((parsed.clearSelection || parsed.follow !== undefined || parsed.anchor) && !menu.hidden) {
    closeMenu(false);
  }
  applying = true;
  try {
    if (parsed.clearSelection) {
      // Explicit return-to-latest / browse-history commands clear the browser
      // selection before follow is resumed, so the host never sees a stale
      // selection mapped onto a newer published generation.
      const selection = editor.getSelection();
      const position = selection?.getPosition() ?? { lineNumber: 1, column: 1 };
      dragging = false;
      editor.setSelection(new monaco.Selection(position.lineNumber, position.column, position.lineNumber, position.column));
      userScrollUntil = 0;
    }
    if (parsed.locale !== undefined) applyLocale(parsed.locale);
    if (parsed.theme !== undefined) applyTheme(parsed.theme);
    if (parsed.follow !== undefined) {
      following = parsed.follow;
      userScrollUntil = 0;
      if (following) scrollToEnd();
    }
    if (parsed.anchor) scrollToAnchor(parsed.anchor);
    if (parsed.follow === true || parsed.anchor) {
      reportVisible(version, parsed.anchor ? parsed.anchor.line : lineCount);
    }
  } finally {
    applying = false;
    queueInteraction(true);
  }
}

bridge.addEventListener('message', (event) => {
  const message = event.data;
  if (!message || typeof message !== 'object' || Array.isArray(message)) return;
  if (message.type === 'init') {
    initialize(message);
    return;
  }
  if (session === null) {
    if (message.type === 'patch' || message.type === 'replace' || message.type === 'view') {
      reject(message.version, REASONS.notInitialized, typeof message.session === 'string' ? message.session : null);
    }
    return;
  }
  if (message.session !== session) return;
  if (message.type === 'patch' || message.type === 'replace') update(message);
  else if (message.type === 'view') view(message);
});

bridge.postMessage({ type: 'ready', protocol: PROTOCOL_VERSION });

// Protocol v1 parsing and page->host message builders.
// This module is deliberately free of DOM and Monaco imports so the Node tests
// exercise exactly the rules bundled into editor.js.

import { capacity, validLines } from './projection.js';

export const PROTOCOL_VERSION = 1;
export const ACTIONS = Object.freeze(['copySelection', 'copyRecords', 'copyMessages', 'inspect', 'deleteSelected']);
export const LOCALES = Object.freeze(['en-US', 'zh-CN']);
export const THEMES = Object.freeze(['light', 'dark']);
export const SESSION_PATTERN = /^[A-Za-z0-9_-]{8,64}$/;
export const ANCHOR_MIN = -512;
export const ANCHOR_MAX = 8192;

export const REASONS = Object.freeze({
  held: 'held',
  notFollowing: 'not-following',
  version: 'version',
  badLines: 'bad-lines',
  capacity: 'capacity',
  badPatch: 'bad-patch',
  badAnchor: 'bad-anchor',
  badLocale: 'bad-locale',
  badTheme: 'bad-theme',
  badSession: 'bad-session',
  badMessage: 'bad-message',
  notInitialized: 'not-initialized',
  alreadyInitialized: 'already-initialized',
  staleView: 'stale-view'
});

export const MENU = Object.freeze({
  'en-US': Object.freeze({
    title: 'Logs',
    editor: 'Logs',
    menu: 'Log actions',
    copySelection: 'Copy selection',
    copyRecords: 'Copy full records',
    copyMessages: 'Copy messages only',
    inspect: 'View details',
    deleteSelected: 'Delete records'
  }),
  'zh-CN': Object.freeze({
    title: '日志',
    editor: '日志',
    menu: '日志操作',
    copySelection: '复制选中文字',
    copyRecords: '复制完整记录',
    copyMessages: '仅复制消息',
    inspect: '查看详情',
    deleteSelected: '删除记录'
  })
});

const fail = (reason) => ({ ok: false, reason });
const pass = (value) => ({ ok: true, value });

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isSession(value) {
  return typeof value === 'string' && SESSION_PATTERN.test(value);
}

function isVersion(value) {
  return Number.isSafeInteger(value) && value > 0;
}

function isOptionalLocale(value) {
  return value === undefined || LOCALES.includes(value);
}

function isOptionalTheme(value) {
  return value === undefined || THEMES.includes(value);
}

function validAnchorOffset(value) {
  return typeof value === 'number' && Number.isFinite(value) && value >= ANCHOR_MIN && value <= ANCHOR_MAX;
}

function parseLines(value) {
  return validLines(value) ? value.slice() : null;
}

export function parseInit(input) {
  if (!isObject(input) || input.type !== 'init') return fail(REASONS.badMessage);
  if (input.protocol !== PROTOCOL_VERSION) return fail(REASONS.badMessage);
  if (!isSession(input.session)) return fail(REASONS.badSession);
  if (input.version !== 1) return fail(REASONS.version);
  const lines = parseLines(input.lines);
  if (lines === null) return fail(REASONS.badLines);
  if (!LOCALES.includes(input.locale)) return fail(REASONS.badLocale);
  if (!THEMES.includes(input.theme)) return fail(REASONS.badTheme);
  if (typeof input.follow !== 'boolean') return fail(REASONS.badMessage);
  return pass({
    session: input.session,
    version: 1,
    lines,
    locale: input.locale,
    theme: input.theme,
    follow: input.follow
  });
}

export function parsePatch(input, currentVersion, lineCount) {
  if (!isObject(input) || input.type !== 'patch') return fail(REASONS.badMessage);
  if (!isSession(input.session)) return fail(REASONS.badSession);
  if (input.baseVersion !== currentVersion || !Number.isSafeInteger(input.version) || input.version !== currentVersion + 1) {
    return fail(REASONS.version);
  }
  if (!Number.isInteger(input.removeHead) || input.removeHead < 0 || input.removeHead > lineCount) {
    return fail(REASONS.badPatch);
  }
  const append = parseLines(input.append);
  if (append === null) return fail(REASONS.badLines);
  if (lineCount > capacity || lineCount - input.removeHead + append.length > capacity) return fail(REASONS.capacity);
  if (typeof input.follow !== 'boolean') return fail(REASONS.badMessage);
  if (input.live !== undefined && typeof input.live !== 'boolean') return fail(REASONS.badMessage);
  if (!isOptionalLocale(input.locale)) return fail(REASONS.badLocale);
  if (!isOptionalTheme(input.theme)) return fail(REASONS.badTheme);
  return pass({
    session: input.session,
    baseVersion: currentVersion,
    version: input.version,
    removeHead: input.removeHead,
    append,
    follow: input.follow,
    live: input.live !== false,
    locale: input.locale,
    theme: input.theme
  });
}

export function parseReplace(input, currentVersion) {
  if (!isObject(input) || input.type !== 'replace') return fail(REASONS.badMessage);
  if (!isSession(input.session)) return fail(REASONS.badSession);
  if (input.baseVersion !== currentVersion || !Number.isSafeInteger(input.version) || input.version !== currentVersion + 1) {
    return fail(REASONS.version);
  }
  const lines = parseLines(input.lines);
  if (lines === null) return fail(REASONS.badLines);
  if (typeof input.follow !== 'boolean') return fail(REASONS.badMessage);
  if (input.live !== undefined && typeof input.live !== 'boolean') return fail(REASONS.badMessage);
  const live = input.live !== false;
  const hasAnchor = input.anchorLine !== undefined || input.anchorOffset !== undefined;
  let anchor = null;
  if (hasAnchor) {
    // Anchored replacement is an explicit, non-follow operation.  A live
    // replacement while holding/following is covered by the ordinary freeze
    // rules and has no reading anchor.
    if (live || input.follow) return fail(REASONS.badAnchor);
    if (!Number.isInteger(input.anchorLine) || input.anchorLine < 1 || input.anchorLine > lines.length) {
      return fail(REASONS.badAnchor);
    }
    const offset = input.anchorOffset === undefined ? 0 : input.anchorOffset;
    if (!validAnchorOffset(offset)) return fail(REASONS.badAnchor);
    anchor = { line: input.anchorLine, offset };
  }
  if (!isOptionalLocale(input.locale)) return fail(REASONS.badLocale);
  if (!isOptionalTheme(input.theme)) return fail(REASONS.badTheme);
  return pass({
    session: input.session,
    baseVersion: currentVersion,
    version: input.version,
    lines,
    follow: input.follow,
    live,
    anchor,
    locale: input.locale,
    theme: input.theme
  });
}

export function parseView(input, currentVersion, lineCount) {
  if (!isObject(input) || input.type !== 'view') return fail(REASONS.badMessage);
  if (!isSession(input.session)) return fail(REASONS.badSession);
  if (!isVersion(input.version) || input.version !== currentVersion) return fail(REASONS.staleView);
  if (input.follow !== undefined && typeof input.follow !== 'boolean') return fail(REASONS.badMessage);
  if (input.clearSelection !== undefined && typeof input.clearSelection !== 'boolean') return fail(REASONS.badMessage);
  if (!isOptionalLocale(input.locale)) return fail(REASONS.badLocale);
  if (!isOptionalTheme(input.theme)) return fail(REASONS.badTheme);
  const hasAnchor = input.anchorLine !== undefined || input.anchorOffset !== undefined;
  let anchor = null;
  if (hasAnchor) {
    if (!Number.isInteger(input.anchorLine) || lineCount === 0 || input.anchorLine < 1 || input.anchorLine > lineCount) {
      return fail(REASONS.badAnchor);
    }
    const offset = input.anchorOffset === undefined ? 0 : input.anchorOffset;
    if (!validAnchorOffset(offset)) return fail(REASONS.badAnchor);
    anchor = { line: input.anchorLine, offset };
  }
  if (input.follow === undefined && input.clearSelection === undefined && anchor === null &&
    input.locale === undefined && input.theme === undefined) {
    return fail(REASONS.badMessage);
  }
  return pass({
    version: input.version,
    follow: input.follow,
    clearSelection: input.clearSelection === true,
    anchor,
    locale: input.locale,
    theme: input.theme
  });
}

export function interactionMessage(input, lineCount, chars) {
  if (!isObject(input)) return null;
  const { start, end, caret, held, following, anchorLine, anchorOffset } = input;
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || !Number.isSafeInteger(caret) ||
    start < 0 || end < start || end > chars || caret < 0 || caret > chars) return null;
  if (typeof held !== 'boolean' || typeof following !== 'boolean') return null;
  if (!Number.isSafeInteger(anchorLine) || anchorLine < 0 || anchorLine > lineCount) return null;
  if (lineCount === 0 ? anchorLine !== 0 : anchorLine === 0) return null;
  if (!validAnchorOffset(anchorOffset)) return null;
  return { start, end, caret, held, following, anchorLine, anchorOffset };
}

export function intentMessage(action, offsets, pointerOffset, chars) {
  if (!ACTIONS.includes(action) || !isObject(offsets)) return null;
  const { start, end, caret } = offsets;
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || !Number.isSafeInteger(caret) ||
    start < 0 || end < start || end > chars || caret < 0 || caret > chars) return null;
  const message = { action, start, end, caret };
  // A pointer target is meaningful only when there is no character selection;
  // with a selection the selection itself decides the record target.
  if (start === end && Number.isSafeInteger(pointerOffset) && pointerOffset >= 0 && pointerOffset <= chars) {
    message.pointerOffset = pointerOffset;
  }
  return message;
}

export function menuFor(locale) {
  return MENU[LOCALES.includes(locale) ? locale : 'en-US'];
}

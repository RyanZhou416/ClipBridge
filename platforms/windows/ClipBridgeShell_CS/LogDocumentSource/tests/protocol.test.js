import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  ACTIONS,
  MENU,
  REASONS,
  interactionMessage,
  intentMessage,
  parseInit,
  parsePatch,
  parseReplace,
  parseView
} from '../protocol.js';

const session = 'session-12345678';
const locales = ['en-US', 'zh-CN'];

function init(overrides = {}) {
  return {
    type: 'init',
    protocol: 1,
    session,
    version: 1,
    lines: ['时间 😀', '消息'],
    locale: 'zh-CN',
    theme: 'dark',
    follow: true,
    ...overrides
  };
}

test('init accepts the exact v1 shape and rejects every contract violation', () => {
  const parsed = parseInit(init());
  assert.equal(parsed.ok, true);
  assert.deepEqual(parsed.value.lines, ['时间 😀', '消息']);
  assert.equal(parsed.value.follow, true);
  assert.equal(parseInit(init({ protocol: 2 })).reason, REASONS.badMessage);
  assert.equal(parseInit(init({ session: 'short' })).reason, REASONS.badSession);
  assert.equal(parseInit(init({ version: 2 })).reason, REASONS.version);
  assert.equal(parseInit(init({ lines: ['a\nb'] })).reason, REASONS.badLines);
  assert.equal(parseInit(init({ locale: 'fr-FR' })).reason, REASONS.badLocale);
  assert.equal(parseInit(init({ theme: 'blue' })).reason, REASONS.badTheme);
  const noFollow = init();
  delete noFollow.follow;
  assert.equal(parseInit(noFollow).reason, REASONS.badMessage);
  assert.equal(parseInit(null).reason, REASONS.badMessage);
});

test('patch is sequential, bounded, and keeps the declared live flag', () => {
  const parsed = parsePatch({
    type: 'patch', session, baseVersion: 1, version: 2, removeHead: 0, append: ['a', 'b'], follow: true
  }, 1, 0);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.value.live, true);
  assert.deepEqual(parsed.value.append, ['a', 'b']);

  assert.equal(parsePatch({
    type: 'patch', session, baseVersion: 1, version: 2, removeHead: 0, append: ['a'], follow: true
  }, 2, 0).reason, REASONS.version);
  assert.equal(parsePatch({
    type: 'patch', session, baseVersion: 1, version: 2, removeHead: 1, append: [], follow: true
  }, 1, 0).reason, REASONS.badPatch);
  assert.equal(parsePatch({
    type: 'patch', session, baseVersion: 1, version: 2, removeHead: 0, append: [''], follow: true
  }, 1, 0).reason, REASONS.badLines);
  assert.equal(parsePatch({
    type: 'patch', session, baseVersion: 1, version: 2, removeHead: 0, append: ['x'], follow: true
  }, 1, 5000).reason, REASONS.capacity);
  assert.equal(parsePatch({
    type: 'patch', session, baseVersion: 1, version: 2, removeHead: 0, append: [], follow: true, live: false
  }, 1, 0).value.live, false);
});

test('replace is sequential and carries an optional negative anchor', () => {
  const lines = ['第一行', '第二行', '第三行'];
  const message = {
    type: 'replace', session, baseVersion: 2, version: 3, lines, follow: false, live: false,
    anchorLine: 2, anchorOffset: -7.5, locale: 'zh-CN', theme: 'light'
  };
  const parsed = parseReplace(message, 2);
  assert.equal(parsed.ok, true);
  assert.deepEqual(parsed.value.anchor, { line: 2, offset: -7.5 });
  assert.equal(parsed.value.live, false);
  assert.equal(parseReplace({ ...message, anchorOffset: undefined }, 2).value.anchor.offset, 0);
  assert.equal(parseReplace({ ...message, anchorLine: 0 }, 2).reason, REASONS.badAnchor);
  assert.equal(parseReplace({ ...message, anchorLine: 4 }, 2).reason, REASONS.badAnchor);
  assert.equal(parseReplace({ ...message, anchorOffset: -513 }, 2).reason, REASONS.badAnchor);
  assert.equal(parseReplace({ ...message, live: true }, 2).reason, REASONS.badAnchor);
  assert.equal(parseReplace({ ...message, follow: true }, 2).reason, REASONS.badAnchor);
  assert.equal(parseReplace({ ...message, lines: ['ok', 'bad\nline'] }, 2).reason, REASONS.badLines);
});

test('view is bound to the already published version and only changes display state', () => {
  const parsed = parseView({
    type: 'view', session, version: 3, follow: false, anchorLine: 2, anchorOffset: 40,
    locale: 'en-US', theme: 'dark', clearSelection: true
  }, 3, 4);
  assert.equal(parsed.ok, true);
  assert.deepEqual(parsed.value.anchor, { line: 2, offset: 40 });
  assert.equal(parsed.value.follow, false);
  assert.equal(parsed.value.clearSelection, true);
  assert.equal(parseView({ type: 'view', session, version: 3, clearSelection: true }, 3, 4).ok, true);
  assert.equal(parseView({ type: 'view', session, version: 3, clearSelection: 1 }, 3, 4).reason, REASONS.badMessage);
  assert.equal(parseView({ type: 'view', session, version: 2, follow: true }, 3, 4).reason, REASONS.staleView);
  assert.equal(parseView({ type: 'view', session, version: 3, anchorLine: 5 }, 3, 4).reason, REASONS.badAnchor);
  assert.equal(parseView({ type: 'view', session, version: 3, anchorOffset: 4 }, 3, 4).reason, REASONS.badAnchor);
  assert.equal(parseView({ type: 'view', session, version: 3 }, 3, 4).reason, REASONS.badMessage);
  assert.equal(parseView({
    type: 'view', session, version: 3, anchorLine: 1
  }, 3, 0).reason, REASONS.badAnchor);
});

test('interaction keeps normalized offsets, caret direction and the visible anchor', () => {
  const message = interactionMessage({
    start: 2, end: 8, caret: 2, held: true, following: false, anchorLine: 3, anchorOffset: -4.5
  }, 4, 20);
  assert.deepEqual(message, {
    start: 2, end: 8, caret: 2, held: true, following: false, anchorLine: 3, anchorOffset: -4.5
  });
  assert.equal(interactionMessage({
    start: 2, end: 8, caret: 2, held: true, following: false, anchorLine: 0, anchorOffset: 0
  }, 4, 20), null);
  assert.equal(interactionMessage({
    start: 2, end: 8, caret: 2, held: true, following: false, anchorLine: 3, anchorOffset: -513
  }, 4, 20), null);
  assert.equal(interactionMessage({
    start: 0, end: 0, caret: 0, held: false, following: true, anchorLine: 0, anchorOffset: 0
  }, 0, 0).anchorLine, 0);
});

test('intent carries no text or record id and only a valid empty-selection pointer', () => {
  const selection = { start: 1, end: 4, caret: 4 };
  assert.deepEqual(intentMessage('copyRecords', selection, 2, 10), {
    action: 'copyRecords', start: 1, end: 4, caret: 4
  });
  assert.deepEqual(intentMessage('inspect', { start: 3, end: 3, caret: 3 }, 2, 10), {
    action: 'inspect', start: 3, end: 3, caret: 3, pointerOffset: 2
  });
  assert.equal('pointerOffset' in intentMessage('deleteSelected', { start: 3, end: 3, caret: 3 }, null, 10), false);
  assert.equal(intentMessage('unknown', selection, null, 10), null);
  assert.equal(intentMessage('copySelection', { start: 1, end: 4, caret: 4 }, null, 3), null);
});

test('copy/menu actions and both localized labels are complete', () => {
  assert.deepEqual(ACTIONS, ['copySelection', 'copyRecords', 'copyMessages', 'inspect', 'deleteSelected']);
  for (const locale of locales) {
    assert.ok(MENU[locale]);
    for (const action of ACTIONS) assert.equal(typeof MENU[locale][action], 'string');
    assert.ok(MENU[locale].title.length > 0);
    assert.ok(MENU[locale].menu.length > 0);
  }
  assert.notEqual(MENU['en-US'].copySelection, MENU['zh-CN'].copySelection);
  assert.match(MENU['zh-CN'].copySelection, /[\u4e00-\u9fff]/);
});

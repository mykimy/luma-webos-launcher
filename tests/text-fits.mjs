// Translations that outgrow a fixed box are silently cut with an ellipsis, so
// nothing fails and the loss only shows on a TV in one language. This replays
// the renderer's wrap rule (src/renderer.rs `fn text`) against the real font
// metrics for the boxes where the copy is tightest.
//
// Needs `pnpm assets`: the metrics are generated, not committed.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const read = async (p) => JSON.parse(await fs.readFile(path.join(root, p), 'utf8'));
const messages = await read('assets/messages.json');
const catalog = await read('.build/assets/font-catalog-metrics.json');
const fallback = await read('.build/assets/font-metrics.json');
const languages = ['en', 'de', 'es', 'zh', 'pt', 'fr'];

// typography.rs: HeadingFont::default() is Archivo, TextFont::default() is Inter.
const HEADING = { id: 'archivo', scale: 1.0606 };
const TEXT = { id: 'inter', scale: 1.0 };

// view.rs `fn text()` remaps a requested size onto a semantic role.
const ROLES = [
  [80, { size: 108, weight: 800, leading: 1.05, tracking: -0.025 }],
  [42, { size: 52, weight: 700, leading: 1.18, tracking: -0.02 }],
  [33, { size: 38, weight: 700, leading: 1.22, tracking: -0.015 }],
  [30, { size: 31, weight: 500, leading: 1.45, tracking: 0 }],
  [27, { size: 29, weight: 500, leading: 1.4, tracking: 0 }],
];
function role(size, weight) {
  if (size < 27)
    return {
      size: Math.max(size, 18),
      weight: weight >= 600 ? 600 : 500,
      leading: 1.4,
      tracking: 0.005,
      display: false,
    };
  const hit = ROLES.find(([floor]) => size >= floor);
  assert.ok(hit, `no type role for ${size}`);
  return { ...hit[1], display: false };
}
const style = (size, weight, tracking, leading, display = false) => ({
  size,
  weight,
  tracking,
  leading,
  display,
});

const bucket = (w) => (w >= 550 ? 600 : w >= 450 ? 500 : 400);
function advance(ch, s) {
  const family = s.display ? `${HEADING.id}-heading-800` : `${TEXT.id}-text-${bucket(s.weight)}`;
  const base = s.display ? HEADING.scale : TEXT.scale;
  const metric =
    catalog[family]?.[ch] ??
    catalog[`${TEXT.id}-text-${bucket(s.weight)}`]?.[ch] ??
    fallback[`${s.display ? 'display-' : ''}${s.weight}`]?.[ch] ??
    (ch === ' ' ? 0.28 : 0.53);
  return (metric + s.tracking) * s.size * base;
}
const measure = (text, s) => [...text].reduce((sum, ch) => sum + advance(ch, s), 0);

// renderer.rs wraps on words, then on characters for a word wider than the box.
function wrapLines(text, s, width) {
  const words = text.match(/\S*\s|\S+/g) ?? [];
  const lines = [];
  let line = '';
  let used = 0;
  for (const word of words) {
    if (used > 0 && used + measure(word, s) > width) {
      lines.push(line.trimEnd());
      line = '';
      used = 0;
    }
    for (const ch of word) {
      const a = advance(ch, s);
      if (used > 0 && used + a > width) {
        lines.push(line.trimEnd());
        line = '';
        used = 0;
      }
      line += ch;
      used += a;
    }
  }
  if (line) lines.push(line.trimEnd());
  return lines;
}

// Each box records the source line it mirrors, and an `anchor` copied from that
// line. The anchor check fails when the layout moves, so this table cannot
// quietly drift away from the code it is meant to guard.
const BOXES = [
  {
    what: 'Smart Home empty-state title',
    file: 'src/view.rs',
    anchor: 'Rect::new(card.x, card.y + 70., card.w, 56.)',
    width: 800,
    height: 56,
    style: role(42, 600),
    keys: ['loadingYourHome', 'cantReachHa', 'nothingToShowYet'],
  },
  {
    what: 'Smart Home empty-state hint',
    file: 'src/view.rs',
    anchor: 'Rect::new(card.x + 40., card.y + 140., card.w - 80., 70.)',
    width: 720,
    height: 70,
    style: role(25, 500),
    keys: ['devicesAppearHint', 'keepsRetryingHint', 'chooseDevicesHint'],
  },
  {
    what: 'camera menu blur hint',
    file: 'src/view.rs',
    anchor: 'Rect::new(panel.x + 40., y, pw - 80., CAMERA_HINT_H)',
    width: 640,
    height: 53,
    style: style(22, 500, 0, 1.2),
    keys: ['blurredHint', 'blurPictureHint'],
  },
  {
    what: 'Moonlight PIN heading',
    file: 'src/tvos_settings_view.rs',
    anchor: 'Rect::new(RIGHT + S32, block_y, WIDTH - 2. * S32, 76.)',
    width: 940,
    height: 76,
    style: style(52, 700, -0.015, 1.2, true),
    keys: ['enterPinInSunshine'],
  },
  {
    what: 'settings row value',
    file: 'src/tvos_settings_view.rs',
    anchor: 'let value_w = if trailing { 295. } else { 325. };',
    width: 325,
    height: 42,
    style: role(29, 500),
    keys: ['deleteLumaCredentials'],
  },
];

let checked = 0;
for (const box of BOXES) {
  const source = await fs.readFile(path.join(root, box.file), 'utf8');
  assert.ok(
    source.includes(box.anchor),
    `${box.file} no longer contains ${JSON.stringify(box.anchor)}; ` +
      `the ${box.what} box moved, so update this table before trusting it.`,
  );
  const lineHeight = box.style.size * box.style.leading;
  const allowed = Math.max(Math.floor(box.height / lineHeight), 1);
  for (const key of box.keys) {
    assert.ok(messages[key], `Unknown message key ${key}`);
    for (const language of languages) {
      const text = messages[key][language];
      const used = wrapLines(text, box.style, box.width).length;
      assert.ok(
        used <= allowed,
        `${box.what}: ${key}/${language} needs ${used} lines in a ${allowed}-line box ` +
          `(${Math.round(measure(text, box.style))}px of ${box.width}px): ${JSON.stringify(text)}`,
      );
      checked += 1;
    }
  }
}

// These two grow with their label instead of cutting it, so assert they still do.
for (const [file, anchor] of [
  ['src/view.rs', 'let badge_w = (60. + assets.width(label, label_style).ceil() + 24.).max(260.);'],
  ['src/tvos_settings_view.rs', '.max(222.)'],
]) {
  const source = await fs.readFile(path.join(root, file), 'utf8');
  assert.ok(source.includes(anchor), `${file} no longer sizes a button to its label: ${anchor}`);
}

console.log(`text-fits: ${checked} string/box pairs fit, across ${languages.length} languages`);

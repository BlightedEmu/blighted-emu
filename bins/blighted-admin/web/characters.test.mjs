// SPDX-License-Identifier: AGPL-3.0-or-later
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { characterCells, mayMove, pageOf, PAGE_ROWS, stateWord } from './characters.js';

const PLACE = { level: 'newworld_vitaeeterna', x: 7131.725, y: 2392.5615, z: 80.686615, saved_at_ms: 0 };

test('a character row shows its state and its saved place', () => {
  assert.equal(stateWord(true), 'in the game');
  assert.equal(stateWord(false), 'offline');
  assert.equal(stateWord(null), 'not known');
  const cells = characterCells({ name: 'Mara', online: false, place: PLACE });
  assert.deepEqual(cells.slice(0, 5), ['Mara', 'offline', '7131.7', '2392.6', '80.7']);
  assert.deepEqual(characterCells({ name: 'Nell', online: false, place: null }),
    ['Nell', 'offline', '', '', '', 'never in the world']);
});

test('only an offline character with a saved place can be moved', () => {
  assert.equal(mayMove({ online: false, place: PLACE }), true);
  assert.equal(mayMove({ online: true, place: PLACE }), false);
  assert.equal(mayMove({ online: null, place: PLACE }), false);
  assert.equal(mayMove({ online: false, place: null }), false);
});

test('the list shows one page of rows and stays inside its pages', () => {
  const rows = Array.from({ length: 60 }, (_, index) => index);
  assert.equal(PAGE_ROWS, 25);
  const first = pageOf(rows, 0, PAGE_ROWS);
  assert.deepEqual([first.rows.length, first.first, first.last, first.pages], [25, 1, 25, 3]);
  const last = pageOf(rows, 2, PAGE_ROWS);
  assert.deepEqual([last.rows.length, last.first, last.last], [10, 51, 60]);
  assert.equal(pageOf(rows, 9, PAGE_ROWS).page, 2, 'a page past the end is the last page');
  assert.equal(pageOf(rows, -1, PAGE_ROWS).page, 0);
  assert.deepEqual(pageOf([], 0, PAGE_ROWS), { rows: [], page: 0, pages: 1, first: 0, last: 0 });
});

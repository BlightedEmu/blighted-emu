// SPDX-License-Identifier: AGPL-3.0-or-later
// The "All characters" tab of the Live page's players drawer: every character of the world, in
// the game or not, found by a part of its name, and the move of one that is not in the game to
// another place (a player locked out by its place comes back somewhere else).

import { placeGroups } from './gm.js';
import { charactersUrl, moveOfflineRequest, sendStaff } from './staff.js';

const PLACES_URL = '/api/world/places';
const MOVE_PATH = 'move-offline';
/** The list is asked again this long after the last key of the search, ms. */
const SEARCH_DELAY_MS = 250;
const POSITION_DECIMALS = 1;
const COLUMNS = 6;
const AXES = ['x', 'y', 'z'];
const MARKUP = `
  <div class="place-filter">
    <input type="search" data-field="search" aria-label="Find a character by a part of its name" placeholder="Character name">
    <span class="status" data-count="characters"></span>
  </div>
  <div class="table-scroll">
    <table class="grid">
      <thead><tr><th>Name</th><th>State</th><th class="num">x</th><th class="num">y</th><th class="num">z</th><th>Saved</th></tr></thead>
      <tbody data-list="characters"></tbody>
    </table>
  </div>
  <section class="teleport" data-move hidden aria-label="Move a character that is not in the game">
    <form class="gm" data-form="move">
      <strong data-move-name></strong>
      <input type="text" name="x" inputmode="decimal" aria-label="x (metres)" placeholder="x">
      <input type="text" name="y" inputmode="decimal" aria-label="y (metres)" placeholder="y">
      <input type="text" name="z" inputmode="decimal" aria-label="z (metres)" placeholder="z">
      <input type="text" name="reason" aria-label="reason, for the audit log" placeholder="reason" class="wide">
      <button type="submit">Move</button>
    </form>
    <p class="hint">Only a character that is not in the game moves here. Click a place to fill x, y and z, then press Move.</p>
    <div class="place-filter">
      <input type="search" data-field="place-query" aria-label="Find a place by name or region" placeholder="Place name or region">
      <span class="status" data-count="places"></span>
    </div>
    <div class="place-groups" data-list="places"></div>
  </section>
  <p class="status" data-status role="status"></p>
`;

/** The word of a row's state: in the game, not in the game, or not known (no link to the sims). */
export function stateWord(online) {
  if (online === true) return 'in the game';
  return online === false ? 'offline' : 'not known';
}

/** The cells of a character row: name, state, x, y, z and when its place was saved. */
export function characterCells(row) {
  const place = row.place;
  const metres = (value) => (place ? value.toFixed(POSITION_DECIMALS) : '');
  return [
    row.name,
    stateWord(row.online),
    metres(place?.x),
    metres(place?.y),
    metres(place?.z),
    place ? new Date(place.saved_at_ms).toLocaleString() : 'never in the world',
  ];
}

/** Whether the move form is for `row`: a character with a saved place that is not in the game. */
export function mayMove(row) {
  return row.online === false && Boolean(row.place);
}

function element(tag, className, text) {
  const made = document.createElement(tag);
  if (className) made.className = className;
  if (text !== undefined) made.textContent = text;
  return made;
}

/**
 * Fills `box` with the character list and its move form. The list is read when `show` runs and
 * at each change of the search text.
 */
export function mountCharacters(box) {
  box.innerHTML = MARKUP;
  const list = (name) => box.querySelector(`[data-list="${name}"]`);
  const count = (name) => box.querySelector(`[data-count="${name}"]`);
  const search = box.querySelector('[data-field="search"]');
  const placeQuery = box.querySelector('[data-field="place-query"]');
  const moveBox = box.querySelector('[data-move]');
  const moveForm = box.querySelector('[data-form="move"]');
  const status = box.querySelector('[data-status]');
  const state = { rows: [], picked: null, places: null, timer: null };
  const say = (text) => {
    status.textContent = text;
  };

  function showPlaces() {
    const all = state.places ?? [];
    const groups = placeGroups(all, placeQuery.value, '');
    const shown = groups.reduce((sum, group) => sum + group.places.length, 0);
    count('places').textContent = `${shown} of ${all.length}`;
    list('places').replaceChildren(...groups.flatMap(({ region, places }) => {
      const grid = element('div', 'place-grid');
      grid.append(...places.map((place) => {
        const made = element('button', `place place-${place.kind}`);
        made.type = 'button';
        made.append(element('span', 'place-name', place.name), element('span', 'place-at', region));
        made.addEventListener('click', () => {
          for (const axis of AXES) {
            moveForm.elements.namedItem(axis).value = place[axis].toFixed(POSITION_DECIMALS);
          }
        });
        return made;
      }));
      return [element('h4', 'place-region', `${region} (${places.length})`), grid];
    }));
  }

  async function loadPlaces() {
    if (state.places) return;
    try {
      const response = await fetch(PLACES_URL);
      state.places = response.ok ? await response.json() : [];
    } catch {
      state.places = [];
    }
    showPlaces();
  }

  function pick(row) {
    state.picked = row;
    moveBox.hidden = !mayMove(row);
    if (mayMove(row)) {
      box.querySelector('[data-move-name]').textContent = `Move ${row.name}`;
      for (const axis of AXES) {
        moveForm.elements.namedItem(axis).value = row.place[axis].toFixed(POSITION_DECIMALS);
      }
      loadPlaces();
      say('');
    } else {
      say(row.online === false
        ? `${row.name} was never in the world: it has no place to move.`
        : `${row.name} is ${stateWord(row.online)}: move a player in the game with the GM teleport.`);
    }
    showRows();
  }

  function showRows() {
    count('characters').textContent = `${state.rows.length}`;
    if (state.rows.length === 0) {
      const row = element('tr', 'empty');
      const cell = element('td', '', 'No character has that name.');
      cell.colSpan = COLUMNS;
      row.append(cell);
      list('characters').replaceChildren(row);
      return;
    }
    list('characters').replaceChildren(...state.rows.map((row) => {
      const made = element('tr', 'clickable');
      if (state.picked?.character === row.character) made.setAttribute('aria-selected', 'true');
      characterCells(row).forEach((text, index) => {
        made.append(element('td', index >= 2 && index <= 4 ? 'num' : '', text));
      });
      made.addEventListener('click', () => pick(row));
      return made;
    }));
  }

  async function load() {
    try {
      const response = await fetch(charactersUrl(search.value));
      if (!response.ok) {
        say(await response.text());
        return;
      }
      state.rows = await response.json();
      state.picked = state.rows.find((row) => row.character === state.picked?.character) ?? null;
      moveBox.hidden = !(state.picked && mayMove(state.picked));
      showRows();
    } catch (failure) {
      say(`Not read: ${failure.message ?? failure}`);
    }
  }

  search.addEventListener('input', () => {
    clearTimeout(state.timer);
    state.timer = setTimeout(load, SEARCH_DELAY_MS);
  });
  placeQuery.addEventListener('input', showPlaces);
  moveForm.addEventListener('submit', async (event) => {
    event.preventDefault();
    const field = (name) => moveForm.elements.namedItem(name).value;
    const { request, error } = moveOfflineRequest(state.picked?.character ?? '', AXES.map(field), field('reason'));
    if (error) {
      say(error);
      return;
    }
    say('Sending…');
    try {
      const answer = await sendStaff(MOVE_PATH, request);
      say(answer.ok ? `Done: ${answer.text}` : answer.text);
      if (answer.ok) await load();
    } catch (failure) {
      say(`Not sent: ${failure.message ?? failure}`);
    }
  });
  return { show: load };
}

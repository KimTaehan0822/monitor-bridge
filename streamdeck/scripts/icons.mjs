// Writes the button images: the tray icon's two screens and cursor (TrayContext.Icons.Render), drawn in 32 units.
// Run: node scripts/icons.mjs
import { mkdirSync, writeFileSync } from 'node:fs'

const TEAL = '#1F8A84', AMBER = '#C98A00', GREY = '#8A8A8A', WHITE = '#FFFFFF'
const CURSOR = '13,9 13,24 16.6,20.6 19.3,26.4 21.6,25.3 18.9,19.6 23.6,19.4'

// filled: the PC the mouse is on; dim: the other one, so the two quick-switch faces tell apart at a glance.
function screen(x, c, filled, dim) {
	return `<g opacity="${dim ? 0.35 : 1}">` +
		`<rect x="${x}" y="8" width="12" height="11" rx="1.8" fill="${filled ? c : 'none'}" fill-opacity="0.45" stroke="${c}" stroke-width="2.4" stroke-linejoin="round"/>` +
		`<rect x="${x + 4}" y="21" width="4" height="3" fill="${c}"/></g>`
}

function padlock(c) {
	return `<circle cx="25" cy="25" r="6.5" fill="${c}" stroke="${WHITE}" stroke-width="1.5"/>` +
		`<rect x="22" y="24" width="6" height="4.5" fill="${WHITE}"/>` +
		`<path d="M23.3 24V22.9a1.7 1.7 0 0 1 3.4 0V24" fill="none" stroke="${WHITE}" stroke-width="1.2"/>`
}

// Key faces get a margin (and sit a little high, leaving the bottom for the title); list icons fill their box.
const KEY_BOX = '-8 -3 48 48', FULL_BOX = '0 0 32 32'

function icon(c, { lock = false, lockColor = c, active = null, outline = WHITE, box = KEY_BOX } = {}) {
	return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${box}">` +
		screen(1.5, c, active === 'game', active === 'stream') + screen(18.5, c, active === 'stream', active === 'game') +
		`<polygon points="${CURSOR}" fill="${c}" stroke="${outline}" stroke-width="1.2" stroke-linejoin="round"/>` +
		(lock ? padlock(lockColor) : '') + `</svg>\n`
}

// "PC로 이동": one PC in the middle, filled while the mouse is on it.
function single(c, { filled = false, outline = WHITE, box = KEY_BOX } = {}) {
	return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${box}">` + screen(10, c, filled, false) +
		`<polygon points="${CURSOR}" fill="${c}" stroke="${outline}" stroke-width="1.2" stroke-linejoin="round"/></svg>\n`
}

// "전송 속도": a lightning bolt, outlined for base, filled for fast.
function bolt(c, { filled = false, box = KEY_BOX } = {}) {
	return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${box}">` +
		`<polygon points="19,3 8,18 15,18 12,29 24,13 17,13" fill="${filled ? c : 'none'}" stroke="${c}" stroke-width="2.4" stroke-linejoin="round"/></svg>\n`
}

const files = {
	'speed-off': bolt(TEAL),
	'speed-on': bolt(AMBER, { filled: true }),
	'offline-speed': bolt(GREY),
	'action-speed': bolt(WHITE, { filled: true, box: FULL_BOX }),
	'goto-off': single(TEAL),
	'goto-on': single(TEAL, { filled: true }),
	'offline-goto': single(GREY),
	'action-goto': single(WHITE, { outline: '#2D2D2D', box: FULL_BOX }),
	'lock-off': icon(TEAL),
	'lock-on': icon(AMBER, { lock: true }),
	game: icon(TEAL, { active: 'game' }),
	stream: icon(TEAL, { active: 'stream' }),
	// The quick key has only two states (gaming/streaming PC), so the lock is a padlock badge over them.
	'game-locked': icon(TEAL, { active: 'game', lock: true, lockColor: AMBER }),
	'stream-locked': icon(TEAL, { active: 'stream', lock: true, lockColor: AMBER }),
	'offline-lock': icon(GREY, { lock: true }),
	'offline-quick': icon(GREY),
	// Action list and category icons are drawn white on the app's dark list.
	'action-lock': icon(WHITE, { lock: true, outline: '#2D2D2D', box: FULL_BOX }),
	'action-quick': icon(WHITE, { outline: '#2D2D2D', box: FULL_BOX }),
}
for (const [name, svg] of Object.entries(files))
	writeFileSync(new URL(`../com.haeunga0822.monitor-bridge.sdPlugin/imgs/${name}.svg`, import.meta.url), svg)

// The plugin and category icons must be PNG (plugin 256/512, category 28/56); these SVGs are their sources,
// rasterised once with headless Edge into imgs/plugin(@2x).png and imgs/category(@2x).png.
mkdirSync(new URL('../design/', import.meta.url), { recursive: true })
writeFileSync(new URL('../design/plugin.svg', import.meta.url), icon(TEAL, { box: FULL_BOX }))
writeFileSync(new URL('../design/category.svg', import.meta.url), icon(WHITE, { outline: '#2D2D2D', box: FULL_BOX }))

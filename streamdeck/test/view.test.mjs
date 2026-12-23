import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { parseState, titleFor, viewFor } from '../dist/view.js'

const none = { pcs: [], activeId: '', activeName: '', fast: false }
const on = (locked, active) => ({ connected: true, locked, active, ...none })
const pcs = [{ id: 'GAME', name: '게임컴' }, { id: 'RX1', name: '편집' }]
const at = (activeId) => ({ connected: true, locked: false, active: 'stream', pcs, activeId, activeName: '편집', fast: false })

// Online keys pick a manifest state and carry no image, so each state's own (or user-set) image and title show.
test('lock button: state 1 when locked', () => {
	assert.deepEqual(viewFor('lock', on(true, 'game')), { state: 1 })
	assert.deepEqual(viewFor('lock', on(false, 'stream')), { state: 0 })
})

test('quick button: state 1 on the streaming PC', () => {
	assert.deepEqual(viewFor('quick', on(false, 'stream')), { state: 1 })
	assert.deepEqual(viewFor('quick', on(false, 'game')), { state: 0 })
})

test('quick button adds a padlock while locked', () => {
	assert.deepEqual(viewFor('quick', on(true, 'game')), { state: 0, image: 'imgs/game-locked.svg' })
	assert.deepEqual(viewFor('quick', on(true, 'stream')), { state: 1, image: 'imgs/stream-locked.svg' })
})

test('offline is a grey image over state 0', () => {
	assert.deepEqual(viewFor('quick', null), { state: 0, image: 'imgs/offline-quick.svg' })
	assert.deepEqual(viewFor('lock', { connected: false, locked: true, active: 'stream' }), { state: 0, image: 'imgs/offline-lock.svg' })
})

test('parseState reads only complete lines', () => {
	assert.deepEqual(parseState('{"connected":true,"locked":false,"active":"game"}'), on(false, 'game'))
	assert.equal(parseState('x'), null)
	assert.equal(parseState('{"connected":true}'), null)
	assert.equal(parseState('{"connected":true,"locked":false,"active":"tv"}'), null)
	assert.equal(parseState('null'), null)
})

test('parseState reads the new line with the PC list', () => {
	assert.deepEqual(parseState(JSON.stringify(at('RX1'))), at('RX1'))
	// Broken entries are dropped, not passed on to the property inspector.
	assert.deepEqual(parseState('{"connected":true,"locked":false,"active":"game","pcs":[null,{"id":1},{"id":"A","name":"a","x":1}],"activeId":3}').pcs, [{ id: 'A', name: 'a' }])
})

test('goto button: on when its PC is active', () => {
	assert.deepEqual(viewFor('goto', at('RX1'), 'RX1'), { state: 1 })
	assert.deepEqual(viewFor('goto', at('GAME'), 'RX1'), { state: 0 })
})

test('goto button is grey when offline, unset or not in the list', () => {
	const grey = { state: 0, image: 'imgs/offline-goto.svg' }
	assert.deepEqual(viewFor('goto', null, 'RX1'), grey)
	assert.deepEqual(viewFor('goto', { ...at('RX1'), connected: false }, 'RX1'), grey)
	assert.deepEqual(viewFor('goto', at('RX1'), 'RX9'), grey)
	assert.deepEqual(viewFor('goto', at('RX1')), grey)
	assert.deepEqual(viewFor('goto', on(false, 'game'), 'RX1'), grey)
})

test('quick button title is the active PC name; otherwise the state\'s own title', () => {
	assert.equal(titleFor('quick', at('RX1')), '편집')
	assert.equal(titleFor('quick', on(false, 'game')), undefined)
	assert.equal(titleFor('quick', { ...at('RX1'), connected: false }), undefined)
	assert.equal(titleFor('quick', null), undefined)
	assert.equal(titleFor('lock', at('RX1')), undefined)
})

test('goto button title is the chosen PC name, the saved one while it is not in the list', () => {
	assert.equal(titleFor('goto', at('GAME'), 'RX1', '옛 이름'), '편집')
	assert.equal(titleFor('goto', at('GAME'), 'RX9', '노트북'), '노트북')
	assert.equal(titleFor('goto', null, 'RX1', '편집'), '편집')
	assert.equal(titleFor('goto', { ...at('GAME'), connected: false }, 'RX1', '편집'), '편집')
	assert.equal(titleFor('goto', at('GAME'), 'RX9'), undefined)
	assert.equal(titleFor('goto', at('GAME'), undefined, '편집'), undefined)
})

test('speed button: state 1 while fast, grey when offline, titles from the manifest', () => {
	assert.deepEqual(viewFor('speed', { ...on(false, 'game'), fast: true }), { state: 1 })
	assert.deepEqual(viewFor('speed', on(true, 'stream')), { state: 0 })
	assert.deepEqual(viewFor('speed', null), { state: 0, image: 'imgs/offline-speed.svg' })
	assert.equal(titleFor('speed', { ...at('RX1'), fast: true }), undefined)
	const manifest = JSON.parse(readFileSync(new URL('../com.haeunga0822.monitor-bridge.sdPlugin/manifest.json', import.meta.url), 'utf8'))
	const speed = manifest.Actions.find((a) => a.UUID === 'com.haeunga0822.monitor-bridge.speed')
	assert.equal(speed.Name, '전송 속도')
	assert.deepEqual(speed.States.map((st) => st.Title), ['기본', '빠른 전송'])
})

test('parseState reads the speed mode; an older Monitor Bridge has none', () => {
	assert.equal(parseState('{"connected":true,"locked":false,"active":"game","fast":true}').fast, true)
	assert.equal(parseState('{"connected":true,"locked":false,"active":"game","fast":"yes"}').fast, false)
	assert.equal(parseState('{"connected":true,"locked":false,"active":"game"}').fast, false)
})

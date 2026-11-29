import { test } from 'node:test'
import assert from 'node:assert/strict'
import { parseState, viewFor } from '../dist/view.js'

const on = (locked, active) => ({ connected: true, locked, active })

test('lock button shows the padlock when locked', () => {
	assert.deepEqual(viewFor('lock', on(true, 'game')), { image: 'imgs/lock-on.svg', title: '' })
	assert.deepEqual(viewFor('lock', on(false, 'game')), { image: 'imgs/lock-off.svg', title: '' })
})

test('quick button names the PC the cursor is on', () => {
	assert.deepEqual(viewFor('quick', on(false, 'stream')), { image: 'imgs/stream.svg', title: '송출컴' })
	assert.deepEqual(viewFor('quick', on(true, 'game')), { image: 'imgs/game.svg', title: '게임컴' })
})

test('offline is grey with no title', () => {
	assert.deepEqual(viewFor('quick', null), { image: 'imgs/offline-quick.svg', title: '' })
	assert.deepEqual(viewFor('lock', { connected: false, locked: true, active: 'stream' }), { image: 'imgs/offline-lock.svg', title: '' })
})

test('parseState reads only complete lines', () => {
	assert.deepEqual(parseState('{"connected":true,"locked":false,"active":"game"}'), on(false, 'game'))
	assert.equal(parseState('x'), null)
	assert.equal(parseState('{"connected":true}'), null)
	assert.equal(parseState('{"connected":true,"locked":false,"active":"tv"}'), null)
	assert.equal(parseState('null'), null)
})

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { parseState, viewFor } from '../dist/view.js'

const on = (locked, active) => ({ connected: true, locked, active })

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

import { test } from 'node:test'
import assert from 'node:assert/strict'
import net from 'node:net'
import { Bridge } from '../dist/bridge.js'

const pipe = () => String.raw`\\.\pipe\mb-test-` + `${process.pid}-${Math.random().toString(16).slice(2)}`

/** Resolves with the next value the bridge reports. */
function nextState(bridge) {
	return new Promise((resolve) => { bridge.onState((s) => { bridge.onState(() => {}); resolve(s) }) })
}

function listen(path) {
	const sockets = []
	const server = net.createServer((s) => sockets.push(s))
	return new Promise((resolve) => server.listen(path, () => resolve({ server, sockets })))
}

const until = async (cond) => { for (let i = 0; i < 200 && !cond(); i++) await new Promise((r) => setTimeout(r, 10)); assert.ok(cond()) }

test('reads state lines, sends presses, reports a drop and reconnects', async () => {
	const path = pipe()
	let { server, sockets } = await listen(path)
	const bridge = new Bridge(path, 50)
	bridge.start()
	await until(() => sockets.length === 1)

	let got = nextState(bridge)
	sockets[0].write('{"connected":true,"locked":true,"active":"stream"}\n')
	assert.deepEqual(await got, { connected: true, locked: true, active: 'stream', pcs: [], activeId: '', activeName: '', fast: false })

	let received = ''
	sockets[0].on('data', (d) => { received += d })
	bridge.press('quick')
	await until(() => received === '{"press":"quick"}\n')

	received = ''
	bridge.press('speed')
	await until(() => received === '{"press":"speed"}\n')

	received = ''
	bridge.press('goto', 'RX1')
	await until(() => received === '{"press":"goto","pc":"RX1"}\n')

	got = nextState(bridge)
	sockets[0].destroy()
	await new Promise((r) => server.close(r))
	assert.equal(await got, null)

	;({ server, sockets } = await listen(path))
	await until(() => sockets.length === 1)
	bridge.stop()
	await new Promise((r) => server.close(r))
	sockets.forEach((s) => s.destroy())
})

test('press without a connection is ignored', () => {
	const bridge = new Bridge(pipe(), 50)
	bridge.press('lock')
})

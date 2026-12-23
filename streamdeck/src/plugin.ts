import streamDeck from '@elgato/streamdeck'
import { BridgeAction } from './actions.js'
import { Bridge } from './bridge.js'
import type { State } from './view.js'

// The Stream Deck app keeps no console output; send errors to the plugin's logs folder instead.
console.error = (...args: unknown[]) => streamDeck.logger.error(args.map(String).join(' '))

let state: State | null = null
const bridge = new Bridge()
const actions = [
	new BridgeAction('com.haeunga0822.monitor-bridge.lock', 'lock', bridge, () => state),
	new BridgeAction('com.haeunga0822.monitor-bridge.quick', 'quick', bridge, () => state),
	new BridgeAction('com.haeunga0822.monitor-bridge.goto', 'goto', bridge, () => state),
	new BridgeAction('com.haeunga0822.monitor-bridge.speed', 'speed', bridge, () => state),
]
bridge.onState((s) => {
	if (s === null || state === null) streamDeck.logger.info(s === null ? 'Monitor Bridge disconnected' : 'Monitor Bridge connected')
	state = s
	for (const a of actions) a.show(s)
})
for (const a of actions) streamDeck.actions.registerAction(a)
await streamDeck.connect()
bridge.start()

import { SingletonAction, type KeyDownEvent, type WillAppearEvent } from '@elgato/streamdeck'
import type { JsonObject } from '@elgato/utils'
import type { Bridge } from './bridge.js'
import { viewFor, type Kind, type State } from './view.js'

const fail = (e: unknown) => console.error(String(e))

/** One Monitor Bridge button: pressing it acts like the hotkey, its face shows the lock or the active PC. */
export class BridgeAction extends SingletonAction<JsonObject> {
	override readonly manifestId: string

	constructor(manifestId: string, private readonly kind: Kind, private readonly bridge: Bridge, private readonly state: () => State | null) {
		super()
		this.manifestId = manifestId
	}

	override onKeyDown(_ev: KeyDownEvent<JsonObject>): void {
		this.bridge.press(this.kind)
	}

	override onWillAppear(ev: WillAppearEvent<JsonObject>): void {
		const v = viewFor(this.kind, this.state())
		if (!ev.action.isKey()) return
		ev.action.setState(v.state).catch(fail)
		ev.action.setImage(v.image).catch(fail)
	}

	/** Redraw every visible button of this kind. */
	show(s: State | null): void {
		const v = viewFor(this.kind, s)
		for (const a of this.actions) {
			if (!a.isKey()) continue
			a.setState(v.state).catch(fail)
			a.setImage(v.image).catch(fail)
		}
	}
}

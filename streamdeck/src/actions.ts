import streamDeck, { SingletonAction, type DidReceiveSettingsEvent, type KeyAction, type KeyDownEvent, type WillAppearEvent } from '@elgato/streamdeck'
import type { Bridge } from './bridge.js'
import { titleFor, viewFor, type Kind, type State } from './view.js'

const fail = (e: unknown) => console.error(String(e))

/** Only the "PC로 이동" key has settings. */
type Settings = { pcId?: string; pcName?: string }

/** One Monitor Bridge button: pressing it acts like the hotkey, its face shows the lock or the active PC. */
export class BridgeAction extends SingletonAction<Settings> {
	override readonly manifestId: string
	/** Each visible key's settings, by action id. */
	private readonly settings = new Map<string, Settings>()

	constructor(manifestId: string, private readonly kind: Kind, private readonly bridge: Bridge, private readonly state: () => State | null) {
		super()
		this.manifestId = manifestId
	}

	override onKeyDown(ev: KeyDownEvent<Settings>): void {
		if (this.kind !== 'goto') this.bridge.press(this.kind)
		else if (ev.payload.settings.pcId) this.bridge.press(this.kind, ev.payload.settings.pcId)
	}

	override onWillAppear(ev: WillAppearEvent<Settings>): void {
		this.settings.set(ev.action.id, ev.payload.settings)
		if (ev.action.isKey()) this.draw(ev.action, this.state())
	}

	override onDidReceiveSettings(ev: DidReceiveSettingsEvent<Settings>): void {
		this.settings.set(ev.action.id, ev.payload.settings)
		if (ev.action.isKey()) this.draw(ev.action, this.state())
	}

	/** The property inspector asks for the PC list when it opens. */
	override onSendToPlugin(): void {
		this.sendPcs(this.state())
	}

	/** Redraw every visible button of this kind, and the list in an open property inspector. */
	show(s: State | null): void {
		for (const a of this.actions) if (a.isKey()) this.draw(a, s)
		if (this.kind === 'goto' && streamDeck.ui.action?.manifestId === this.manifestId) this.sendPcs(s)
	}

	private draw(a: KeyAction<Settings>, s: State | null): void {
		const { pcId, pcName } = this.settings.get(a.id) ?? {}
		const v = viewFor(this.kind, s, pcId)
		a.setState(v.state).catch(fail)
		a.setImage(v.image).catch(fail)
		if (this.kind === 'quick' || this.kind === 'goto') a.setTitle(titleFor(this.kind, s, pcId, pcName)).catch(fail)
	}

	private sendPcs(s: State | null): void {
		streamDeck.ui.sendToPropertyInspector({ pcs: s?.connected ? s.pcs : [] }).catch(fail)
	}
}

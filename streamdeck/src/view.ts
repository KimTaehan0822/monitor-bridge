/** What Monitor Bridge sends on the pipe, one JSON line per change. */
export type State = { connected: boolean; locked: boolean; active: 'game' | 'stream' }
export type Kind = 'lock' | 'quick'

export function parseState(line: string): State | null {
	try {
		const v = JSON.parse(line) as Partial<State> | null
		if (!v || typeof v.connected !== 'boolean' || typeof v.locked !== 'boolean' || (v.active !== 'game' && v.active !== 'stream')) return null
		return { connected: v.connected, locked: v.locked, active: v.active }
	} catch {
		return null
	}
}

/** Image and title for a button; grey with no title while Monitor Bridge or the link is down. */
export function viewFor(kind: Kind, s: State | null): { image: string; title: string } {
	if (!s || !s.connected) return { image: `imgs/offline-${kind}.svg`, title: '' }
	if (kind === 'lock') return { image: s.locked ? 'imgs/lock-on.svg' : 'imgs/lock-off.svg', title: '' }
	return s.active === 'stream' ? { image: 'imgs/stream.svg', title: '송출컴' } : { image: 'imgs/game.svg', title: '게임컴' }
}

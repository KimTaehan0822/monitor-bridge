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

/**
 * Which manifest state a key shows (lock: 0 off, 1 locked; quick: 0 gaming PC, 1 streaming PC). Each state's image
 * and title come from the manifest or what the user set in the Stream Deck app. `image` overrides the state's image:
 * grey while Monitor Bridge or the link is down, and a padlock badge on the quick key while locked (keys have only
 * two states). Stream Deck ignores it where the user set their own image; undefined puts the state's image back.
 */
export function viewFor(kind: Kind, s: State | null): { state: 0 | 1; image?: string } {
	if (!s || !s.connected) return { state: 0, image: `imgs/offline-${kind}.svg` }
	if (kind === 'lock') return { state: s.locked ? 1 : 0 }
	const state = s.active === 'stream' ? 1 : 0
	return s.locked ? { state, image: `imgs/${s.active}-locked.svg` } : { state }
}

/** What Monitor Bridge sends on the pipe, one JSON line per change. */
/** `pcs` (game PC first), `activeId` and `activeName` are empty with an older Monitor Bridge; `fast` (speed mode) false. */
export type State = { connected: boolean; locked: boolean; active: 'game' | 'stream'; pcs: Pc[]; activeId: string; activeName: string; fast: boolean }
export type Pc = { id: string; name: string }
export type Kind = 'lock' | 'quick' | 'goto' | 'speed'

export function parseState(line: string): State | null {
	try {
		const v = JSON.parse(line) as Partial<State> | null
		if (!v || typeof v.connected !== 'boolean' || typeof v.locked !== 'boolean' || (v.active !== 'game' && v.active !== 'stream')) return null
		const str = (x: unknown) => (typeof x === 'string' ? x : '')
		const pcs = (Array.isArray(v.pcs) ? v.pcs : []).flatMap((p) => (typeof p?.id === 'string' && typeof p.name === 'string' ? [{ id: p.id, name: p.name }] : []))
		return { connected: v.connected, locked: v.locked, active: v.active, pcs, activeId: str(v.activeId), activeName: str(v.activeName), fast: v.fast === true }
	} catch {
		return null
	}
}

/**
 * Which manifest state a key shows (lock: 0 off, 1 locked; quick: 0 gaming PC, 1 streaming PC; speed: 0 base, 1 fast; goto: 1 while its PC
 * `pcId` has the mouse, grey if that PC is not in the list). Each state's image
 * and title come from the manifest or what the user set in the Stream Deck app. `image` overrides the state's image:
 * grey while Monitor Bridge or the link is down, and a padlock badge on the quick key while locked (keys have only
 * two states). Stream Deck ignores it where the user set their own image; undefined puts the state's image back.
 */
export function viewFor(kind: Kind, s: State | null, pcId?: string): { state: 0 | 1; image?: string } {
	const offline = { state: 0 as const, image: `imgs/offline-${kind}.svg` }
	if (!s || !s.connected) return offline
	if (kind === 'goto') return s.pcs.some((p) => p.id === pcId) ? { state: s.activeId === pcId ? 1 : 0 } : offline
	if (kind === 'lock') return { state: s.locked ? 1 : 0 }
	if (kind === 'speed') return { state: s.fast ? 1 : 0 }
	const state = s.active === 'stream' ? 1 : 0
	return s.locked ? { state, image: `imgs/${s.active}-locked.svg` } : { state }
}

/**
 * The quick key shows the active PC's name, a goto key its own PC's (`savedName` while that PC is not in the list);
 * undefined keeps the state's own title. A user-set title always wins.
 */
export function titleFor(kind: Kind, s: State | null, pcId?: string, savedName?: string): string | undefined {
	if (kind === 'goto') return pcId ? ((s?.connected ? s.pcs.find((p) => p.id === pcId)?.name : undefined) ?? savedName) : undefined
	return kind === 'quick' && s?.connected ? s.activeName || undefined : undefined
}

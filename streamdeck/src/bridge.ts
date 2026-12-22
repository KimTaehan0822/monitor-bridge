import net from 'node:net'
import { parseState, type Kind, type State } from './view.js'

export const PIPE = String.raw`\\.\pipe\MonitorBridge.StreamDeck`

/** The pipe to Monitor Bridge on this PC; reconnects forever, reports null while it is down. */
export class Bridge {
	private socket: net.Socket | null = null
	private listener: (s: State | null) => void = () => {}
	private timer: NodeJS.Timeout | null = null
	private stopped = false

	constructor(private readonly path = PIPE, private readonly retryMs = 2000) {}

	onState(cb: (s: State | null) => void): void {
		this.listener = cb
	}

	press(kind: Kind, pc?: string): void {
		if (this.socket && !this.socket.destroyed && !this.socket.connecting) this.socket.write(JSON.stringify({ press: kind, pc }) + '\n')
	}

	start(): void {
		this.stopped = false
		this.connect()
	}

	stop(): void {
		this.stopped = true
		if (this.timer) clearTimeout(this.timer)
		this.socket?.destroy()
	}

	private connect(): void {
		let buffer = ''
		let up = false
		const socket = net.connect(this.path)
		this.socket = socket
		socket.setEncoding('utf8')
		socket.on('connect', () => { up = true })
		socket.on('data', (chunk: string) => {
			buffer += chunk
			let i
			while ((i = buffer.indexOf('\n')) >= 0) {
				const s = parseState(buffer.slice(0, i))
				buffer = buffer.slice(i + 1)
				if (s) this.listener(s)
			}
		})
		socket.on('error', () => {}) // 'close' follows
		socket.on('close', () => {
			if (this.socket === socket) this.socket = null
			if (up) this.listener(null)
			if (!this.stopped) this.timer = setTimeout(() => this.connect(), this.retryMs)
		})
	}
}

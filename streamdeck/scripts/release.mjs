// sync: copy Monitor Bridge's <Version> into the plugin (manifest x.y.z.0, package.json x.y.z).
// copy: put the packed plugin where MonitorBridge.csproj and the Rust build (rust/crates/mb-app/res) embed it.
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'

const at = (p) => new URL(p, import.meta.url)
const MANIFEST = at('../com.haeunga0822.monitor-bridge.sdPlugin/manifest.json')

if (process.argv[2] === 'sync') {
	const csproj = readFileSync(at('../../src/MonitorBridge/MonitorBridge.csproj'), 'utf8')
	const version = /<Version>(\d+\.\d+\.\d+)<\/Version>/.exec(csproj)?.[1]
	if (!version) throw new Error('no <Version> in MonitorBridge.csproj')
	const manifest = JSON.parse(readFileSync(MANIFEST, 'utf8'))
	manifest.Version = `${version}.0`
	writeFileSync(MANIFEST, JSON.stringify(manifest, null, '\t') + '\n')
	const pkg = JSON.parse(readFileSync(at('../package.json'), 'utf8'))
	pkg.version = version
	writeFileSync(at('../package.json'), JSON.stringify(pkg, null, '\t') + '\n')
	console.log(`plugin version ${version}`)
} else if (process.argv[2] === 'copy') {
	for (const dir of ['src/MonitorBridge/StreamDeck/', 'rust/crates/mb-app/res/']) {
		mkdirSync(at(`../../${dir}`), { recursive: true })
		copyFileSync(at('../release/com.haeunga0822.monitor-bridge.streamDeckPlugin'), at(`../../${dir}monitor-bridge.streamDeckPlugin`))
		console.log(`copied to ${dir}monitor-bridge.streamDeckPlugin`)
	}
} else throw new Error('usage: node scripts/release.mjs sync|copy')

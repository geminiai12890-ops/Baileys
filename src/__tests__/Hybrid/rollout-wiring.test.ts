// Fase 10 rollout wiring tests.
//
// Each describe block exercises a wired Baileys code path with its
// BAILEYS_HYBRID_<MODULE> flag ON and asserts equivalence with the same
// path with the flag OFF on identical inputs, plus a routing-stat
// assertion proving the wired path actually went through the Rust
// bridge (the stat stays at its baseline when the wiring is absent).
// Flags are process.env switches read at call time by the bridge, so
// tests toggle them per case and always restore them.
import { Readable } from 'stream'
import { pipeline } from 'stream/promises'
import { deflateSync, gzipSync } from 'zlib'
import { createDecompressorStreamHybrid, getCodecRoutingStats } from '../../Hybrid/bridge'
import type { BinaryNode } from '../../WABinary'
import { decodeBinaryNode, encodeBinaryNode } from '../../WABinary'
import { decompressingIfRequired } from '../../WABinary/decode'

const HYBRID_FLAGS = [
	'BAILEYS_HYBRID_CODEC',
	'BAILEYS_HYBRID_COMPRESSION',
	'BAILEYS_HYBRID_NOISE',
	'BAILEYS_HYBRID_HISTORY',
	'BAILEYS_HYBRID_MEDIA',
	'BAILEYS_HYBRID_APPSTATE',
	'BAILEYS_HYBRID_SIGNAL',
	'BAILEYS_HYBRID_PROTO'
] as const

const setFlags = (on: Partial<Record<(typeof HYBRID_FLAGS)[number], string>>) => {
	for (const flag of HYBRID_FLAGS) {
		delete process.env[flag]
	}

	for (const [flag, value] of Object.entries(on)) {
		process.env[flag] = value
	}
}

afterEach(() => {
	setFlags({})
})

const fanoutNode = (count: number): BinaryNode => ({
	tag: 'message',
	attrs: { to: '1234567890@g.us', type: 'text', id: 'FANOUT1' },
	content: Array.from({ length: count }, (_, i) => ({
		tag: 'participant',
		attrs: { jid: `1000000000${i}@s.whatsapp.net` },
		content: [
			{
				tag: 'enc',
				attrs: { v: '2', type: 'pkmsg' },
				content: Buffer.alloc(300, i + 1)
			}
		]
	}))
})

describe('Fase 10 wiring: WABinary codec', () => {
	it('encodeBinaryNode routes large stanzas through Rust when the flag is on, byte-identical to TS', () => {
		const node = fanoutNode(24)
		setFlags({})
		const expected = encodeBinaryNode(node)
		const statsBefore = getCodecRoutingStats()

		setFlags({ BAILEYS_HYBRID_CODEC: '1' })
		const actual = encodeBinaryNode(node)
		const statsAfter = getCodecRoutingStats()

		expect(Buffer.from(actual).equals(Buffer.from(expected))).toBe(true)
		expect(statsAfter.rustEncode - statsBefore.rustEncode).toBeGreaterThan(0)
	})

	it('encodeBinaryNode keeps small stanzas on the TS side of the threshold, byte-identical either way', () => {
		const node: BinaryNode = { tag: 'ack', attrs: { id: 'ABC123', to: '123@s.whatsapp.net' } }
		setFlags({})
		const expected = encodeBinaryNode(node)

		setFlags({ BAILEYS_HYBRID_CODEC: '1' })
		const actual = encodeBinaryNode(node)
		expect(Buffer.from(actual).equals(Buffer.from(expected))).toBe(true)
	})

	it('decodeBinaryNode decodes identically with the flag on (decode stays TS per the R-1 ruling)', async () => {
		const node = fanoutNode(4)
		setFlags({})
		const wire = encodeBinaryNode(node)
		const expected = await decodeBinaryNode(wire)

		setFlags({ BAILEYS_HYBRID_CODEC: '1' })
		const actual = await decodeBinaryNode(wire)
		expect(actual).toEqual(expected)
	})
})

describe('Fase 10 wiring: compression at the WABinary boundary', () => {
	it('decompressingIfRequired routes through the bridge when the compression flag is on', async () => {
		const { getCompressionRoutingStats } = await import('../../Hybrid/bridge')
		const payload = Buffer.from('compressed stanza payload '.repeat(64))
		const flagged = Buffer.concat([Buffer.from([2]), deflateSync(payload)])

		setFlags({})
		const expected = await decompressingIfRequired(flagged)

		const before = getCompressionRoutingStats()
		setFlags({ BAILEYS_HYBRID_COMPRESSION: '1' })
		const actual = await decompressingIfRequired(flagged)
		const after = getCompressionRoutingStats()

		expect(Buffer.from(actual).equals(Buffer.from(expected))).toBe(true)
		expect(Buffer.from(actual).equals(payload)).toBe(true)
		expect(after.rustDecompresses - before.rustDecompresses).toBeGreaterThan(0)
	})

	it('decompressingIfRequired passes unflagged buffers through untouched in both modes', async () => {
		const raw = Buffer.from([1, 9, 8, 7, 6])
		setFlags({})
		expect(Buffer.from(await decompressingIfRequired(raw)).equals(raw.subarray(1))).toBe(true)
		setFlags({ BAILEYS_HYBRID_COMPRESSION: '1' })
		expect(Buffer.from(await decompressingIfRequired(raw)).equals(raw.subarray(1))).toBe(true)
	})
})

describe('Fase 10 wiring: compression stream adapter (link-preview decoder shape)', () => {
	const collectViaAdapter = async (format: 'zlib' | 'gzip', chunks: Buffer[]) => {
		const adapter = createDecompressorStreamHybrid(format)
		if (!adapter) {
			throw new Error('adapter unavailable with the compression flag on')
		}

		const parts: Buffer[] = []
		adapter.on('data', (chunk: Buffer) => parts.push(chunk))
		await pipeline(Readable.from(chunks), adapter).catch(err => {
			throw err
		})
		return Buffer.concat(parts)
	}

	it('returns null with the flag off so callers keep the Node zlib decoder', () => {
		setFlags({})
		expect(createDecompressorStreamHybrid('gzip')).toBeNull()
	})

	it('decodes gzip and zlib streams byte-identically to Node zlib', async () => {
		const payload = Buffer.from('<html><head><title>parity</title></head></html>'.repeat(300))
		setFlags({ BAILEYS_HYBRID_COMPRESSION: '1' })

		const gz = gzipSync(payload)
		const viaGzip = await collectViaAdapter('gzip', [gz.subarray(0, 17), gz.subarray(17, 53), gz.subarray(53)])
		expect(viaGzip.equals(payload)).toBe(true)

		const zl = deflateSync(payload)
		const viaZlib = await collectViaAdapter('zlib', [zl.subarray(0, 9), zl.subarray(9)])
		expect(viaZlib.equals(payload)).toBe(true)
	})

	it('surfaces corrupt input as a stream error carrying the bridge verdict', async () => {
		setFlags({ BAILEYS_HYBRID_COMPRESSION: '1' })
		const adapter = createDecompressorStreamHybrid('zlib')
		if (!adapter) {
			throw new Error('adapter unavailable with the compression flag on')
		}

		await expect(pipeline(Readable.from([Buffer.from('not a zlib stream at all')]), adapter)).rejects.toThrow(
			/COMPRESSION_/
		)
	})
})

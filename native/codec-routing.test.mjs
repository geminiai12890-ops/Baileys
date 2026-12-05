// R-1 tidy-up + into-buffer retrofit: routing tests for the
// size-thresholded hybrid codec. Encode routes to Rust only at/above
// the measured crossover (flattened WBF1 bytes >=
// BAILEYS_HYBRID_CODEC_MIN_BYTES, default 512); decode routes to Rust
// only at/above BAILEYS_HYBRID_CODEC_DECODE_MIN_BYTES, whose default
// keeps decode on the TS codec unless the retrofit measurement moves
// it. Run after `npm run build`:
//   node native/codec-routing.test.mjs
process.env.BAILEYS_HYBRID_CODEC = '1'
import assert from 'node:assert'
import { encodeBinaryNode, decodeBinaryNode } from '../lib/WABinary/index.js'
import {
	encodeBinaryNodeHybrid,
	decodeBinaryNodeHybrid,
	getCodecRoutingStats,
	resetCodecRoutingStats,
	__setEncodeNodeStanzaForTesting
} from '../lib/Hybrid/bridge.js'

assert.equal(typeof getCodecRoutingStats, 'function', 'bridge must export routing stats')
assert.equal(typeof __setEncodeNodeStanzaForTesting, 'function', 'bridge must export the encode test hook')

const payload = (n) => new Uint8Array(n).map((_, i) => i % 251)
const jid = (u) => `${u}@s.whatsapp.net`
const ack = {
	tag: 'ack',
	attrs: { id: '3EB0ABC123', class: 'message', to: jid('6281234567890'), participant: '' }
}
const encChild = (user) => ({
	tag: 'to',
	attrs: { jid: jid(user) },
	content: [{ tag: 'enc', attrs: { v: '2', type: 'pkmsg', mediamsg: '' }, content: payload(208) }]
})
const fanout64 = {
	tag: 'message',
	attrs: { id: '3EB0GRP002', type: 'text', to: '120363012345678@g.us' },
	content: [
		{ tag: 'participants', attrs: {}, content: Array.from({ length: 64 }, (_, i) => encChild(`628100000${String(i).padStart(2, '0')}`)) }
	]
}

// 1. small node -> TS path, byte-identical output
resetCodecRoutingStats()
const ackOut = encodeBinaryNodeHybrid(ack)
assert.ok(ackOut.equals(encodeBinaryNode(ack)), 'small node output must equal TS encode')
let stats = getCodecRoutingStats()
assert.equal(stats.rustEncode, 0, 'small node must not route to Rust')
assert.equal(stats.tsEncode, 1, 'small node must count as TS encode')

// 2. large node -> Rust path, byte-identical output
resetCodecRoutingStats()
const bigOut = encodeBinaryNodeHybrid(fanout64)
assert.ok(bigOut.equals(encodeBinaryNode(fanout64)), 'large node output must equal TS encode')
stats = getCodecRoutingStats()
assert.equal(stats.rustEncode, 1, 'large node must route to Rust')
assert.equal(stats.tsEncode, 0, 'large node must not use TS encode')

// 3. decode stays on the TS path under the default decode threshold
// (MAX_SAFE_INTEGER — the R-1 ruling), even for a large stanza
resetCodecRoutingStats()
const stanza = encodeBinaryNode(fanout64)
const decoded = await decodeBinaryNodeHybrid(stanza)
assert.deepEqual(decoded, await decodeBinaryNode(stanza), 'decode result must equal TS decode')
stats = getCodecRoutingStats()
assert.equal(stats.tsDecode, 1, 'decode must count as TS decode')
assert.equal(stats.rustDecode, 0, 'decode must not route to Rust under the default threshold')
assert.equal(stats.rustEncode, 0, 'decode must not touch the native encoder')

// 3b. decode threshold override 0 -> decode routes to Rust, and the
// decoded tree re-encodes to the exact original stanza bytes
process.env.BAILEYS_HYBRID_CODEC_DECODE_MIN_BYTES = '0'
resetCodecRoutingStats()
const rustDecoded = await decodeBinaryNodeHybrid(stanza)
assert.ok(encodeBinaryNode(rustDecoded).equals(stanza), 'Rust decode must round-trip to the original stanza')
stats = getCodecRoutingStats()
assert.equal(stats.rustDecode, 1, 'decode threshold 0 must route decode to Rust')
assert.equal(stats.tsDecode, 0, 'decode threshold 0 must not use the TS decoder')

// 3c. decode threshold above the stanza size -> decode stays on TS
process.env.BAILEYS_HYBRID_CODEC_DECODE_MIN_BYTES = '999999999'
resetCodecRoutingStats()
await decodeBinaryNodeHybrid(stanza)
stats = getCodecRoutingStats()
assert.equal(stats.tsDecode, 1, 'raised decode threshold must keep decode on TS')
assert.equal(stats.rustDecode, 0)
delete process.env.BAILEYS_HYBRID_CODEC_DECODE_MIN_BYTES

// 4. threshold env override: lowering it routes the small node to Rust
process.env.BAILEYS_HYBRID_CODEC_MIN_BYTES = '10'
resetCodecRoutingStats()
assert.ok(encodeBinaryNodeHybrid(ack).equals(encodeBinaryNode(ack)))
assert.equal(getCodecRoutingStats().rustEncode, 1, 'lowered threshold must route ack to Rust')

// 5. threshold env override: raising it keeps the large node on TS
process.env.BAILEYS_HYBRID_CODEC_MIN_BYTES = '999999999'
resetCodecRoutingStats()
assert.ok(encodeBinaryNodeHybrid(fanout64).equals(encodeBinaryNode(fanout64)))
stats = getCodecRoutingStats()
assert.equal(stats.rustEncode, 0, 'raised threshold must keep fanout-64 on TS')
assert.equal(stats.tsEncode, 1)
delete process.env.BAILEYS_HYBRID_CODEC_MIN_BYTES

// 6. native error on a large node -> TS fallback, still byte-identical
__setEncodeNodeStanzaForTesting(() => {
	throw new Error('injected native failure')
})
resetCodecRoutingStats()
assert.ok(encodeBinaryNodeHybrid(fanout64).equals(encodeBinaryNode(fanout64)), 'fallback output must equal TS encode')
stats = getCodecRoutingStats()
assert.equal(stats.nativeFallbacks, 1, 'native error must count as a fallback')
assert.equal(stats.tsEncode, 1, 'fallback must complete on the TS codec')
__setEncodeNodeStanzaForTesting(null)

// 7. flag off -> everything TS
delete process.env.BAILEYS_HYBRID_CODEC
resetCodecRoutingStats()
assert.ok(encodeBinaryNodeHybrid(fanout64).equals(encodeBinaryNode(fanout64)))
assert.equal(getCodecRoutingStats().rustEncode, 0, 'flag off must never route to Rust')
process.env.BAILEYS_HYBRID_CODEC = '1'

console.log('codec-routing: all assertions passed')

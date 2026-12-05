import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { decodeBinaryNode, encodeBinaryNode, type BinaryNode } from '../WABinary/index.js'

/**
 * Task 1 bridge skeleton between TypeScript and the Rust `ConnectionCore`.
 *
 * Design rules honoured here:
 * - B4/B6: TS holds only an opaque numeric core id, never Rust internals.
 * - Per-module feature flags: a hybrid module is active only when the
 *   native addon is present AND `BAILEYS_HYBRID_<MODULE>=1` is set.
 * - Pure-TS fallback: when either condition fails, callers keep the
 *   existing TypeScript path — `createHybridCore` returns `null`.
 */

type NativeCoreBindings = {
	createCore: () => bigint
	destroyCore: (id: bigint) => boolean
	coreCount: () => number
	ping: (id: bigint, data: Buffer) => Buffer
	testPanic: (id: bigint) => void
	encodeNodeStanza?: (flat: Buffer) => Buffer
	decodeNodeStanza?: (stanza: Buffer) => Buffer
}

let cachedNative: NativeCoreBindings | null | undefined

const loadNative = (): NativeCoreBindings | null => {
	if (cachedNative !== undefined) {
		return cachedNative
	}

	try {
		const require = createRequire(import.meta.url)
		// lib/Hybrid/bridge.js -> <repo>/native/index.node
		const nativePath = join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'native', 'index.node')
		cachedNative = require(nativePath) as NativeCoreBindings
	} catch {
		cachedNative = null
	}

	return cachedNative
}

/** Whether the native addon is built and loadable at all. */
export const isNativeAvailable = (): boolean => loadNative() !== null

/**
 * Whether one hybrid module (e.g. 'codec', 'noise', 'signal') is enabled:
 * native present and its `BAILEYS_HYBRID_<MODULE>` flag set to '1'.
 * Default for every module is off.
 */
export const isHybridEnabled = (module: string): boolean => {
	if (!isNativeAvailable()) {
		return false
	}

	return process.env[`BAILEYS_HYBRID_${module.toUpperCase()}`] === '1'
}

/** Opaque handle to a Rust ConnectionCore. `null` means: use the TS path. */
export type HybridCoreHandle = {
	readonly coreId: bigint
	ping: (data: Buffer) => Buffer
	destroy: () => boolean
}

/**
 * Create a ConnectionCore for a module, or return `null` when the module's
 * flag is off or native is unavailable (pure-TS fallback, B-adjacent flag
 * rule from Task 1).
 */
export const createHybridCore = (module: string): HybridCoreHandle | null => {
	if (!isHybridEnabled(module)) {
		return null
	}

	const native = loadNative()!
	const coreId = native.createCore()
	return {
		coreId,
		ping: (data: Buffer) => native.ping(coreId, data),
		destroy: () => native.destroyCore(coreId)
	}
}

/** Test-only: lets the smoke test prove a Rust panic cannot kill Node. */
export const __testNativePanic = (coreId: bigint): void => {
	loadNative()!.testPanic(coreId)
}

// ---------------------------------------------------------------------------
// R-1: WABinary codec over the WBF1 flat format.
//
// One crossing per stanza (B1): the whole BinaryNode tree is serialized
// into ONE flat buffer here, and the Rust codec consumes/produces that
// same layout — no per-field marshaling. Layout (all integers big-endian):
//   magic 'WBF1'
//   node := u8 contentKind (0 none, 1 string, 2 bytes, 3 children)
//           str tag, u32 attrCount, (str key, str value)*
//           content := str | (u32 len + raw bytes) | (u32 childCount + node*)
//   str  := u32 byteLen + utf8 bytes
// ---------------------------------------------------------------------------

const FLAT_MAGIC = Buffer.from('WBF1')

const validAttrs = (n: BinaryNode): [string, string][] => {
	// Mirror the TS encoder's attr filter (undefined/null dropped).
	const entries = Object.entries(n.attrs || {}).filter(([, v]) => typeof v !== 'undefined' && v !== null)
	for (const [, v] of entries) {
		if (typeof v !== 'string') {
			throw new TypeError('flattenNode: attr values must be strings (BinaryNode contract)')
		}
	}

	return entries as [string, string][]
}

const contentKind = (n: BinaryNode): 0 | 1 | 2 | 3 => {
	const content = n.content
	return typeof content === 'undefined' ? 0 : typeof content === 'string' ? 1 : content instanceof Uint8Array ? 2 : 3
}

/** Serialize a BinaryNode tree into the WBF1 flat format. */
export const flattenNode = (node: BinaryNode): Buffer => {
	// Single pass into a growable buffer (doubling from 16 KB). The first
	// R-1 implementation allocated a Buffer per string (flattening became
	// the bridge bottleneck); the second measured the tree in a separate
	// pass (still ~2 walks). One walk, one allocation for typical stanza
	// sizes, is the fastest of the three.
	let buf = Buffer.allocUnsafe(16 * 1024)
	let pos = 0
	const ensure = (n: number) => {
		if (pos + n > buf.length) {
			const bigger = Buffer.allocUnsafe(Math.max(buf.length * 2, pos + n))
			buf.copy(bigger, 0, 0, pos)
			buf = bigger
		}
	}
	const writeU32 = (v: number) => {
		ensure(4)
		buf.writeUInt32BE(v, pos)
		pos += 4
	}
	const writeStr = (s: string) => {
		const len = Buffer.byteLength(s, 'utf-8')
		writeU32(len)
		ensure(len)
		pos += buf.write(s, pos, 'utf-8')
	}

	ensure(FLAT_MAGIC.length)
	FLAT_MAGIC.copy(buf, pos)
	pos += FLAT_MAGIC.length
	const writeNode = (n: BinaryNode): void => {
		const kind = contentKind(n)
		ensure(1)
		buf[pos++] = kind
		writeStr(n.tag)
		const attrs = validAttrs(n)
		writeU32(attrs.length)
		for (const [k, v] of attrs) {
			writeStr(k)
			writeStr(v)
		}

		if (kind === 1) {
			writeStr(n.content as string)
		} else if (kind === 2) {
			const bytes = n.content as Uint8Array
			writeU32(bytes.length)
			ensure(bytes.length)
			buf.set(bytes, pos)
			pos += bytes.length
		} else if (kind === 3) {
			const children = n.content as BinaryNode[]
			writeU32(children.length)
			for (const child of children) {
				writeNode(child)
			}
		}
	}

	writeNode(node)
	return buf.subarray(0, pos)
}

/** Rebuild a BinaryNode tree from the WBF1 flat format. */
export const unflattenNode = (buf: Buffer): BinaryNode => {
	if (buf.length < 4 || !buf.subarray(0, 4).equals(FLAT_MAGIC)) {
		throw new Error('unflattenNode: missing WBF1 magic')
	}

	let pos = 4
	const readU32 = (): number => {
		// Manual shifts: readUInt32BE per string was a measurable cost in
		// the R-1 unflatten profile.
		const v = ((buf[pos]! << 24) | (buf[pos + 1]! << 16) | (buf[pos + 2]! << 8) | buf[pos + 3]!) >>> 0
		pos += 4
		return v
	}
	const readStr = (): string => {
		const len = readU32()
		// Decode in place: subarray() would allocate a view per string.
		const s = buf.toString('utf-8', pos, pos + len)
		pos += len
		return s
	}
	const readNode = (): BinaryNode => {
		const kind = buf[pos++]!
		const tag = readStr()
		const attrCount = readU32()
		const attrs: BinaryNode['attrs'] = {}
		for (let i = 0; i < attrCount; i++) {
			const k = readStr()
			attrs[k] = readStr()
		}

		let content: BinaryNode['content']
		if (kind === 1) {
			content = readStr()
		} else if (kind === 2) {
			const len = readU32()
			// A view, not a copy — the TS decoder likewise returns slices of
			// its input buffer, so callers must not mutate the result.
			content = buf.subarray(pos, pos + len)
			pos += len
		} else if (kind === 3) {
			const count = readU32()
			content = Array.from({ length: count }, () => readNode())
		}

		return { tag, attrs, content }
	}

	return readNode()
}

/**
 * Encode crossover, measured in the R-1 tidy-up (bench/codec-bench-
 * crossover.mjs, median of 3, same methodology as Task 0): below ~500
 * flattened WBF1 bytes the fixed bridge cost (flatten + napi crossing)
 * outweighs the Rust codec — ack (113 flat B) ran at 0.37x TS, text-1to1
 * (349 flat B) at 0.80x, fanout-1 (434 flat B) at 0.98x. Every measured
 * workload at or above 653 flat bytes won by at least 1.35x. The default
 * threshold sits between those bands, at 512 flat bytes; override with
 * `BAILEYS_HYBRID_CODEC_MIN_BYTES` (compared against the estimated
 * flattened length from `estimatedFlatLength` — the encoded size itself
 * would require running the TS encoder first, defeating the decision).
 */
export const DEFAULT_CODEC_MIN_BYTES = 512

export const getCodecMinBytes = (): number => {
	const raw = process.env.BAILEYS_HYBRID_CODEC_MIN_BYTES
	if (raw === undefined) {
		return DEFAULT_CODEC_MIN_BYTES
	}

	const parsed = Number.parseInt(raw, 10)
	return Number.isFinite(parsed) && parsed >= 0 ? parsed : DEFAULT_CODEC_MIN_BYTES
}

export type CodecRoutingStats = {
	rustEncode: number
	tsEncode: number
	tsDecode: number
	nativeFallbacks: number
}

const codecStats: CodecRoutingStats = { rustEncode: 0, tsEncode: 0, tsDecode: 0, nativeFallbacks: 0 }

export const getCodecRoutingStats = (): CodecRoutingStats => ({ ...codecStats })

export const resetCodecRoutingStats = (): void => {
	codecStats.rustEncode = 0
	codecStats.tsEncode = 0
	codecStats.tsDecode = 0
	codecStats.nativeFallbacks = 0
}

type EncodeNodeStanzaFn = (flat: Buffer) => Buffer

let encodeOverrideForTesting: EncodeNodeStanzaFn | null = null

/** Test-only: replace the native encode entry point (e.g. with a throwing stub to prove the TS fallback). Pass `null` to restore. */
export const __setEncodeNodeStanzaForTesting = (fn: EncodeNodeStanzaFn | null): void => {
	encodeOverrideForTesting = fn
}

/**
 * Estimated WBF1 flattened length of a node tree, computed by summation
 * only (no buffer writes, no copies, no per-string allocation). The
 * routing decision must not flatten first: the first threshold
 * implementation did, and small stanzas then paid flatten + TS encode
 * (ack dropped to ~101k ops/s vs 181k pure TS). String sizes use the
 * UTF-16 length, which equals the UTF-8 byte length for the ASCII that
 * dominates stanza tags, attr keys and JIDs; for non-ASCII strings it
 * underestimates, which can only route a borderline node to the TS
 * codec — a performance miss, never a correctness issue, since both
 * paths produce identical bytes (parity-proven).
 */
const estimatedFlatLength = (node: BinaryNode): number => {
	const nodeLen = (n: BinaryNode): number => {
		let len = 1 + 4 + n.tag.length + 4
		const attrs = n.attrs || {}
		for (const k in attrs) {
			const v = attrs[k]
			if (typeof v === 'string') {
				len += 8 + k.length + v.length
			}
		}

		const content = n.content
		if (typeof content === 'string') {
			len += 4 + content.length
		} else if (content instanceof Uint8Array) {
			len += 4 + content.length
		} else if (Array.isArray(content)) {
			len += 4
			for (const child of content) {
				len += nodeLen(child)
			}
		}

		return len
	}

	return FLAT_MAGIC.length + nodeLen(node)
}

/**
 * Encode a node through Rust when `BAILEYS_HYBRID_CODEC=1` AND the
 * node's flattened length is at least `getCodecMinBytes()` bytes,
 * falling back to the pure-TS codec when the module is off, the node
 * is below the threshold, the native addon is missing, or the native
 * call fails for any reason.
 */
export const encodeBinaryNodeHybrid = (node: BinaryNode): Buffer => {
	// Hot path: read the flag directly instead of going through
	// isHybridEnabled('codec'), whose per-call string building
	// (`BAILEYS_HYBRID_${module.toUpperCase()}`) costs measurable time
	// on tiny stanzas. Semantics are identical.
	if (process.env.BAILEYS_HYBRID_CODEC === '1' && isNativeAvailable()) {
		const native = loadNative()
		const encodeFn = encodeOverrideForTesting ?? native?.encodeNodeStanza
		if (encodeFn) {
			try {
				if (estimatedFlatLength(node) >= getCodecMinBytes()) {
					const out = Buffer.from(encodeFn(flattenNode(node)))
					codecStats.rustEncode++
					return out
				}
			} catch {
				codecStats.nativeFallbacks++
				// fall through to the TS codec
			}
		}
	}

	codecStats.tsEncode++
	return encodeBinaryNode(node)
}

/**
 * Decode is deliberately NOT routed through the bridge (R-1 tidy-up
 * ruling): native-only decode is on par with TS (8,220 vs 7,929 ops/s
 * on fanout-64), but the WBF1 flat transit forces a second tree walk in
 * `unflattenNode`, which made bridge decode slower than TS at every
 * measured size (0.23–0.39x). Decode stays on the TS codec until that
 * transit cost is solved; the native decoder remains available for the
 * parity harness.
 */
export const decodeBinaryNodeHybrid = async (stanza: Buffer): Promise<BinaryNode> => {
	codecStats.tsDecode++
	return decodeBinaryNode(stanza)
}

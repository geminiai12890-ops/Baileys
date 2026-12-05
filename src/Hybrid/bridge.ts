import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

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

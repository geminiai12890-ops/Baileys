//! Task 1 skeleton: opaque `ConnectionCore` lifecycle for the hybrid bridge.
//!
//! Rules enforced here (design boundary rules B5/B6):
//! - TS only ever holds an opaque `u64` core id, never a pointer or struct.
//! - Every entry point runs inside `catch_unwind`; a Rust panic is returned
//!   as a structured error (`PANIC: <message>`), never propagated into Node.
//! - Errors are codes, not panics: `CORE_NOT_FOUND`, `PANIC`.

mod codec;
mod noise;
mod proto;
mod protoschema;
mod signal;
mod tokens;

use napi::bindgen_prelude::{BigInt, Buffer, Error, Result};
use napi_derive::napi;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

struct ConnectionCore {
    id: u64,
    noise: Option<noise::NoiseState>,
    signal: Option<signal::SignalState>,
    /// Output of a stateful noise op whose caller buffer was too small
    /// (see `noise_into`). Stateful ops cannot be re-run for sizing —
    /// their counters advance — so the result is stashed here and the
    /// retry serves it verbatim.
    pending: Option<PendingOutput>,
}

struct PendingOutput {
    kind: u8,
    data: Vec<u8>,
}

fn registry() -> &'static Mutex<HashMap<u64, ConnectionCore>> {
    static REGISTRY: OnceLock<Mutex<HashMap<u64, ConnectionCore>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::SeqCst)
}

fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<u64, ConnectionCore>> {
    // A poisoned mutex must not take the bridge down with it.
    registry().lock().unwrap_or_else(|e| e.into_inner())
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Run `f` and convert any panic into a structured `PANIC:` error (B5).
fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => Err(Error::from_reason(format!(
            "PANIC: {}",
            panic_message(&*payload)
        ))),
    }
}

#[napi]
pub fn create_core() -> Result<u64> {
    guard(|| {
        let id = next_id();
        lock_registry().insert(
            id,
            ConnectionCore {
                id,
                noise: None,
                signal: None,
                pending: None,
            },
        );
        Ok(id)
    })
}

#[napi]
pub fn destroy_core(id: BigInt) -> Result<bool> {
    let id = id.get_u64().1;
    guard(move || Ok(lock_registry().remove(&id).is_some()))
}

#[napi]
pub fn core_count() -> Result<u32> {
    guard(|| Ok(lock_registry().len() as u32))
}

/// Round-trip a flat buffer unchanged (B1: one crossing, one flat buffer).
#[napi]
pub fn ping(id: BigInt, data: Buffer) -> Result<Buffer> {
    let id = id.get_u64().1;
    guard(move || {
        let cores = lock_registry();
        match cores.get(&id) {
            Some(core) if core.id == id => Ok(data),
            _ => Err(Error::from_reason(format!(
                "CORE_NOT_FOUND: no live core with id {id}"
            ))),
        }
    })
}

/// R-1 (retrofitted to the R-3 into-pattern): encode one stanza from
/// its WBF1 flat description into a caller-provided output buffer;
/// returns the bytes written, or 0 when `out` is too small (the caller
/// then asks `encode_node_stanza_size` and retries once). Stateless —
/// no core handle needed.
///
/// History: this export originally returned the Vec as a bindgen
/// `Uint8Array` (the by-value `Buffer::from(Vec)` return leaked, see
/// the Phase 2 log). R-3 then measured that ANY Vec return through
/// napi costs ~3 us/KB in conversion, while writing into a
/// caller-provided Buffer costs ~3 us total at 64 KB — so the
/// Vec-returning exports were removed and every byte-producing export
/// now follows the into-pattern.
#[napi]
pub fn encode_node_stanza_into(flat: Buffer, out: Buffer) -> Result<u32> {
    guard(move || {
        let stanza = codec::encode_node_stanza(&flat).map_err(Error::from_reason)?;
        if stanza.len() > out.len() {
            return Ok(0);
        }
        let mut out = out;
        out[..stanza.len()].copy_from_slice(&stanza);
        Ok(stanza.len() as u32)
    })
}

#[napi]
pub fn encode_node_stanza_size(flat: Buffer) -> Result<u32> {
    guard(move || {
        codec::encode_node_stanza(&flat)
            .map(|stanza| stanza.len() as u32)
            .map_err(Error::from_reason)
    })
}

/// R-1: decode one stanza (leading prefix byte included) into its WBF1
/// flat description in a caller-provided output buffer (same contract
/// as `encode_node_stanza_into`).
#[napi]
pub fn decode_node_stanza_into(stanza: Buffer, out: Buffer) -> Result<u32> {
    guard(move || {
        let flat = codec::decode_node_stanza(&stanza).map_err(Error::from_reason)?;
        if flat.len() > out.len() {
            return Ok(0);
        }
        let mut out = out;
        out[..flat.len()].copy_from_slice(&flat);
        Ok(flat.len() as u32)
    })
}

#[napi]
pub fn decode_node_stanza_size(stanza: Buffer) -> Result<u32> {
    guard(move || {
        codec::decode_node_stanza(&stanza)
            .map(|flat| flat.len() as u32)
            .map_err(Error::from_reason)
    })
}

/// Test-only export: deliberately panics so the smoke test can prove the
/// panic is caught and the Node process survives.
#[napi]
pub fn test_panic(_id: BigInt) -> Result<()> {
    guard(|| panic!("deliberate test panic"))
}

// ---------------------------------------------------------------------------
// R-2: Noise handshake + framing. All state lives inside the core (B2);
// every call crosses once with flat buffers (B1); errors are structured
// strings (B5) — certificate failures carry the exact TS messages.
// ---------------------------------------------------------------------------

fn with_noise<T>(id: u64, f: impl FnOnce(&mut noise::NoiseState) -> Result<T>) -> Result<T> {
    let mut cores = lock_registry();
    match cores.get_mut(&id) {
        Some(core) => match &mut core.noise {
            Some(state) => f(state),
            None => Err(Error::from_reason(format!(
                "NOISE_NOT_INITIALIZED: core {id} has no noise state"
            ))),
        },
        None => Err(Error::from_reason(format!(
            "CORE_NOT_FOUND: no live core with id {id}"
        ))),
    }
}

fn opt_bytes(b: &Option<Buffer>) -> Option<&[u8]> {
    b.as_ref().map(|b| &b[..])
}

#[napi]
pub fn noise_init(
    id: BigInt,
    ephemeral_private: Buffer,
    ephemeral_public: Buffer,
    noise_header: Buffer,
    routing_info: Option<Buffer>,
    cert_root_public: Option<Buffer>,
    cert_root_serial: Option<u32>,
) -> Result<bool> {
    let id = id.get_u64().1;
    guard(move || {
        let mut cores = lock_registry();
        match cores.get_mut(&id) {
            Some(core) => {
                core.noise = Some(noise::NoiseState::new(
                    &ephemeral_private,
                    &ephemeral_public,
                    &noise_header,
                    opt_bytes(&routing_info),
                    opt_bytes(&cert_root_public),
                    cert_root_serial,
                ));
                Ok(true)
            }
            None => Err(Error::from_reason(format!(
                "CORE_NOT_FOUND: no live core with id {id}"
            ))),
        }
    })
}

#[napi]
pub fn noise_authenticate(id: BigInt, data: Buffer) -> Result<bool> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            state.authenticate(&data);
            Ok(true)
        })
    })
}

#[napi]
pub fn noise_mix_into_key(id: BigInt, data: Buffer) -> Result<bool> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            state.mix_into_key(&data);
            Ok(true)
        })
    })
}

#[napi]
pub fn noise_finish_init(id: BigInt) -> Result<bool> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            state.finish_init();
            Ok(true)
        })
    })
}

// ---------------------------------------------------------------------------
// R-2 byte-producing ops, retrofitted to the R-3 into-pattern: results
// are written into a caller-provided buffer; the return value is the
// bytes written, or 0 when the buffer was too small.
//
// One adaptation versus the stateless R-3 contract: a noise op cannot
// be re-run to measure its output size — encrypt/decrypt/handshake
// advance counters and transcript state, so a second run would produce
// different bytes (or fail). When the buffer is too small, the op
// therefore runs ONCE and its result is stashed in the core
// (`ConnectionCore.pending`); `noise_pending_size` reports the exact
// length and the retry of the same *Into export serves the stash
// verbatim (its input arguments are ignored on the retry). Calling a
// different byte-producing op while a stash is pending is a structured
// `NOISE_PENDING_MISMATCH` error, never a silent overwrite.
// ---------------------------------------------------------------------------

const PENDING_HANDSHAKE: u8 = 1;
const PENDING_ENCRYPT: u8 = 2;
const PENDING_DECRYPT: u8 = 3;
const PENDING_ENCODE_FRAME: u8 = 4;
const PENDING_FEED_BYTES: u8 = 5;

fn pending_kind_name(kind: u8) -> &'static str {
    match kind {
        PENDING_HANDSHAKE => "processHandshake",
        PENDING_ENCRYPT => "encrypt",
        PENDING_DECRYPT => "decrypt",
        PENDING_ENCODE_FRAME => "encodeFrame",
        PENDING_FEED_BYTES => "feedBytes",
        PENDING_SIGNAL => "signalCall",
        _ => "unknown",
    }
}

fn noise_into(
    id: u64,
    kind: u8,
    out: &mut [u8],
    produce: impl FnOnce(&mut noise::NoiseState) -> std::result::Result<Vec<u8>, String>,
) -> Result<u32> {
    let mut cores = lock_registry();
    let core = match cores.get_mut(&id) {
        Some(core) => core,
        None => {
            return Err(Error::from_reason(format!(
                "CORE_NOT_FOUND: no live core with id {id}"
            )))
        }
    };
    if let Some((pending_kind, pending_len)) = core.pending.as_ref().map(|p| (p.kind, p.data.len())) {
        if pending_kind != kind {
            return Err(Error::from_reason(format!(
                "NOISE_PENDING_MISMATCH: core {id} holds {pending_len} bytes of unconsumed {} output; \
                 drain it (noisePendingSize + retry of that op) before calling {}",
                pending_kind_name(pending_kind),
                pending_kind_name(kind)
            )));
        }
        if out.len() < pending_len {
            return Ok(0);
        }
        let pending = core.pending.take().expect("pending checked above");
        out[..pending.data.len()].copy_from_slice(&pending.data);
        return Ok(pending.data.len() as u32);
    }
    let state = match &mut core.noise {
        Some(state) => state,
        None => {
            return Err(Error::from_reason(format!(
                "NOISE_NOT_INITIALIZED: core {id} has no noise state"
            )))
        }
    };
    let data = produce(state).map_err(Error::from_reason)?;
    if out.len() < data.len() {
        core.pending = Some(PendingOutput { kind, data });
        return Ok(0);
    }
    out[..data.len()].copy_from_slice(&data);
    Ok(data.len() as u32)
}

/// Exact byte length of the output stashed by a too-small *Into call
/// on this core, or 0 when nothing is pending.
#[napi]
pub fn noise_pending_size(id: BigInt) -> Result<u32> {
    let id = id.get_u64().1;
    guard(move || {
        let cores = lock_registry();
        match cores.get(&id) {
            Some(core) => Ok(core.pending.as_ref().map_or(0, |p| p.data.len() as u32)),
            None => Err(Error::from_reason(format!(
                "CORE_NOT_FOUND: no live core with id {id}"
            ))),
        }
    })
}

#[napi]
pub fn noise_process_handshake_into(
    id: BigInt,
    server_ephemeral: Buffer,
    server_static: Buffer,
    server_payload: Buffer,
    noise_private: Buffer,
    noise_public: Buffer,
    out: Buffer,
) -> Result<u32> {
    let id = id.get_u64().1;
    guard(move || {
        let mut out = out;
        noise_into(id, PENDING_HANDSHAKE, &mut out, |state| {
            state.process_handshake(&server_ephemeral, &server_static, &server_payload, &noise_private, &noise_public)
        })
    })
}

#[napi]
pub fn noise_encrypt_into(id: BigInt, data: Buffer, out: Buffer) -> Result<u32> {
    let id = id.get_u64().1;
    guard(move || {
        let mut out = out;
        noise_into(id, PENDING_ENCRYPT, &mut out, |state| state.encrypt(&data))
    })
}

#[napi]
pub fn noise_decrypt_into(id: BigInt, data: Buffer, out: Buffer) -> Result<u32> {
    let id = id.get_u64().1;
    guard(move || {
        let mut out = out;
        noise_into(id, PENDING_DECRYPT, &mut out, |state| state.decrypt(&data))
    })
}

#[napi]
pub fn noise_encode_frame_into(id: BigInt, data: Buffer, out: Buffer) -> Result<u32> {
    let id = id.get_u64().1;
    guard(move || {
        let mut out = out;
        noise_into(id, PENDING_ENCODE_FRAME, &mut out, |state| state.encode_frame(&data))
    })
}

/// Feed raw socket bytes; writes one flat buffer into `out`:
/// `u32be frameCount + (u32be len + frame bytes)*` — the bridge splits
/// it into the frame list (one crossing per chunk, B1).
#[napi]
pub fn noise_feed_bytes_into(id: BigInt, chunk: Buffer, out: Buffer) -> Result<u32> {
    let id = id.get_u64().1;
    guard(move || {
        let mut out = out;
        noise_into(id, PENDING_FEED_BYTES, &mut out, |state| {
            let frames = state.feed_bytes(&chunk)?;
            let total: usize = 4 + frames.iter().map(|f| 4 + f.len()).sum::<usize>();
            let mut packed = Vec::with_capacity(total);
            packed.extend_from_slice(&(frames.len() as u32).to_be_bytes());
            for frame in &frames {
                packed.extend_from_slice(&(frame.len() as u32).to_be_bytes());
                packed.extend_from_slice(frame);
            }
            Ok(packed)
        })
    })
}

/// R-3: encode one WAProto message from its WPF1 flat description
/// (see native/src/proto.rs) into a caller-provided output buffer;
/// returns the number of bytes written, or 0 when `out` is too small
/// (the caller then asks `proto_encode_size` and retries once).
///
/// Why not return a Vec like the other modules: measured in this phase,
/// napi 2's Vec->Uint8Array/Buffer return conversion costs ~3 us/KB
/// (~185 us for 64 KB, 5.4k ops/s for a pure echo), while writing into
/// a caller-provided Buffer costs ~3 us total for 64 KB (323k ops/s).
/// The in-Rust Vec is copied into `out` with a plain memcpy.
#[napi]
pub fn proto_encode_into(flat: Buffer, out: Buffer) -> Result<u32> {
    guard(move || {
        let wire = proto::encode_message(&flat).map_err(Error::from_reason)?;
        if wire.len() > out.len() {
            return Ok(0);
        }
        let mut out = out;
        out[..wire.len()].copy_from_slice(&wire);
        Ok(wire.len() as u32)
    })
}

#[napi]
pub fn proto_encode_size(flat: Buffer) -> Result<u32> {
    guard(move || {
        proto::encode_message(&flat)
            .map(|wire| wire.len() as u32)
            .map_err(Error::from_reason)
    })
}

/// R-3: decode one WAProto message into its WPF1 flat description in a
/// caller-provided output buffer (same contract as proto_encode_into).
/// Unknown fields are carried losslessly as class-6 entries
/// (protobufjs drops them; the Rust path preserves).
#[napi]
pub fn proto_decode_into(type_name: String, wire: Buffer, out: Buffer) -> Result<u32> {
    guard(move || {
        let flat = proto::decode_message(&type_name, &wire).map_err(Error::from_reason)?;
        if flat.len() > out.len() {
            return Ok(0);
        }
        let mut out = out;
        out[..flat.len()].copy_from_slice(&flat);
        Ok(flat.len() as u32)
    })
}

#[napi]
pub fn proto_decode_size(type_name: String, wire: Buffer) -> Result<u32> {
    guard(move || {
        proto::decode_message(&type_name, &wire)
            .map(|flat| flat.len() as u32)
            .map_err(Error::from_reason)
    })
}

// ---------------------------------------------------------------------------
// R-4: Signal protocol + LID. One generic entry point: an op name, a
// JSON header buffer and a raw data buffer cross once (B1); the answer
// is an envelope (u32be header length + header JSON + raw bytes) written
// into the caller's buffer (into-pattern). Signal ops are stateful and
// cannot be re-run for sizing, so a too-small buffer stashes the
// result in the core exactly like the noise ops: `noise_pending_size`
// reports its length and the retry of `signal_call_into` serves it
// verbatim. All state lives in the core (B2); persistence leaves only
// through the export/ack mutation-batch ops (B3).
// ---------------------------------------------------------------------------

const PENDING_SIGNAL: u8 = 6;

#[napi]
pub fn signal_call_into(
    id: BigInt,
    op: String,
    header: Buffer,
    data: Buffer,
    out: Buffer,
) -> Result<u32> {
    let id = id.get_u64().1;
    guard(move || {
        let mut out = out;
        let mut cores = lock_registry();
        let core = match cores.get_mut(&id) {
            Some(core) => core,
            None => {
                return Err(Error::from_reason(format!(
                    "CORE_NOT_FOUND: no live core with id {id}"
                )))
            }
        };
        if let Some(pending) = &core.pending {
            if pending.kind != PENDING_SIGNAL {
                return Err(Error::from_reason(format!(
                    "SIGNAL_PENDING_MISMATCH: core {id} holds unconsumed {} output; drain it first",
                    pending_kind_name(pending.kind)
                )));
            }
            if out.len() < pending.data.len() {
                return Ok(0);
            }
            let pending = core.pending.take().expect("pending checked above");
            out[..pending.data.len()].copy_from_slice(&pending.data);
            return Ok(pending.data.len() as u32);
        }
        let header_json: serde_json::Value =
            serde_json::from_slice(&header).map_err(|e| {
                Error::from_reason(format!("SIGNAL_BAD_INPUT: header is not valid JSON: {e}"))
            })?;
        let state = core
            .signal
            .get_or_insert_with(signal::SignalState::new);
        let output = signal::signal_call(state, &op, &header_json, &data)
            .map_err(Error::from_reason)?;
        let header_bytes = serde_json::to_vec(&output.header).map_err(|e| {
            Error::from_reason(format!("SIGNAL_INTERNAL: header encode: {e}"))
        })?;
        let total = 4 + header_bytes.len() + output.data.len();
        let mut envelope = Vec::with_capacity(total);
        envelope.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
        envelope.extend_from_slice(&header_bytes);
        envelope.extend_from_slice(&output.data);
        if out.len() < envelope.len() {
            core.pending = Some(PendingOutput {
                kind: PENDING_SIGNAL,
                data: envelope,
            });
            return Ok(0);
        }
        out[..envelope.len()].copy_from_slice(&envelope);
        Ok(envelope.len() as u32)
    })
}

/// Stateless certificate-chain verification (7.0.2 semantics, exact TS
/// error strings). Returns `true` on success, throws on any failure.
#[napi]
pub fn noise_verify_cert_chain(
    cert_chain: Buffer,
    server_static: Buffer,
    root_public: Option<Buffer>,
    root_serial: Option<u32>,
) -> Result<bool> {
    guard(move || {
        noise::verify_cert_chain(&cert_chain, &server_static, opt_bytes(&root_public), root_serial)
            .map(|_| true)
            .map_err(Error::from_reason)
    })
}


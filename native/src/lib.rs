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
mod tokens;

use napi::bindgen_prelude::{BigInt, Buffer, Error, Result, Uint8Array};
use napi_derive::napi;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

struct ConnectionCore {
    id: u64,
    noise: Option<noise::NoiseState>,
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
        lock_registry().insert(id, ConnectionCore { id, noise: None });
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

/// R-1: encode one stanza from its WBF1 flat description (B1: one flat
/// buffer in, one flat buffer out). Stateless — no core handle needed.
///
/// The result is returned as a bindgen `Uint8Array`, NOT as
/// `Buffer::from(Vec<u8>)`: in napi 2 the by-value `Buffer` return path
/// leaks the Vec's allocation on every call (measured: ~24 MB RSS per
/// 1k fanout-64 decodes, linear and GC-proof). The bindgen Uint8Array
/// conversion attaches a finalizer that reconstructs and drops the Vec,
/// so V8 reclaims the memory. The TS bridge wraps it with `Buffer.from`.
#[napi]
pub fn encode_node_stanza(flat: Buffer) -> Result<napi::bindgen_prelude::Uint8Array> {
    guard(move || {
        codec::encode_node_stanza(&flat)
            .map(napi::bindgen_prelude::Uint8Array::from)
            .map_err(Error::from_reason)
    })
}

/// R-1: decode one stanza (leading prefix byte included) into its WBF1
/// flat description for the TS side to unflatten.
#[napi]
pub fn decode_node_stanza(stanza: Buffer) -> Result<napi::bindgen_prelude::Uint8Array> {
    guard(move || {
        codec::decode_node_stanza(&stanza)
            .map(napi::bindgen_prelude::Uint8Array::from)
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
pub fn noise_process_handshake(
    id: BigInt,
    server_ephemeral: Buffer,
    server_static: Buffer,
    server_payload: Buffer,
    noise_private: Buffer,
    noise_public: Buffer,
) -> Result<Uint8Array> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            state
                .process_handshake(&server_ephemeral, &server_static, &server_payload, &noise_private, &noise_public)
                .map(Uint8Array::from)
                .map_err(Error::from_reason)
        })
    })
}

#[napi]
pub fn noise_encrypt(id: BigInt, data: Buffer) -> Result<Uint8Array> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            state.encrypt(&data).map(Uint8Array::from).map_err(Error::from_reason)
        })
    })
}

#[napi]
pub fn noise_decrypt(id: BigInt, data: Buffer) -> Result<Uint8Array> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            state.decrypt(&data).map(Uint8Array::from).map_err(Error::from_reason)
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

#[napi]
pub fn noise_encode_frame(id: BigInt, data: Buffer) -> Result<Uint8Array> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            state.encode_frame(&data).map(Uint8Array::from).map_err(Error::from_reason)
        })
    })
}

/// Feed raw socket bytes; returns one flat buffer:
/// `u32be frameCount + (u32be len + frame bytes)*` — the bridge splits
/// it into the frame list (one crossing per chunk, B1).
#[napi]
pub fn noise_feed_bytes(id: BigInt, chunk: Buffer) -> Result<Uint8Array> {
    let id = id.get_u64().1;
    guard(move || {
        with_noise(id, |state| {
            let frames = state.feed_bytes(&chunk).map_err(Error::from_reason)?;
            let total: usize = 4 + frames.iter().map(|f| 4 + f.len()).sum::<usize>();
            let mut out = Vec::with_capacity(total);
            out.extend_from_slice(&(frames.len() as u32).to_be_bytes());
            for frame in &frames {
                out.extend_from_slice(&(frame.len() as u32).to_be_bytes());
                out.extend_from_slice(frame);
            }
            Ok(Uint8Array::from(out))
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


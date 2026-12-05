//! Task 1 skeleton: opaque `ConnectionCore` lifecycle for the hybrid bridge.
//!
//! Rules enforced here (design boundary rules B5/B6):
//! - TS only ever holds an opaque `u64` core id, never a pointer or struct.
//! - Every entry point runs inside `catch_unwind`; a Rust panic is returned
//!   as a structured error (`PANIC: <message>`), never propagated into Node.
//! - Errors are codes, not panics: `CORE_NOT_FOUND`, `PANIC`.

use napi::bindgen_prelude::{BigInt, Buffer, Error, Result};
use napi_derive::napi;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

struct ConnectionCore {
    id: u64,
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
        lock_registry().insert(id, ConnectionCore { id });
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

/// Test-only export: deliberately panics so the smoke test can prove the
/// panic is caught and the Node process survives.
#[napi]
pub fn test_panic(_id: BigInt) -> Result<()> {
    guard(|| panic!("deliberate test panic"))
}

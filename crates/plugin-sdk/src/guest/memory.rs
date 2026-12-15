//! All incoming pointers are keys into guest-owned allocations. Never dereference
//! a caller-supplied address or construct a Vec from an untrusted length.

use std::{cell::RefCell, collections::BTreeMap};

use agistack_plugin_abi::PluginError;
use serde::{de::DeserializeOwned, Serialize};

const MAX_BUFFER: usize = 16 * 1024 * 1024;
const MAX_LIVE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct Buffers {
    live: BTreeMap<u32, (u64, Box<[u8]>)>,
    bytes: usize,
    serial: u64,
}

thread_local! {
    static BUFFERS: RefCell<Buffers> = RefCell::default();
}

impl Buffers {
    fn store(&mut self, mut bytes: Box<[u8]>) -> u32 {
        let ptr = bytes.as_mut_ptr() as usize as u32;
        if ptr == 0
            || bytes.is_empty()
            || bytes.len() > MAX_BUFFER
            || self.bytes + bytes.len() > MAX_LIVE_BYTES
            || self.live.contains_key(&ptr)
        {
            return 0;
        }
        self.serial += 1;
        self.bytes += bytes.len();
        self.live.insert(ptr, (self.serial, bytes));
        ptr
    }

    fn take(&mut self, ptr: u32, size: u32, after: u64) -> Option<Box<[u8]>> {
        let (serial, bytes) = self.live.get(&ptr)?;
        if *serial <= after || bytes.len() != size as usize {
            return None;
        }
        let (_, bytes) = self.live.remove(&ptr)?;
        self.bytes -= bytes.len();
        Some(bytes)
    }
}

pub fn allocate(size: u32) -> u32 {
    let size = size as usize;
    BUFFERS.with_borrow_mut(|buffers| {
        let mut bytes = Vec::new();
        if size == 0
            || size > MAX_BUFFER
            || buffers.bytes + size > MAX_LIVE_BYTES
            || bytes.try_reserve_exact(size).is_err()
        {
            return 0;
        }
        bytes.resize(size, 0);
        buffers.store(bytes.into_boxed_slice())
    })
}

pub fn deallocate(ptr: u32, size: u32) {
    BUFFERS.with_borrow_mut(|buffers| {
        buffers.take(ptr, size, 0);
    });
}

pub(super) fn encode(value: &impl Serialize) -> u64 {
    let Ok(bytes) = serde_json::to_vec(value) else {
        return 0;
    };
    let len = bytes.len();
    let ptr = BUFFERS.with_borrow_mut(|buffers| buffers.store(bytes.into_boxed_slice()));
    if ptr == 0 {
        return 0;
    }
    (u64::from(ptr) << 32) | len as u64
}

pub(super) fn decode<T: DeserializeOwned>(ptr: u32, len: u32) -> Result<T, PluginError> {
    BUFFERS.with_borrow(|buffers| {
        let (_, bytes) = buffers
            .live
            .get(&ptr)
            .filter(|(_, bytes)| bytes.len() == len as usize)
            .ok_or_else(|| PluginError::new("invalid_buffer", "unrecognized guest buffer"))?;
        serde_json::from_slice(bytes)
            .map_err(|_| PluginError::new("invalid_input", "invalid guest request"))
    })
}

/// The host must allocate its reply inside the callback. In particular it
/// cannot return an active invoke input and have the guest free it for it.
#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn host_response(call: impl FnOnce() -> u64) -> Result<serde_json::Value, PluginError> {
    let before = BUFFERS.with_borrow(|buffers| buffers.serial);
    let reply = call();
    let bytes = BUFFERS
        .with_borrow_mut(|buffers| buffers.take((reply >> 32) as u32, reply as u32, before))
        .ok_or_else(|| PluginError::new("invalid_reply", "invalid host reply buffer"))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| PluginError::new("invalid_reply", "invalid host reply JSON"))?
}

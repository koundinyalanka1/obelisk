//! Process-wide observations for the standalone probe. The guest never
//! reads these and they are independent of save states and worker threads.

#[cfg(feature = "probe")]
use std::{
    collections::BTreeSet,
    sync::{Mutex, OnceLock},
};

#[cfg(feature = "probe")]
type Seen = BTreeSet<(&'static str, u32)>;

#[cfg(feature = "probe")]
static GAPS: OnceLock<Mutex<Seen>> = OnceLock::new();

/// Install once at probe startup, before spawning a graphics worker.
#[cfg(feature = "probe")]
pub fn enable() {
    GAPS.get_or_init(Mutex::default);
}

/// Report the first use of a fallback. Use the opcode, mode or address
/// as the key, never a changing payload such as a register's contents.
#[cfg(feature = "probe")]
#[cold]
pub fn gap(kind: &'static str, id: u32) {
    if let Some(seen) = GAPS.get()
        && seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((kind, id))
    {
        eprintln!("ps2-gap {kind} {id:#010x}");
    }
}

#[cfg(not(feature = "probe"))]
#[inline(always)]
pub fn gap(_: &'static str, _: u32) {}

/// Reads and writes can have different implementations at the same address.
#[inline]
pub fn register(addr: u32, write: bool) {
    gap(
        if write {
            "register-write"
        } else {
            "register-read"
        },
        addr,
    );
}

#[cfg(all(test, feature = "probe"))]
#[test]
fn workers_share_first_use_and_distinguish_operations() {
    enable();
    register(0x1000, false);
    register(0x1000, true);
    std::thread::spawn(|| {
        register(0x1000, false);
        register(0x1004, false);
    })
    .join()
    .unwrap();
    assert_eq!(GAPS.get().unwrap().lock().unwrap().len(), 3);
}

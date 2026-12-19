//! Caught-panic scope flag (no I/O).
//!
//! A process panic hook runs before `catch_unwind` stops the unwind. Code that guards a call with
//! [`catch_unwind_guarded`] marks the current thread, so a hook (the TUI's terminal restore) can
//! tell a panic that will be caught from one that ends the program (P-20).

use std::cell::Cell;
use std::panic::UnwindSafe;

thread_local! {
    static GUARD_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Whether the current thread is inside [`catch_unwind_guarded`].
#[must_use]
pub fn is_guarded() -> bool {
    GUARD_DEPTH.with(Cell::get) > 0
}

/// `std::panic::catch_unwind` that marks the thread as guarded while `f` runs.
///
/// # Errors
///
/// Returns the panic payload when `f` panicked.
pub fn catch_unwind_guarded<F, R>(f: F) -> std::thread::Result<R>
where
    F: FnOnce() -> R + UnwindSafe,
{
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            GUARD_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    GUARD_DEPTH.with(|d| d.set(d.get() + 1));
    let _reset = Reset;
    std::panic::catch_unwind(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Every test in this binary that swaps the process-global panic hook holds this lock, so
    /// two swaps never interleave and lose the default hook (R1-7).
    static HOOK_SWAP: Mutex<()> = Mutex::new(());

    /// Runs `f` with a hook that is silent for this thread's panics and forwards every other
    /// thread's panic to the previous hook, so a test failing in parallel keeps its message.
    fn with_quiet_hook<R>(f: impl FnOnce() -> R) -> R {
        let _lock = HOOK_SWAP
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let me = std::thread::current().id();
        let prev = Arc::new(std::panic::take_hook());
        let forward = Arc::clone(&prev);
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() != me {
                forward(info);
            }
        }));
        let out = f();
        drop(std::panic::take_hook());
        match Arc::try_unwrap(prev) {
            Ok(prev) => std::panic::set_hook(prev),
            Err(_) => unreachable!("the quiet hook (the only other owner) was just dropped"),
        }
        out
    }

    #[test]
    fn guard_is_set_only_inside_the_call_and_cleared_after_a_panic() {
        assert!(!is_guarded());
        let inside = catch_unwind_guarded(is_guarded).unwrap();
        assert!(inside);
        assert!(!is_guarded());
        let caught =
            with_quiet_hook(|| catch_unwind_guarded(|| -> u8 { panic!("test-only panic") }));
        assert!(caught.is_err());
        assert!(!is_guarded(), "depth restored after the unwind");
        // Nested guards.
        let nested =
            catch_unwind_guarded(|| catch_unwind_guarded(is_guarded).unwrap() && is_guarded());
        assert!(nested.unwrap());
        assert!(!is_guarded());
    }
}

//! Serialized ownership of a `!Send` driver.
//!
//! UART and I²C handles are not `Send`, but several embassy tasks need them.
//! Access is exclusive via an async mutex; the cell is never touched without
//! that lock. Callers hold the guard across `.await` only when the driver
//! itself must stay borrowed (motion). I²C closures stay non-async.

use core::cell::UnsafeCell;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::{Mutex, MutexGuard};

pub struct Exclusive<T> {
    cell: UnsafeCell<Option<T>>,
    busy: Mutex<CriticalSectionRawMutex, ()>,
}

// SAFETY: `cell` is only accessed while `busy` is held by the calling task.
unsafe impl<T> Sync for Exclusive<T> {}

impl<T> Exclusive<T> {
    pub const fn new() -> Self {
        Self {
            cell: UnsafeCell::new(None),
            busy: Mutex::new(()),
        }
    }

    pub async fn set(&self, value: T) {
        let _busy = self.busy.lock().await;
        // SAFETY: we hold `busy`.
        unsafe {
            *self.cell.get() = Some(value);
        }
    }

    pub async fn lock(&self) -> Guard<'_, T> {
        Guard {
            _busy: self.busy.lock().await,
            cell: &self.cell,
        }
    }

    pub async fn with<R>(&self, operation: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut guard = self.lock().await;
        Some(operation(guard.get()?))
    }
}

pub struct Guard<'a, T> {
    _busy: MutexGuard<'a, CriticalSectionRawMutex, ()>,
    cell: &'a UnsafeCell<Option<T>>,
}

impl<T> Guard<'_, T> {
    pub fn get(&mut self) -> Option<&mut T> {
        // SAFETY: `Exclusive::lock` holds `busy` for the lifetime of this guard.
        unsafe { (*self.cell.get()).as_mut() }
    }
}

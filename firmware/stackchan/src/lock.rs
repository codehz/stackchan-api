//! Short-lived single-holder control lock.
//!
//! A holder keeps the lock alive with a heartbeat every ~1 s. Expiry stops
//! motion and drops the lock, so a crashed client can never leave the head
//! spinning.

use core::cell::RefCell;

use critical_section::Mutex;
use embassy_time::{Duration, Instant, Timer};
use esp_println::println;

use crate::{audio, hud, motion};

pub const TTL_MS: u64 = 3000;
const CHECK_PERIOD_MS: u64 = 100;

#[derive(Debug, PartialEq, Eq)]
pub enum LockError {
    /// No live lock: the caller must acquire one.
    Required,
    /// Someone else holds a live lock.
    Locked,
}

#[derive(Debug)]
pub struct LockStatus {
    pub held: bool,
    pub expires_in_ms: u32,
}

struct State {
    token: Option<Token>,
    counter: u64,
}

struct Token {
    id: [u8; 16],
    deadline_ms: u64,
}

static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State {
    token: None,
    counter: 0,
}));

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// Takes the lock if it is free or expired. Returns the 16-hex-digit token.
pub fn acquire() -> Result<[u8; 16], LockError> {
    let now = now_ms();
    let result = critical_section::with(|cs| {
        let mut state = STATE.borrow_ref_mut(cs);
        if let Some(token) = &state.token
            && token.deadline_ms > now
        {
            return Err(LockError::Locked);
        }
        state.counter = state.counter.wrapping_add(1);
        let mixed = now
            .rotate_left(21)
            ^ state.counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let id = hex16(mixed);
        state.token = Some(Token {
            id,
            deadline_ms: now + TTL_MS,
        });
        Ok(id)
    });

    if result.is_ok() {
        hud::set_lock_deadline(Some(now + TTL_MS));
    }
    result
}

/// Validates a motion/PTT request against the live lock.
pub fn check(token: Option<&str>) -> Result<(), LockError> {
    let now = now_ms();
    let outcome = critical_section::with(|cs| {
        let mut state = STATE.borrow_ref_mut(cs);
        match &state.token {
            None => Err(LockError::Required),
            Some(held) if held.deadline_ms <= now => {
                state.token = None;
                Err(LockError::Required)
            }
            Some(held) => match token {
                Some(token) if token.as_bytes() == &held.id[..] => Ok(()),
                _ => Err(LockError::Locked),
            },
        }
    });
    if outcome == Err(LockError::Required) {
        hud::set_lock_deadline(None);
    }
    outcome
}

/// Extends a live lock. Mismatched tokens are rejected without extending.
pub fn heartbeat(token: Option<&str>) -> Result<(), LockError> {
    let now = now_ms();
    let outcome = critical_section::with(|cs| {
        let mut state = STATE.borrow_ref_mut(cs);
        match &mut state.token {
            None => Err(LockError::Required),
            Some(held) if held.deadline_ms <= now => {
                state.token = None;
                Err(LockError::Required)
            }
            Some(held) => match token {
                Some(token) if token.as_bytes() == &held.id[..] => {
                    held.deadline_ms = now + TTL_MS;
                    Ok(())
                }
                _ => Err(LockError::Locked),
            },
        }
    });
    match &outcome {
        Ok(()) => hud::set_lock_deadline(Some(now + TTL_MS)),
        Err(LockError::Required) => hud::set_lock_deadline(None),
        Err(LockError::Locked) => {}
    }
    outcome
}

/// Releases the lock. Returns `true` when the caller actually held it.
pub fn release(token: Option<&str>) -> bool {
    let now = now_ms();
    let released = critical_section::with(|cs| {
        let mut state = STATE.borrow_ref_mut(cs);
        match &state.token {
            Some(held) if held.deadline_ms > now => match token {
                Some(token) if token.as_bytes() == &held.id[..] => {
                    state.token = None;
                    true
                }
                _ => false,
            },
            _ => {
                state.token = None;
                false
            }
        }
    });
    hud::set_lock_deadline(None);
    released
}

pub fn status() -> LockStatus {
    let now = now_ms();
    critical_section::with(|cs| {
        let state = STATE.borrow_ref(cs);
        match &state.token {
            Some(held) if held.deadline_ms > now => LockStatus {
                held: true,
                expires_in_ms: (held.deadline_ms - now) as u32,
            },
            _ => LockStatus {
                held: false,
                expires_in_ms: 0,
            },
        }
    })
}

/// Clears an expired lock; the caller stops motion when this returns true.
fn take_expired() -> bool {
    let now = now_ms();
    let expired = critical_section::with(|cs| {
        let mut state = STATE.borrow_ref_mut(cs);
        match &state.token {
            Some(held) if held.deadline_ms <= now => {
                state.token = None;
                true
            }
            _ => false,
        }
    });
    if expired {
        hud::set_lock_deadline(None);
    }
    expired
}

/// Expiry supervisor: stops the head when the lock lapses.
#[embassy_executor::task]
pub async fn lock_task() -> ! {
    loop {
        Timer::after(Duration::from_millis(CHECK_PERIOD_MS)).await;
        if take_expired() {
            println!("lock: expired, stopping");
            audio::force_ptt_off();
            if let Err(error) = motion::stop().await {
                println!("lock: stop failed: {error:?}");
            }
        }
    }
}

fn hex16(mut value: u64) -> [u8; 16] {
    let mut out = [b'0'; 16];
    for index in (0..16).rev() {
        let nibble = (value & 0xF) as u8;
        out[index] = if nibble < 10 {
            b'0' + nibble
        } else {
            b'a' + nibble - 10
        };
        value >>= 4;
    }
    out
}

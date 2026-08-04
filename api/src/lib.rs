//! The ThyraOS application ABI: the versioned function table apps call
//! the kernel through, plus safe Rust wrappers over it.
//!
//! This crate depends on NOTHING, least of all the kernel: it is the
//! header file of the OS. An application links this crate only,
//! receives a `*const ThyraApi` at its entry point, and every service
//! it uses goes through that table. That is what will let apps be
//! built, shipped and loaded separately from the kernel image.
//!
//! ABI rules, forever:
//! - every function is `extern "C"`, every type `#[repr(C)]`;
//! - table entries are only ever APPENDED (their index is their
//!   identity, and doubles as the future SVC number when apps move to
//!   unprivileged mode);
//! - `size` and `version` come first, so an app can refuse a kernel
//!   that is too old, and an old app works on any newer kernel;
//! - kernel objects cross the boundary as integer handles, never as
//!   Rust types.

#![no_std]

pub const API_VERSION: u32 = 2;

/// Everything an application may call; versioned, append-only.
#[repr(C)]
pub struct ThyraApi {
    /// `size_of::<ThyraApi>()` as built by the kernel: an app probes
    /// whether an entry exists by offset, old apps ignore the tail.
    pub size: u32,
    pub version: u32,

    // -- 0: console ----------------------------------------------------------
    pub print: extern "C" fn(ptr: *const u8, len: usize),

    // -- 1..3: time and scheduling -------------------------------------------
    pub ticks: extern "C" fn() -> u32,
    pub sleep_ms: extern "C" fn(ms: u32),
    pub yield_now: extern "C" fn(),

    // -- 4..6: counting semaphores (handle-based) ----------------------------
    /// Returns a handle, or a negative error when the fixed handle pool
    /// is exhausted.
    pub sem_create: extern "C" fn(initial: u32) -> i32,
    pub sem_acquire: extern "C" fn(handle: i32) -> i32,
    pub sem_release: extern "C" fn(handle: i32) -> i32,

    // -- 7..9: event flags ---------------------------------------------------
    pub evt_create: extern "C" fn(initial: u32) -> i32,
    pub evt_set: extern "C" fn(handle: i32, bits: u32) -> i32,
    /// Waits up to `timeout_ticks` for `mask` (any bit, or all when
    /// `all != 0`), consuming matched bits when `clear != 0`. Writes
    /// the matched bits to `out`; returns 0, or negative on timeout or
    /// bad handle.
    pub evt_wait: extern "C" fn(
        handle: i32,
        mask: u32,
        all: u32,
        clear: u32,
        timeout_ticks: u32,
        out: *mut u32,
    ) -> i32,

    // -- 10..11: handle recycling -------------------------------------------
    /// Destroy while no thread waits on the handle: that is the
    /// caller's contract, as with any RTOS delete call.
    pub sem_destroy: extern "C" fn(handle: i32) -> i32,
    pub evt_destroy: extern "C" fn(handle: i32) -> i32,

    // -- 12: board devices (v2) ----------------------------------------------
    /// Drive board LED `index` (silkscreen order); negative when the
    /// board has none or the index is unknown.
    pub led_set: extern "C" fn(index: u32, on: u32) -> i32,
}

/// The application entry point signature the loader will call.
pub type AppEntry = extern "C" fn(api: *const ThyraApi);

/// Safe wrappers, so application code reads like kernel-side code.
#[derive(Clone, Copy)]
pub struct Api {
    raw: &'static ThyraApi,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApiError {
    /// The kernel's table is older than this application requires.
    Version { kernel: u32 },
    /// A handle pool ran dry or a handle was invalid.
    Handle,
    Timeout,
}

impl Api {
    /// Adopt the table the kernel handed to the entry point.
    ///
    /// # Safety
    /// `raw` must be the pointer received at [`AppEntry`], unmodified.
    pub unsafe fn from_raw(raw: *const ThyraApi) -> Result<Api, ApiError> {
        let table = &*raw;
        if table.version < API_VERSION {
            return Err(ApiError::Version { kernel: table.version });
        }
        Ok(Api { raw: table })
    }

    pub fn version(&self) -> u32 {
        self.raw.version
    }

    pub fn print(&self, s: &str) {
        (self.raw.print)(s.as_ptr(), s.len());
    }

    pub fn ticks(&self) -> u32 {
        (self.raw.ticks)()
    }

    pub fn sleep_ms(&self, ms: u32) {
        (self.raw.sleep_ms)(ms);
    }

    pub fn yield_now(&self) {
        (self.raw.yield_now)();
    }

    pub fn sem_create(&self, initial: u32) -> Result<Sem, ApiError> {
        match (self.raw.sem_create)(initial) {
            h if h >= 0 => Ok(Sem { api: *self, h }),
            _ => Err(ApiError::Handle),
        }
    }

    /// Drive a board LED (silkscreen order). `Err(Handle)` when the
    /// board has none.
    pub fn led_set(&self, index: u32, on: bool) -> Result<(), ApiError> {
        match (self.raw.led_set)(index, on as u32) {
            0 => Ok(()),
            _ => Err(ApiError::Handle),
        }
    }

    pub fn evt_create(&self, initial: u32) -> Result<Evt, ApiError> {
        match (self.raw.evt_create)(initial) {
            h if h >= 0 => Ok(Evt { api: *self, h }),
            _ => Err(ApiError::Handle),
        }
    }
}

/// A semaphore handle with safe operations.
#[derive(Clone, Copy)]
pub struct Sem {
    api: Api,
    h: i32,
}

impl Sem {
    /// Release the handle back to the kernel's pool. No thread may be
    /// blocked on it.
    pub fn destroy(self) -> Result<(), ApiError> {
        match (self.api.raw.sem_destroy)(self.h) {
            0 => Ok(()),
            _ => Err(ApiError::Handle),
        }
    }

    pub fn acquire(&self) -> Result<(), ApiError> {
        match (self.api.raw.sem_acquire)(self.h) {
            0 => Ok(()),
            _ => Err(ApiError::Handle),
        }
    }

    pub fn release(&self) -> Result<(), ApiError> {
        match (self.api.raw.sem_release)(self.h) {
            0 => Ok(()),
            _ => Err(ApiError::Handle),
        }
    }
}

/// An event-flags handle with safe operations.
#[derive(Clone, Copy)]
pub struct Evt {
    api: Api,
    h: i32,
}

impl Evt {
    /// Release the handle back to the kernel's pool. No thread may be
    /// blocked on it.
    pub fn destroy(self) -> Result<(), ApiError> {
        match (self.api.raw.evt_destroy)(self.h) {
            0 => Ok(()),
            _ => Err(ApiError::Handle),
        }
    }

    pub fn set(&self, bits: u32) -> Result<(), ApiError> {
        match (self.api.raw.evt_set)(self.h, bits) {
            0 => Ok(()),
            _ => Err(ApiError::Handle),
        }
    }

    /// Wait for `mask` (any/all), optionally consuming; `Err(Timeout)`
    /// after `timeout_ticks`.
    pub fn wait(
        &self,
        mask: u32,
        all: bool,
        clear: bool,
        timeout_ticks: u32,
    ) -> Result<u32, ApiError> {
        let mut out = 0u32;
        match (self.api.raw.evt_wait)(self.h, mask, all as u32, clear as u32, timeout_ticks, &mut out) {
            0 => Ok(out),
            -2 => Err(ApiError::Timeout),
            _ => Err(ApiError::Handle),
        }
    }
}

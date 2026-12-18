// Rust guideline compliant 2026-02-21

//! Android 4.4.2 (KitKat / API 19) Bionic compatibility shims.
//!
//! Rust's `armv7-linux-androideabi` stdlib targets Android API 21+ and imports a small set of
//! Bionic symbols introduced in Lollipop (API 21) or Marshmallow (API 23). When building with
//! `--features kitkat`, this module supplies those symbols directly in `libframe_viewer.so` so
//! Android 4.4's dynamic linker can load the library cleanly.

use std::ffi::{c_int, c_long, c_void};

/// Linux ARM EABI syscall number for `epoll_create1`.
///
/// Defined in `<asm/unistd.h>` for 32-bit ARM (`__NR_epoll_create1 = 357`) since Linux 2.6.27;
/// Android 4.4 kernels (Linux 3.4+) support it natively even though KitKat's Bionic omits the
/// C wrapper.
const SYS_EPOLL_CREATE1: c_long = 357;

/// Byte size of Bionic's `struct __sFILE` on 32-bit Android 4.4 (API 19).
///
/// KitKat's `libc.so` exports `__sF[3]` (`stdin`, `stdout`, `stderr`) instead of the standalone
/// `stderr` pointer added in API 23; `stderr` is `&__sF[2]`, at byte offset `2 * 84 = 168`.
const KITKAT_FILE_STRUCT_BYTES: usize = 84;

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    static mut __sF: [u8; KITKAT_FILE_STRUCT_BYTES * 3];
}

/// Stand-in `stderr` symbol for API 19 Bionic (populated on library load from `&__sF[2]`).
#[unsafe(no_mangle)]
pub static mut stderr: *mut c_void = std::ptr::null_mut();

/// Initializes `stderr` to KitKat Bionic's `&__sF[2]` when `libframe_viewer.so` is loaded.
extern "C" fn init_kitkat_stderr() {
    // SAFETY: `__sF` is exported by KitKat's `libc.so` with 3 `FILE` structs of 84 bytes each;
    // index 2 (`offset = 168`) is `stderr`. Runs once during single-threaded `.init_array` setup.
    unsafe {
        stderr = (&raw mut __sF as *mut u8)
            .add(KITKAT_FILE_STRUCT_BYTES * 2)
            .cast::<c_void>();
    }
}

#[used]
#[unsafe(link_section = ".init_array")]
static INIT_KITKAT_STDERR: extern "C" fn() = init_kitkat_stderr;

/// Forwards `epoll_create1(flags)` directly to the Linux ARM `SYS_epoll_create1` syscall.
///
/// # Safety
/// Matches the C ABI of `epoll_create1(int flags)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epoll_create1(flags: c_int) -> c_int {
    // SAFETY: `SYS_EPOLL_CREATE1` takes a single `c_int` flags argument and returns an fd or -1.
    unsafe { syscall(SYS_EPOLL_CREATE1, flags as c_long) as c_int }
}

/// No-op `__register_atfork` stub for Android 4.4 (PictureFrame never calls `fork()`).
///
/// # Safety
/// Matches the C ABI of `__register_atfork`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __register_atfork(
    _prepare: Option<extern "C" fn()>,
    _parent: Option<extern "C" fn()>,
    _child: Option<extern "C" fn()>,
    _dso_handle: *mut c_void,
) -> c_int {
    0
}

/// No-op `dl_iterate_phdr` stub for Android 4.4 (release builds use `panic = "abort"`).
///
/// # Safety
/// Matches the C ABI of `dl_iterate_phdr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dl_iterate_phdr(
    _callback: *const c_void,
    _data: *mut c_void,
) -> c_int {
    0
}

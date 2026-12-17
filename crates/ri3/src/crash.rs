//! A crash should not keep the next ri3 waiting. The kernel lets a crashed process hold on to everything it has
//! open, the GPU and the seat included, until its core dump is written, which can take many seconds. So the
//! dump is left to a copy of the process that has nothing open, and ri3 itself ends at once.

use std::ffi::c_int;

/// Signals the kernel dumps core for and that bugs cause.
const FATAL: [c_int; 5] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT];

/// What the exit code of a crash is above, by the shells' convention.
const SIGNALED: c_int = 128;

pub fn end_quickly() {
    for signal in FATAL {
        // Safety: the handler only makes system calls. `SA_ONSTACK` uses the stack Rust set up to survive an
        // overflow of the normal one.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_crash as extern "C" fn(c_int) as usize;
            action.sa_flags = libc::SA_ONSTACK | libc::SA_RESETHAND | libc::SA_NODEFER;
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

extern "C" fn on_crash(signal: c_int) {
    // Safety: system calls only. `fork` by hand, because the C library's takes locks the crash may hold.
    unsafe {
        let copy = libc::syscall(libc::SYS_clone, libc::SIGCHLD, 0, 0, 0, 0);
        if copy != 0 {
            libc::_exit(SIGNALED + signal);
        }
        libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, 0);
        // The default action again, so this ends the copy, with a core dump that shows the crash.
        libc::kill(libc::syscall(libc::SYS_getpid) as libc::pid_t, signal);
    }
}

//! The Home key while Luma is already running.
//!
//! `handlesRelaunch` in appinfo.json makes webOS keep the running Luma and send
//! it a "relaunch" message instead of starting a new process. SDL-webOS owns the
//! registration that receives it and raises the window, but sends no SDL event.
//! It does log every message, so Luma listens to that log line.
use sdl2::sys;
use std::{
    ffi::CStr,
    os::raw::{c_char, c_int, c_void},
    sync::atomic::{AtomicBool, Ordering},
};

static RELAUNCHED: AtomicBool = AtomicBool::new(false);

/// SDL logs "lifecycleEvent(v1): {json}" for each message from webOS.
fn is_relaunch(line: &str) -> bool {
    line.starts_with("lifecycleEvent(") && line.contains("\"relaunch\"")
}

/// May run on SDL's LS2 thread.
unsafe extern "C" fn on_log(
    _: *mut c_void,
    category: c_int,
    priority: sys::SDL_LogPriority,
    message: *const c_char,
) {
    if message.is_null() {
        return;
    }
    // SAFETY: SDL passes a NUL-terminated string that lives for this call.
    let line = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if line.starts_with("lifecycleEvent(") {
        eprintln!("Luma {line}");
        if is_relaunch(&line) {
            RELAUNCHED.store(true, Ordering::Relaxed);
        }
    } else if category != sys::SDL_LogCategory::SDL_LOG_CATEGORY_SYSTEM as c_int
        || priority as u32 >= sys::SDL_LogPriority::SDL_LOG_PRIORITY_WARN as u32
    {
        // The SYSTEM category is only opened up for the lines above.
        eprintln!("SDL: {line}");
    }
}

/// Call before SDL's video init, which registers the app with webOS.
pub fn listen() {
    // SAFETY: the callback is a static function and uses no user data.
    unsafe {
        sys::SDL_LogSetPriority(
            sys::SDL_LogCategory::SDL_LOG_CATEGORY_SYSTEM as c_int,
            sys::SDL_LogPriority::SDL_LOG_PRIORITY_INFO,
        );
        sys::SDL_LogSetOutputFunction(Some(on_log), std::ptr::null_mut());
    }
}

/// True once for each time webOS asked the running Luma to open again.
pub fn take() -> bool {
    RELAUNCHED.swap(false, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_relaunch_message_counts() {
        assert!(is_relaunch(
            r#"lifecycleEvent(v1): {"returnValue":true,"message":"relaunch","parameters":{}}"#
        ));
        assert!(is_relaunch(
            r#"lifecycleEvent(v2): {"event":"relaunch","returnValue":true}"#
        ));
        assert!(!is_relaunch(
            r#"lifecycleEvent(v1): {"returnValue":true,"message":"registered"}"#
        ));
        assert!(!is_relaunch(
            r#"Screen saver request: {"state":"relaunch"}"#
        ));
    }
}

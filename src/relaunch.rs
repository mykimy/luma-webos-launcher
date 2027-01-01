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

static HOME_PRESSED: AtomicBool = AtomicBool::new(false);

/// SDL logs "lifecycleEvent(v1): {json}" for each message from webOS. The Home
/// key adds "launchType":"homeKey", or on some webOS 7 only "activateType".
/// Other launches, such as tv/luma-wake.sh after standby, have neither.
fn is_home_press(line: &str) -> bool {
    line.starts_with("lifecycleEvent(")
        && line.contains("\"relaunch\"")
        && (line.contains("\"homeKey\"") || line.contains("\"activateType\""))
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
        if is_home_press(&line) {
            HOME_PRESSED.store(true, Ordering::Relaxed);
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

/// True once for each Home press that reached the running Luma.
pub fn take_home_press() -> bool {
    HOME_PRESSED.swap(false, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_home_key_counts_as_a_home_press() {
        assert!(is_home_press(
            r#"lifecycleEvent(v1): {"returnValue":true,"message":"relaunch","parameters":{"launchType":"homeKey","activateType":"home"}}"#
        ));
        assert!(is_home_press(
            r#"lifecycleEvent(v2): {"event":"relaunch","parameters":{"activateType":"home"}}"#
        ));
        // The wake script, or another app opening Luma.
        assert!(!is_home_press(
            r#"lifecycleEvent(v1): {"returnValue":true,"message":"relaunch","parameters":{}}"#
        ));
        assert!(!is_home_press(
            r#"lifecycleEvent(v1): {"returnValue":true,"message":"registered","parameters":{"launchType":"homeKey"}}"#
        ));
        assert!(!is_home_press(
            r#"Screen saver request: {"state":"relaunch","launchType":"homeKey"}"#
        ));
    }
}

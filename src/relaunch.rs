//! Keeps the running Luma when the Home key or another app opens it again.
//!
//! webOS only keeps a native app that registered with it, and otherwise closes
//! it and starts a new process. SDL-webOS registers too, but it first reads the
//! interface version with getAppInfo, which recent webOS does not allow Luma to
//! call, and then falls back to the version 1 method. So Luma registers itself
//! with the version 2 method, which `application.launcher` includes.
//! appinfo.json goes with it: `nativeLifeCycleInterfaceVersion` and
//! `handlesRelaunch`.
#![cfg_attr(
    not(all(feature = "webos", target_os = "linux", target_arch = "arm")),
    allow(dead_code)
)]
use serde_json::Value;

/// Reaches the main loop as an SDL user event, so it also wakes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    /// Come back to the front. `home_key` tells a Home press from any other
    /// launch, such as tv/luma-wake.sh after standby.
    Open {
        home_key: bool,
    },
    Close,
}

/// The Home key sends "launchType":"homeKey", or on some webOS 7 only
/// "activateType":"home". Other values of "activateType" are not the key.
fn parse(message: &Value) -> Option<Request> {
    match message["event"].as_str()? {
        "relaunch" => {
            let parameters = &message["parameters"];
            Some(Request::Open {
                home_key: parameters["launchType"] == "homeKey"
                    || parameters["activateType"] == "home",
            })
        }
        "close" => Some(Request::Close),
        _ => None,
    }
}

#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
pub use tv::listen;

#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
mod tv {
    use sdl2::event::EventSender;
    use std::{
        ffi::{CStr, CString, c_char, c_int, c_ulong, c_void},
        io::Write,
        path::Path,
        ptr,
    };

    type Callback = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut Context) -> c_int;
    type Call = unsafe extern "C" fn(*const c_char, *const c_char, *mut Context) -> c_int;
    type Text = unsafe extern "C" fn(*mut c_void) -> *const c_char;

    /// `HContext` of webOS's libhelpers, as SDL-webOS declares it.
    #[repr(C)]
    struct Context {
        callback: Callback,
        userdata: *mut c_void,
        unknown: *mut c_void,
        multiple: c_int,
        public: c_int,
        token: c_ulong,
    }

    struct Listener {
        text: Text,
        events: EventSender,
    }

    fn log(line: &str) {
        eprintln!("Luma lifecycle: {line}");
        if let Ok(mut file) = crate::storage::append_log(Path::new(
            "/media/developer/com.denisefremov.luma/luma-lifecycle.log",
        )) {
            let _ = writeln!(file, "{line}");
        }
    }

    /// Runs on libhelpers' own thread, once for each message from webOS.
    unsafe extern "C" fn receive(
        _: *mut c_void,
        message: *mut c_void,
        context: *mut Context,
    ) -> c_int {
        // SAFETY: `listen` leaks the context and its listener, and libhelpers
        // passes that context back with a live message.
        let (listener, text) = unsafe {
            let listener = &*(*context).userdata.cast::<Listener>();
            let text = (listener.text)(message);
            if text.is_null() {
                return 1;
            }
            (listener, CStr::from_ptr(text))
        };
        let Ok(message) = serde_json::from_slice::<serde_json::Value>(text.to_bytes()) else {
            return 1;
        };
        match message["errorText"].as_str() {
            Some(error) => log(&format!("refused: {error}")),
            None => log(message["event"].as_str().unwrap_or("unknown message")),
        }
        if let Some(request) = super::parse(&message) {
            let _ = listener.events.push_custom_event(request);
        }
        1
    }

    /// Registers `app_id` and passes each request on to the main loop. Call
    /// after SDL's init: webOS knows a native app by the name of its bus
    /// connection, and only libhelpers, which SDL set up, holds that name.
    pub fn listen(app_id: &str, events: EventSender) {
        if let Err(error) = register(app_id, events) {
            log(&format!("not registered: {error}"));
        }
    }

    fn register(app_id: &str, events: EventSender) -> Result<(), String> {
        let payload = CString::new(serde_json::json!({ "id": app_id }).to_string())
            .map_err(|error| error.to_string())?;
        // SAFETY: the library stays loaded for good, and both symbols have the
        // signatures of libhelpers' public header. The context and the listener
        // are leaked, since messages arrive until the process ends.
        let result = unsafe {
            let library = libc::dlopen(c"libhelpers.so.2".as_ptr(), libc::RTLD_NOW);
            if library.is_null() {
                return Err("libhelpers is missing".into());
            }
            let call = libc::dlsym(library, c"HLunaServiceCall".as_ptr());
            let text = libc::dlsym(library, c"HLunaServiceMessage".as_ptr());
            if call.is_null() || text.is_null() {
                return Err("libhelpers has no HLunaServiceCall".into());
            }
            let call = std::mem::transmute::<*mut c_void, Call>(call);
            let listener = Box::new(Listener {
                text: std::mem::transmute::<*mut c_void, Text>(text),
                events,
            });
            let context = Box::new(Context {
                callback: receive,
                userdata: Box::into_raw(listener).cast(),
                unknown: ptr::null_mut(),
                multiple: 1,
                public: 1,
                token: 0,
            });
            call(
                c"luna://com.webos.applicationManager/registerApp".as_ptr(),
                payload.as_ptr(),
                Box::into_raw(context),
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(format!("HLunaServiceCall returned {result}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_home_key_counts_as_a_home_press() {
        let open = |parameters: Value| {
            parse(&json!({"event": "relaunch", "returnValue": true, "parameters": parameters}))
        };
        let home = Some(Request::Open { home_key: true });
        assert_eq!(
            open(json!({"launchType": "homeKey", "activateType": "home"})),
            home
        );
        assert_eq!(open(json!({"activateType": "home"})), home);
        // The wake script, or another app opening Luma.
        let other = Some(Request::Open { home_key: false });
        assert_eq!(open(json!({})), other);
        assert_eq!(open(json!({"activateType": "block"})), other);
        assert_eq!(open(json!({"launchType": "normal"})), other);
        assert_eq!(parse(&json!({"event": "close"})), Some(Request::Close));
        assert_eq!(parse(&json!({"event": "registered"})), None);
        assert_eq!(parse(&json!({"returnValue": false})), None);
    }
}

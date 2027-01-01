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
/// "activateType".
fn parse(message: &Value) -> Option<Request> {
    match message["event"].as_str()? {
        "relaunch" => {
            let parameters = &message["parameters"];
            Some(Request::Open {
                home_key: parameters["launchType"] == "homeKey"
                    || parameters["activateType"].is_string(),
            })
        }
        "close" => Some(Request::Close),
        _ => None,
    }
}

/// Registers `app_id` and passes each request on to the main loop.
#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
pub fn listen(app_id: &'static str, events: sdl2::event::EventSender) {
    use std::io::Write;
    let log = |line: &str| {
        eprintln!("Luma lifecycle: {line}");
        if let Ok(mut file) = crate::storage::append_log(std::path::Path::new(
            "/media/developer/com.denisefremov.luma/luma-lifecycle.log",
        )) {
            let _ = writeln!(file, "{line}");
        }
    };
    std::thread::spawn(move || {
        let registered = crate::luna::Bus::open().and_then(|mut bus| {
            bus.subscribe(
                "luna://com.webos.applicationManager/registerApp",
                &serde_json::json!({ "id": app_id }),
            )?;
            Ok(bus)
        });
        let mut bus = match registered {
            Ok(bus) => bus,
            Err(error) => return log(&error),
        };
        loop {
            for message in bus.wait() {
                match message["errorText"].as_str() {
                    Some(error) => log(&format!("refused: {error}")),
                    None => log(message["event"].as_str().unwrap_or("unknown message")),
                }
                if let Some(request) = parse(&message)
                    && events.push_custom_event(request).is_err()
                {
                    return;
                }
            }
        }
    });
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
        assert_eq!(open(json!({})), Some(Request::Open { home_key: false }));
        assert_eq!(parse(&json!({"event": "close"})), Some(Request::Close));
        assert_eq!(parse(&json!({"event": "registered"})), None);
        assert_eq!(parse(&json!({"returnValue": false})), None);
    }
}

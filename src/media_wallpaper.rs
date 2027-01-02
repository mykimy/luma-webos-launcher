//! Video wallpapers through the TV's own media player (uMediaServer).
//!
//! It shows every picture at its time. NDL (`hw_wallpaper`), made for game
//! streams, shows each one as soon as it is decoded: with pictures stored out
//! of order, as in most clips, the movement stops and jumps. NDL stays as the
//! fallback for a clip this player does not show.
use serde_json::Value;

const APP: &str = "com.denisefremov.luma";

/// Whether a `videooutput/getStatus` message says that Luma's video is on the
/// main picture. None if the message is about something else.
fn on_screen(status: &Value) -> Option<bool> {
    let outputs = status.get("video")?.as_array()?;
    Some(outputs.iter().any(|output| {
        output["sink"] == "MAIN"
            && output["connected"] == true
            && output["appId"] == APP
            && output["sourceInput"]["width"]
                .as_i64()
                .is_some_and(|width| width > 0)
    }))
}

#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
pub use tv::{Media, Source};
#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
mod tv {
    use super::on_screen;
    use crate::{hw_wallpaper::log_transition_event, luna::Bus, player_backend::native::Native};
    use serde_json::json;
    use std::{
        ffi::{CString, c_char, c_void},
        path::PathBuf,
        sync::{Arc, Mutex, PoisonError, mpsc},
        time::{Duration, Instant},
    };

    /// A clip without a picture after this long is given to NDL.
    const PICTURE_LIMIT: Duration = Duration::from_secs(12);
    /// The plane of the clip before must be gone before the next one opens:
    /// its picture would be taken for the new one's.
    const RELEASE_LIMIT: Duration = Duration::from_millis(800);

    pub enum Source {
        Stream(String),
        /// Downloaded once into the file, rewritten to play `seconds` long.
        Loop {
            url: String,
            file: PathBuf,
            seconds: u32,
        },
    }
    enum Command {
        Open {
            session: u64,
            index: usize,
            source: Source,
        },
        Close {
            session: u64,
        },
    }
    #[derive(Clone, Copy, Default, PartialEq)]
    enum Phase {
        #[default]
        Waiting,
        Shown,
        Failed,
    }
    #[derive(Default)]
    struct Status {
        /// The session this is about.
        session: u64,
        phase: Phase,
        /// The last session the TV has let go of.
        closed: u64,
    }
    /// The player lives on its own thread: loading blocks until the TV answers.
    pub struct Media {
        commands: mpsc::Sender<Command>,
        status: Arc<Mutex<Status>>,
        session: u64,
        open: bool,
    }
    impl Media {
        pub fn new() -> Option<Self> {
            let (commands, inbox) = mpsc::channel();
            let status = Arc::new(Mutex::new(Status::default()));
            let shared = Arc::clone(&status);
            std::thread::Builder::new()
                .name("luma-wallpaper".into())
                .spawn(move || run(&inbox, &shared))
                .ok()?;
            Some(Self {
                commands,
                status,
                session: 0,
                open: false,
            })
        }
        fn phase(&self) -> Phase {
            let status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            if self.open && status.session == self.session {
                status.phase
            } else {
                Phase::Waiting
            }
        }
        pub fn open(&mut self, index: usize, source: Source) {
            self.close();
            self.session += 1;
            self.open = true;
            let _ = self.commands.send(Command::Open {
                session: self.session,
                index,
                source,
            });
        }
        pub fn close(&mut self) {
            if std::mem::take(&mut self.open) {
                let _ = self.commands.send(Command::Close {
                    session: self.session,
                });
            }
        }
        pub fn is_open(&self) -> bool {
            self.open
        }
        pub fn shown(&self) -> bool {
            self.phase() == Phase::Shown
        }
        pub fn failed(&self) -> bool {
            self.phase() == Phase::Failed
        }
        /// The TV's main picture is free for another player.
        pub fn released(&self) -> bool {
            let status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            !self.open && status.closed == self.session
        }
    }

    struct Current {
        session: u64,
        index: usize,
        since: Instant,
        shown: bool,
    }
    struct Worker {
        native: Native,
        bus: Option<Bus>,
        /// Luma's video is on the main picture, as last reported.
        on_screen: bool,
    }
    impl Worker {
        fn listen(&mut self) {
            if self.bus.is_none() {
                self.bus = Bus::open().ok().and_then(|mut bus| {
                    bus.subscribe(
                        "luna://com.webos.service.videooutput/getStatus",
                        &json!({ "subscribe": true }),
                    )
                    .ok()?;
                    Some(bus)
                });
            }
            for event in self.bus.as_mut().map(Bus::pump).unwrap_or_default() {
                if let Some(now) = on_screen(&event) {
                    self.on_screen = now;
                }
            }
        }
        fn load(&mut self, uri: &str) -> bool {
            let Ok(uri) = CString::new(uri) else {
                return false;
            };
            let player = self.native.facade();
            let open = self
                .native
                .sym::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(
                    b"luma_cinema_open\0",
                );
            // SAFETY: the player comes from the same library and is only used
            // on this thread; the address outlives the call.
            !player.is_null() && open.is_some_and(|open| unsafe { open(player, uri.as_ptr()) } != 0)
        }
        fn control(&mut self, command: i32) {
            let player = self.native.facade();
            if !player.is_null()
                && let Some(control) = self
                    .native
                    .sym::<unsafe extern "C" fn(*mut c_void, i32, i64) -> i32>(
                        b"luma_cinema_control\0",
                    )
            {
                // SAFETY: as in `load`.
                unsafe { control(player, command, 0) };
            }
        }
        fn play(&mut self) {
            self.control(0);
        }
        fn unload(&mut self) {
            self.control(5);
            let since = Instant::now();
            self.listen();
            while self.on_screen && since.elapsed() < RELEASE_LIMIT {
                std::thread::sleep(Duration::from_millis(10));
                self.listen();
            }
            // A missing report must not hide the next clip for good.
            self.on_screen = false;
        }
    }

    fn address(source: Source) -> Result<String, String> {
        match source {
            Source::Stream(url) => Ok(url),
            Source::Loop { url, file, seconds } => {
                if !file.is_file() {
                    let clip = crate::video_catalog::download_clip(&url)?;
                    let looped = crate::loop_mp4::looped(&clip, seconds)
                        .ok_or("this clip cannot be looped")?;
                    crate::video_catalog::store(&looped, &file)?;
                }
                Ok(format!("file://{}", file.display()))
            }
        }
    }

    fn run(inbox: &mpsc::Receiver<Command>, status: &Mutex<Status>) {
        let mut worker = Worker {
            native: Native::load(),
            bus: None,
            on_screen: false,
        };
        let mut current: Option<Current> = None;
        let set = |session, phase| {
            let mut status = status.lock().unwrap_or_else(PoisonError::into_inner);
            status.session = session;
            status.phase = phase;
        };
        loop {
            let command = match &current {
                None => inbox
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                // Shown: only watch that the picture stays.
                Some(clip) => {
                    inbox.recv_timeout(Duration::from_millis(if clip.shown { 500 } else { 15 }))
                }
            };
            match command {
                Ok(Command::Open {
                    session,
                    index,
                    source,
                }) => {
                    set(session, Phase::Waiting);
                    worker.listen();
                    log_transition_event(index, "media_open");
                    let opened = address(source).and_then(|uri| {
                        if worker.load(&uri) {
                            Ok(())
                        } else {
                            Err("the TV refused the clip".into())
                        }
                    });
                    match opened {
                        Ok(()) => {
                            worker.play();
                            log_transition_event(index, "media_loaded");
                            current = Some(Current {
                                session,
                                index,
                                since: Instant::now(),
                                shown: false,
                            });
                        }
                        Err(error) => {
                            eprintln!("Video wallpaper: {error}");
                            log_transition_event(index, "media_refused");
                            set(session, Phase::Failed);
                        }
                    }
                }
                Ok(Command::Close { session }) => {
                    if let Some(clip) = current.take() {
                        worker.unload();
                        log_transition_event(clip.index, "media_closed");
                    }
                    status.lock().unwrap_or_else(PoisonError::into_inner).closed = session;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    worker.listen();
                    let Some(clip) = current.as_mut() else {
                        continue;
                    };
                    if worker.on_screen && !clip.shown {
                        clip.shown = true;
                        log_transition_event(clip.index, "media_shown");
                        set(clip.session, Phase::Shown);
                    } else if clip.shown && !worker.on_screen
                        || !clip.shown && clip.since.elapsed() >= PICTURE_LIMIT
                    {
                        log_transition_event(clip.index, "media_lost");
                        set(clip.session, Phase::Failed);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if current.is_some() {
                        worker.unload();
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(app: &str, connected: bool, width: i32) -> Value {
        json!({ "video": [
            { "sink": "MAIN", "connected": connected, "appId": app,
              "sourceInput": { "width": width, "height": 1080 } },
            { "sink": "SUB0", "connected": false, "appId": "unknown",
              "sourceInput": { "width": 0, "height": 0 } },
        ] })
    }
    #[test]
    fn only_lumas_own_picture_counts() {
        assert_eq!(on_screen(&status(APP, true, 1920)), Some(true));
        assert_eq!(on_screen(&status(APP, false, 1920)), Some(false));
        assert_eq!(on_screen(&status(APP, true, 0)), Some(false));
        assert_eq!(on_screen(&status("netflix", true, 1920)), Some(false));
        assert_eq!(on_screen(&json!({ "returnValue": true })), None);
    }
}

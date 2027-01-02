//! Video wallpapers through the TV's own media player (uMediaServer).
//!
//! It shows every picture at its time. NDL (`hw_wallpaper`), made for game
//! streams, shows each one as soon as it is decoded: with pictures stored out
//! of order, as in most clips, the movement stops and jumps. NDL stays as the
//! fallback for a clip this player does not show.
use serde_json::Value;

const APP: &str = "com.denisefremov.luma";

/// What `videooutput/getStatus` says about Luma's video on the main picture.
#[derive(Default)]
struct Screen {
    /// The pipeline that shows it, as the TV names it.
    shown: Option<String>,
    /// The one of the clip or film before, still there when a clip was loaded.
    stale: Option<String>,
    /// At least one report came in.
    heard: bool,
}
impl Screen {
    /// False if the TV refuses to report, or stops.
    fn hear(&mut self, status: &Value) -> bool {
        let Some(outputs) = status.get("video").and_then(Value::as_array) else {
            return status["returnValue"] != false;
        };
        self.heard = true;
        self.shown = outputs
            .iter()
            .find(|output| {
                output["sink"] == "MAIN"
                    && output["connected"] == true
                    && output["appId"] == APP
                    && output["sourceInput"]["width"]
                        .as_i64()
                        .is_some_and(|width| width > 0)
            })
            .map(|output| output["context"].as_str().unwrap_or_default().to_owned());
        if self.shown != self.stale {
            self.stale = None;
        }
        true
    }
    /// From here on, only another picture than the present one counts.
    fn expect_new(&mut self) {
        self.stale = self.shown.clone();
    }
    fn has_new(&self) -> bool {
        self.shown.is_some() && self.stale.is_none()
    }
}

#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
pub use tv::{Media, Source};
#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
mod tv {
    use super::Screen;
    use crate::{hw_wallpaper::log_transition_event, luna::Bus, player_backend::native::Native};
    use serde_json::json;
    use std::{
        ffi::{CString, c_char, c_void},
        path::{Path, PathBuf},
        sync::{
            Arc, Mutex, PoisonError,
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
        thread::JoinHandle,
        time::{Duration, Instant},
    };

    /// A clip without a picture after this long is given to NDL.
    const PICTURE_LIMIT: Duration = Duration::from_secs(12);
    /// The TV's first report on the picture comes at once, or not at all.
    const REPORT_LIMIT: Duration = Duration::from_secs(2);
    /// Time for the picture before to go away.
    const RELEASE_LIMIT: Duration = Duration::from_millis(800);
    /// Time Luma waits for the TV to let go of the clip when it quits.
    const QUIT_LIMIT: Duration = Duration::from_millis(1500);
    /// The TV may bind the window only once the clip plays, so it is placed
    /// again while there is no picture, then twice behind the still. Never
    /// later: the picture could be seen to change size.
    const PLACE_LAST: Duration = Duration::from_millis(150);
    const PLACE_AGAIN_MS: [u64; 4] = [1500, 3000, 5000, 8000];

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
            window: CString,
        },
        Close {
            session: u64,
        },
        /// The download of a looped clip has ended.
        Fetched {
            file: PathBuf,
            result: Result<(), Problem>,
        },
        Quit,
    }
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Problem {
        /// This player does not show the clip.
        NoPicture,
        /// The clip could not be downloaded: no player would do better.
        Offline,
    }
    #[derive(Clone, Copy, Default, PartialEq)]
    enum Phase {
        #[default]
        Waiting,
        Shown,
        Failed(Problem),
    }
    #[derive(Default)]
    struct Status {
        /// The session this is about.
        session: u64,
        phase: Phase,
        /// The last session the TV has let go of.
        closed: u64,
    }
    #[derive(Default)]
    struct Shared {
        status: Mutex<Status>,
        /// The session Luma wants now, 0 for none. Ahead of the commands.
        wanted: AtomicU64,
    }
    impl Shared {
        fn status(&self) -> std::sync::MutexGuard<'_, Status> {
            self.status.lock().unwrap_or_else(PoisonError::into_inner)
        }
        fn set(&self, session: u64, phase: Phase) {
            let mut status = self.status();
            status.session = session;
            status.phase = phase;
        }
    }
    struct Window {
        session: u64,
        id: CString,
        /// The clip's picture size.
        size: [i32; 2],
        since: Instant,
        placed: usize,
        /// When its picture came.
        shown: Option<Instant>,
        settled: bool,
    }
    /// The main thread's side: it owns the windows, as SDL reads the remote's
    /// keys while it makes one. The clips load on a thread of their own, which
    /// blocks until the TV answers.
    pub struct Media {
        native: Native,
        commands: mpsc::Sender<Command>,
        worker: Option<JoinHandle<()>>,
        shared: Arc<Shared>,
        windows: Vec<Window>,
        session: u64,
        open: bool,
    }
    impl Media {
        pub fn new() -> Option<Self> {
            let (commands, inbox) = mpsc::channel();
            let shared = Arc::new(Shared::default());
            let worker = std::thread::Builder::new()
                .name("luma-wallpaper".into())
                .spawn({
                    let (shared, commands) = (Arc::clone(&shared), commands.clone());
                    move || Worker::new(shared, commands).run(&inbox)
                })
                .ok()?;
            Some(Self {
                native: Native::load(),
                commands,
                worker: Some(worker),
                shared,
                windows: vec![],
                session: 0,
                open: false,
            })
        }
        fn phase(&self) -> Phase {
            let status = self.shared.status();
            if self.open && status.session == self.session {
                status.phase
            } else {
                Phase::Waiting
            }
        }
        fn place(&self, window: &CString, [width, height]: [i32; 2]) {
            if let Some(place) = self
                .native
                .sym::<unsafe extern "C" fn(*const c_char, i32, i32)>(b"luma_wall_place\0")
            {
                // SAFETY: the name of a window made by the same library.
                unsafe { place(window.as_ptr(), width, height) };
            }
        }
        pub fn open(&mut self, index: usize, source: Source) {
            self.close();
            self.session += 1;
            self.open = true;
            let session = self.session;
            self.shared.wanted.store(session, Ordering::Release);
            let Some(window) = self.native.window_create() else {
                self.shared.set(session, Phase::Failed(Problem::NoPicture));
                return;
            };
            let size = crate::video_catalog::all()[index].size;
            self.place(&window, size);
            self.windows.push(Window {
                session,
                id: window.clone(),
                size,
                since: Instant::now(),
                placed: 0,
                shown: None,
                settled: false,
            });
            let _ = self.commands.send(Command::Open {
                session,
                index,
                source,
                window,
            });
        }
        pub fn close(&mut self) {
            if std::mem::take(&mut self.open) {
                self.shared.wanted.store(0, Ordering::Release);
                let _ = self.commands.send(Command::Close {
                    session: self.session,
                });
            }
        }
        /// Call on every turn: places the window again, and removes those the
        /// TV has let go of.
        pub fn settle(&mut self) {
            if self.windows.is_empty() {
                return;
            }
            let closed = self.shared.status().closed;
            let (gone, mut kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.windows)
                .into_iter()
                .partition(|window| window.session <= closed);
            for window in gone {
                self.native.window_destroy(&window.id);
            }
            let shown = self.shown();
            for window in &mut kept {
                if !self.open || window.session != self.session || window.settled {
                    continue;
                }
                let due = match window.shown {
                    None if shown => {
                        window.shown = Some(Instant::now());
                        true
                    }
                    None => {
                        let due = PLACE_AGAIN_MS
                            .get(window.placed)
                            .is_some_and(|ms| window.since.elapsed() >= Duration::from_millis(*ms));
                        window.placed += usize::from(due);
                        due
                    }
                    Some(at) => {
                        window.settled = at.elapsed() >= PLACE_LAST;
                        window.settled
                    }
                };
                if due {
                    self.place(&window.id, window.size);
                }
            }
            self.windows = kept;
        }
        pub fn is_open(&self) -> bool {
            self.open
        }
        pub fn shown(&self) -> bool {
            self.phase() == Phase::Shown
        }
        pub fn failed(&self) -> bool {
            self.phase() == Phase::Failed(Problem::NoPicture)
        }
        pub fn offline(&self) -> bool {
            self.phase() == Phase::Failed(Problem::Offline)
        }
        /// The TV's main picture is free for another player.
        pub fn released(&self) -> bool {
            !self.open && self.shared.status().closed == self.session
        }
    }
    impl Drop for Media {
        fn drop(&mut self) {
            self.close();
            let _ = self.commands.send(Command::Quit);
            let since = Instant::now();
            while let Some(worker) = &self.worker {
                if worker.is_finished() {
                    break;
                }
                if since.elapsed() >= QUIT_LIMIT {
                    // The TV does not answer. It frees the clip with the
                    // process; its window must stay until then.
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            self.settle();
        }
    }

    enum Stage {
        /// Waits for the download of this file.
        Fetching(PathBuf),
        Playing {
            since: Instant,
            /// The TV has accepted the order to play.
            started: bool,
            shown: bool,
            /// The file played, if it is one of Luma's own.
            file: Option<PathBuf>,
        },
    }
    struct Current {
        session: u64,
        index: usize,
        window: CString,
        stage: Stage,
    }
    struct Worker {
        native: Native,
        client: *mut c_void,
        bus: Option<Bus>,
        /// The TV refused to report; asked again with the next clip.
        deaf: bool,
        screen: Screen,
        shared: Arc<Shared>,
        commands: mpsc::Sender<Command>,
        fetching: Option<PathBuf>,
        current: Option<Current>,
    }
    impl Worker {
        fn new(shared: Arc<Shared>, commands: mpsc::Sender<Command>) -> Self {
            Self {
                native: Native::load(),
                client: std::ptr::null_mut(),
                bus: None,
                deaf: false,
                screen: Screen::default(),
                shared,
                commands,
                fetching: None,
                current: None,
            }
        }
        fn listen(&mut self) {
            if self.bus.is_none() && !self.deaf {
                self.screen = Screen::default();
                self.bus = Bus::open().ok().and_then(|mut bus| {
                    bus.subscribe(
                        "luna://com.webos.service.videooutput/getStatus",
                        &json!({ "subscribe": true }),
                    )
                    .ok()?;
                    Some(bus)
                });
                self.deaf = self.bus.is_none();
            }
            for event in self.bus.as_mut().map(Bus::pump).unwrap_or_default() {
                if !self.screen.hear(&event) {
                    self.bus = None;
                    self.deaf = true;
                    return;
                }
            }
        }
        /// Waits a moment for the picture on screen to go away.
        fn wait_until_clear(&mut self) {
            let since = Instant::now();
            self.listen();
            while !self.deaf
                && (self.screen.shown.is_some() || !self.screen.heard)
                && since.elapsed() < RELEASE_LIMIT
            {
                std::thread::sleep(Duration::from_millis(10));
                self.listen();
            }
        }
        fn load(&mut self, uri: &str, window: &CString) -> bool {
            type Create = unsafe extern "C" fn() -> *mut c_void;
            type Load = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> i32;
            let Ok(uri) = CString::new(uri) else {
                return false;
            };
            if self.client.is_null()
                && let Some(create) = self.native.sym::<Create>(b"luma_wall_create\0")
            {
                // SAFETY: takes nothing; the client stays on this thread.
                self.client = unsafe { create() };
            }
            // SAFETY: a live client, and strings that outlive the call.
            !self.client.is_null()
                && self
                    .native
                    .sym::<Load>(b"luma_wall_load\0")
                    .is_some_and(|load| unsafe {
                        load(self.client, uri.as_ptr(), window.as_ptr()) != 0
                    })
        }
        fn play(&self) -> bool {
            self.native
                .sym::<unsafe extern "C" fn(*mut c_void) -> i32>(b"luma_wall_play\0")
                // SAFETY: checks for a missing client itself.
                .is_some_and(|play| unsafe { play(self.client) != 0 })
        }
        fn client_call(&self, name: &[u8]) {
            if let Some(call) = self.native.sym::<unsafe extern "C" fn(*mut c_void)>(name) {
                // SAFETY: as in `play`.
                unsafe { call(self.client) };
            }
        }
        fn fail(&mut self, problem: Problem) {
            if let Some(clip) = &self.current {
                log_transition_event(
                    clip.index,
                    match problem {
                        Problem::NoPicture => "media_no_picture",
                        Problem::Offline => "media_offline",
                    },
                );
                self.shared.set(clip.session, Phase::Failed(problem));
            }
        }
        /// Downloads on another thread: this one must answer meanwhile.
        fn fetch(&mut self, url: String, file: PathBuf, seconds: u32) {
            if self.fetching.as_ref() == Some(&file) {
                return;
            }
            let commands = self.commands.clone();
            self.fetching = Some(file.clone());
            let target = file.clone();
            let started = std::thread::Builder::new()
                .name("luma-loop-fetch".into())
                .spawn(move || {
                    let result = save_loop(&url, &target, seconds);
                    let _ = commands.send(Command::Fetched {
                        file: target,
                        result,
                    });
                });
            if started.is_err() {
                let _ = self.commands.send(Command::Fetched {
                    file,
                    result: Err(Problem::NoPicture),
                });
            }
        }
        /// Loads the current clip, unless Luma wants another one by now.
        fn show(&mut self, uri: &str, file: Option<PathBuf>) {
            let Some(mut clip) = self.current.take() else {
                return;
            };
            if self.shared.wanted.load(Ordering::Acquire) != clip.session {
                // Its Close is on the way.
                self.current = Some(clip);
                return;
            }
            self.deaf = false;
            self.wait_until_clear();
            self.screen.expect_new();
            // The wait left time for a film or another app to start.
            let wanted = self.shared.wanted.load(Ordering::Acquire) == clip.session;
            let loaded = wanted && self.load(uri, &clip.window);
            clip.stage = Stage::Playing {
                since: Instant::now(),
                started: loaded && self.play(),
                shown: false,
                file,
            };
            log_transition_event(clip.index, "media_loaded");
            self.current = Some(clip);
            if wanted && !loaded {
                self.fail(Problem::NoPicture);
            }
        }
        fn watch(&mut self) {
            if matches!(
                self.current,
                None | Some(Current {
                    stage: Stage::Fetching(_),
                    ..
                })
            ) {
                return;
            }
            self.listen();
            let started_now = matches!(
                self.current,
                Some(Current {
                    stage: Stage::Playing { started: false, .. },
                    ..
                })
            ) && self.play();
            let Some(clip) = &mut self.current else {
                return;
            };
            let Stage::Playing {
                since,
                started,
                shown,
                file,
            } = &mut clip.stage
            else {
                return;
            };
            *started |= started_now;
            if *shown {
                if !self.deaf && self.screen.heard && self.screen.shown.is_none() {
                    self.fail(Problem::NoPicture);
                }
            } else if self.screen.has_new() {
                *shown = true;
                log_transition_event(clip.index, "media_shown");
                self.shared.set(clip.session, Phase::Shown);
            } else if self.deaf || !self.screen.heard && since.elapsed() >= REPORT_LIMIT {
                self.fail(Problem::NoPicture);
            } else if since.elapsed() >= PICTURE_LIMIT {
                if let Some(file) = file {
                    // Perhaps damaged: downloaded again next time.
                    let _ = std::fs::remove_file(file);
                }
                self.fail(Problem::NoPicture);
            }
        }
        fn close(&mut self) {
            if let Some(clip) = self.current.take()
                && matches!(clip.stage, Stage::Playing { .. })
            {
                self.client_call(b"luma_wall_unload\0");
                self.wait_until_clear();
                log_transition_event(clip.index, "media_closed");
            }
        }
        fn run(mut self, inbox: &mpsc::Receiver<Command>) {
            loop {
                let wait = match &self.current {
                    Some(Current {
                        session,
                        stage: Stage::Playing { shown, .. },
                        ..
                    }) => {
                        let failed = {
                            let status = self.shared.status();
                            status.session == *session && matches!(status.phase, Phase::Failed(_))
                        };
                        // Failed: only its Close is left. Shown: watch that
                        // the picture stays.
                        (!failed).then(|| Duration::from_millis(if *shown { 500 } else { 15 }))
                    }
                    _ => None,
                };
                let command = match wait {
                    None => inbox
                        .recv()
                        .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                    Some(wait) => inbox.recv_timeout(wait),
                };
                match command {
                    Ok(Command::Open {
                        session,
                        index,
                        source,
                        window,
                    }) => {
                        self.close();
                        self.shared.set(session, Phase::Waiting);
                        log_transition_event(index, "media_open");
                        self.current = Some(Current {
                            session,
                            index,
                            window,
                            stage: match &source {
                                Source::Stream(_) => Stage::Fetching(PathBuf::new()),
                                Source::Loop { file, .. } => Stage::Fetching(file.clone()),
                            },
                        });
                        match source {
                            Source::Stream(url) => self.show(&url, None),
                            Source::Loop { file, .. } if crate::loop_mp4::is_whole(&file) => {
                                self.show(&address(&file), Some(file));
                            }
                            Source::Loop { url, file, seconds } => self.fetch(url, file, seconds),
                        }
                    }
                    Ok(Command::Close { session }) => {
                        self.close();
                        self.shared.status().closed = session;
                    }
                    Ok(Command::Fetched { file, result }) => {
                        self.fetching = None;
                        if !matches!(&self.current, Some(Current { stage: Stage::Fetching(waits), .. }) if *waits == file)
                        {
                            continue;
                        }
                        match result {
                            Ok(()) => self.show(&address(&file), Some(file)),
                            Err(problem) => self.fail(problem),
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => self.watch(),
                    Ok(Command::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        self.close();
                        self.client_call(b"luma_wall_destroy\0");
                        return;
                    }
                }
            }
        }
    }
    fn address(file: &Path) -> String {
        format!("file://{}", file.display())
    }
    fn save_loop(url: &str, file: &Path, seconds: u32) -> Result<(), Problem> {
        let clip = crate::video_catalog::download_clip(url).map_err(|error| {
            eprintln!("Video wallpaper: {error}");
            Problem::Offline
        })?;
        crate::loop_mp4::looped(&clip, seconds)
            .ok_or_else(|| "this clip cannot be looped".to_owned())
            .and_then(|looped| crate::video_catalog::store(&looped, file))
            .map_err(|error| {
                eprintln!("Video wallpaper: {error}");
                Problem::NoPicture
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(app: &str, connected: bool, width: i32, context: &str) -> Value {
        json!({ "video": [
            { "sink": "MAIN", "connected": connected, "appId": app, "context": context,
              "sourceInput": { "width": width, "height": 1080 } },
            { "sink": "SUB0", "connected": false, "appId": "unknown",
              "sourceInput": { "width": 0, "height": 0 } },
        ] })
    }
    #[test]
    fn only_lumas_own_picture_counts() {
        for (report, shown) in [
            (status(APP, true, 1920, "a"), true),
            (status(APP, false, 1920, "a"), false),
            (status(APP, true, 0, "a"), false),
            (status("netflix", true, 1920, "a"), false),
        ] {
            let mut screen = Screen::default();
            assert!(screen.hear(&report));
            assert_eq!(screen.has_new(), shown, "{report}");
        }
    }
    #[test]
    fn the_picture_before_is_not_the_new_clip() {
        let mut screen = Screen::default();
        screen.hear(&status(APP, true, 1920, "film"));
        screen.expect_new();
        screen.hear(&status(APP, true, 1920, "film"));
        assert!(!screen.has_new());
        // Another pipeline took over without a gap.
        screen.hear(&status(APP, true, 1920, "clip"));
        assert!(screen.has_new());
        // The same one, after a gap.
        screen.expect_new();
        screen.hear(&status(APP, false, 0, ""));
        assert!(!screen.has_new());
        screen.hear(&status(APP, true, 1920, "clip"));
        assert!(screen.has_new());
    }
    #[test]
    fn a_refused_report_is_noticed() {
        let mut screen = Screen::default();
        assert!(screen.hear(&json!({ "returnValue": true, "subscribed": true })));
        assert!(!screen.heard);
        assert!(!screen.hear(&json!({ "returnValue": false, "errorText": "denied" })));
    }
}

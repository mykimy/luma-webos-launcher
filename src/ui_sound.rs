//! Quiet Apple TV-style navigation clicks, synthesized at start-up.
//! No audio assets: two short damped tones are rendered once into PCM.

use sdl2::{
    AudioSubsystem,
    audio::{AudioQueue, AudioSpecDesired},
};
use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::Duration,
};

const RATE: i32 = 48_000;
/// An open output plays silence between clicks: on a webOS 11 TV that took
/// about 2.5% of a core, also with Luma behind another app. A paused one does
/// the same, so it is closed. Opening it again takes a few milliseconds.
const IDLE: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sound {
    Tick,
    Select,
}

pub struct UiSound {
    sounds: mpsc::Sender<Sound>,
}

/// SDL's audio, on its way to the thread that plays the sounds.
struct Moved(AudioSubsystem);
// SAFETY: the crate marks it !Send as a precaution. SDL's audio calls are not
// tied to the thread that started it, and after the move only that one thread
// opens, fills and closes outputs; nothing else in Luma uses SDL audio.
unsafe impl Send for Moved {}
impl Moved {
    fn arrive(self) -> AudioSubsystem {
        self.0
    }
}

/// Plays each sound on an output that is open only while sounds come.
fn run<Output>(
    sounds: &Receiver<Sound>,
    idle: Duration,
    mut open: impl FnMut() -> Option<Output>,
    mut play: impl FnMut(&Output, Sound),
) {
    while let Ok(first) = sounds.recv() {
        let Some(output) = open() else {
            continue;
        };
        play(&output, first);
        loop {
            match sounds.recv_timeout(idle) {
                Ok(sound) => play(&output, sound),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// A soft "tock": a high partial for the click, a low one for body,
/// both with a 1 ms attack and fast exponential decay.
fn tone(high: f32, low: f32, decay_ms: f32, gain: f32) -> Vec<i16> {
    let length = (RATE as f32 * decay_ms * 5. / 1000.) as usize;
    (0..length)
        .map(|n| {
            let t = n as f32 / RATE as f32;
            let attack = (t / 0.001).min(1.);
            let body = (-t / (decay_ms / 1000.)).exp();
            let click = (-t / (decay_ms / 2500.)).exp();
            let wave = 0.6 * (std::f32::consts::TAU * high * t).sin() * click
                + 0.4 * (std::f32::consts::TAU * low * t).sin() * body;
            (wave * attack * gain * i16::MAX as f32) as i16
        })
        .collect()
}

impl UiSound {
    pub fn new(sdl: &sdl2::Sdl) -> Option<Self> {
        let audio = Moved(sdl.audio().ok()?);
        let spec = AudioSpecDesired {
            freq: Some(RATE),
            channels: Some(1),
            samples: Some(512),
        };
        let tick = tone(2100., 420., 9., 0.10);
        let select = tone(1500., 300., 14., 0.13);
        let (sender, sounds) = mpsc::channel();
        // Closing waits for the output to drain, about 25 ms: not for the
        // thread that draws.
        std::thread::Builder::new()
            .name("luma-sound".into())
            .spawn(move || {
                let audio = audio.arrive();
                let open = || {
                    let queue = audio.open_queue::<i16, _>(None, &spec).ok()?;
                    queue.resume();
                    Some(queue)
                };
                run(&sounds, IDLE, open, |queue: &AudioQueue<i16>, sound| {
                    // Rapid moves restart the click instead of stacking a backlog.
                    queue.clear();
                    let _ = queue.queue_audio(match sound {
                        Sound::Tick => &tick,
                        Sound::Select => &select,
                    });
                });
                // Luma is closing: leave SDL's shutdown to the main thread.
                std::mem::forget(audio);
            })
            .ok()?;
        Some(Self { sounds: sender })
    }

    pub fn tick(&self) {
        let _ = self.sounds.send(Sound::Tick);
    }

    pub fn select(&self) {
        let _ = self.sounds.send(Sound::Select);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Mutex},
        thread,
    };

    /// Logs when it is closed.
    struct Output(Arc<Mutex<Vec<&'static str>>>);
    impl Drop for Output {
        fn drop(&mut self) {
            self.0.lock().unwrap().push("close");
        }
    }

    #[test]
    fn the_output_is_open_only_while_sounds_come() {
        let log = Arc::new(Mutex::new(vec![]));
        let (sender, sounds) = mpsc::channel();
        let player = thread::spawn({
            let log = log.clone();
            move || {
                let open = || {
                    log.lock().unwrap().push("open");
                    Some(Output(log.clone()))
                };
                run(&sounds, Duration::from_millis(200), open, |_, sound| {
                    log.lock().unwrap().push(match sound {
                        Sound::Tick => "tick",
                        Sound::Select => "select",
                    });
                });
            }
        });
        let wait_for = |count: usize| {
            for _ in 0..500 {
                if log.lock().unwrap().len() >= count {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("still {:?}", log.lock().unwrap());
        };
        // Nothing is opened before the first sound.
        thread::sleep(Duration::from_millis(50));
        assert!(log.lock().unwrap().is_empty());
        sender.send(Sound::Tick).unwrap();
        sender.send(Sound::Select).unwrap();
        wait_for(4);
        sender.send(Sound::Tick).unwrap();
        wait_for(7);
        drop(sender);
        player.join().unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            ["open", "tick", "select", "close", "open", "tick", "close"]
        );
    }
}

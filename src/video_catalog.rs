//! Source metadata and stable-id selection for streaming wallpapers.
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

#[derive(Debug, Deserialize)]
pub struct Video {
    pub name: String,
    pub source: String,
    /// Streamed by the hardware wallpaper on the TV.
    #[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
    pub url: String,
    pub id: String,
    pub category: String,
    /// A short seamless loop: replayed from memory after one download. Its
    /// entry in `video_durations.json` is its turn in the rotation, not its length.
    #[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
    #[serde(default)]
    pub looped: bool,
    /// Carries a sound track, which only NDL leaves out.
    #[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
    #[serde(default)]
    pub sound: bool,
    /// Width and height of its picture, where not 1920 x 1080.
    #[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
    #[serde(default = "full_hd")]
    pub size: [i32; 2],
    /// Its first frame, for a clip whose licence keeps it out of the package.
    #[serde(default)]
    pub still_url: Option<String>,
}
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
fn full_hd() -> [i32; 2] {
    [1920, 1080]
}
static STILL_FOLDER: OnceLock<PathBuf> = OnceLock::new();
/// Where downloaded stills are kept. Without it, none is used or fetched.
pub fn keep_stills_in(folder: PathBuf) {
    let _ = STILL_FOLDER.set(folder);
}
fn still_file(index: usize) -> Option<(&'static str, PathBuf)> {
    let video = all().get(index)?;
    let url = video.still_url.as_deref()?;
    Some((url, STILL_FOLDER.get()?.join(format!("{}.jpg", video.id))))
}
static FETCHING: AtomicBool = AtomicBool::new(false);
/// The clip whose still was fetched since the last `fetch_still` call.
static NEW_STILL: AtomicUsize = AtomicUsize::new(usize::MAX);
/// The same for a still taken from the clip itself.
static NEW_PICTURE: AtomicUsize = AtomicUsize::new(usize::MAX);
/// This TV could not decode a clip: not tried again until Luma restarts.
static NO_DECODER: AtomicBool = AtomicBool::new(false);
/// Where the first picture of a downloaded clip is kept. It replaces `still`.
fn picture_file(still: &Path) -> PathBuf {
    still.with_extension("first.jpg")
}
/// The downloaded still of a clip. One that lands while its clip is on screen
/// waits for the next `fetch_still`: the picture being shown was decoded ahead
/// of time, and a swap would decode the new one in the middle of a frame.
pub fn downloaded_still(index: usize) -> Option<String> {
    let (_, still) = still_file(index)?;
    [(picture_file(&still), &NEW_PICTURE), (still, &NEW_STILL)]
        .into_iter()
        .find(|(path, new)| new.load(Ordering::Acquire) != index && path.is_file())
        .map(|(path, _)| path.to_string_lossy().into_owned())
}
/// Gets the still of a clip that has none in the package, once: the clip's own
/// first picture if the clip is on the TV already, a download until then. A
/// failed download is tried again on the next call. Call before the stills are decoded ahead.
pub fn fetch_still(index: usize) {
    if !FETCHING.load(Ordering::Acquire) {
        NEW_STILL.store(usize::MAX, Ordering::Release);
        NEW_PICTURE.store(usize::MAX, Ordering::Release);
    }
    let Some((url, path)) = still_file(index) else {
        return;
    };
    if picture_file(&path).is_file() {
        // Only now: until this call, the downloaded one was still shown.
        if NEW_PICTURE.load(Ordering::Acquire) != index {
            let _ = std::fs::remove_file(&path);
        }
        return;
    }
    let clip = clip_on_disk(index).filter(|_| !NO_DECODER.load(Ordering::Acquire));
    if clip.is_none() && path.is_file() || FETCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    if clip.is_some() {
        &NEW_PICTURE
    } else {
        &NEW_STILL
    }
    .store(index, Ordering::Release);
    let started = std::thread::Builder::new()
        .name("luma-still-fetch".into())
        .spawn(move || {
            let result = match clip {
                Some(clip) => take_picture(&clip, &path)
                    .inspect_err(|_| NO_DECODER.store(true, Ordering::Release)),
                None => download(url).and_then(|bytes| store_still(&bytes, &path)),
            };
            if let Err(error) = result {
                eprintln!("Wallpaper still: {error}");
            }
            FETCHING.store(false, Ordering::Release);
        });
    if started.is_err() {
        FETCHING.store(false, Ordering::Release);
    }
}
/// The file of a looped clip, once it is downloaded.
#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
fn clip_on_disk(index: usize) -> Option<PathBuf> {
    loop_file(index).filter(|file| crate::loop_mp4::is_whole(file))
}
#[cfg(not(all(feature = "webos", target_os = "linux", target_arch = "arm")))]
fn clip_on_disk(_: usize) -> Option<PathBuf> {
    None
}
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
fn take_picture(clip: &Path, still: &Path) -> Result<(), String> {
    let file = std::fs::read(clip).map_err(|error| error.to_string())?;
    let picture = crate::first_picture::of(&file).ok_or("this TV cannot decode the clip")?;
    drop(file);
    store_picture(picture.into(), &picture_file(still))
}
#[cfg(not(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm"))))]
fn take_picture(_: &Path, _: &Path) -> Result<(), String> {
    Err("only on the TV".into())
}
fn download(url: &str) -> Result<Vec<u8>, String> {
    fetch(url, 4 * 1024 * 1024, 20)
}
/// A whole looped clip; these are short.
#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
pub fn download_clip(url: &str) -> Result<Vec<u8>, String> {
    fetch(url, 32 * 1024 * 1024, 90)
}
/// Where the rewritten file of a looped clip is kept, beside the stills.
#[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
pub fn loop_file(index: usize) -> Option<PathBuf> {
    let video = all().get(index).filter(|video| video.looped)?;
    let folder = STILL_FOLDER.get()?.with_file_name("video-loops");
    Some(folder.join(format!("{}.mp4", video.id)))
}
fn fetch(url: &str, limit: u64, seconds: u64) -> Result<Vec<u8>, String> {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(seconds)))
        .build()
        .new_agent()
        .get(url)
        .call()
        .map_err(|error| error.to_string())?
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|error| error.to_string())
}
/// Saved at 1080p like the packaged stills: a 4K JPEG is slow to decode.
fn store_still(bytes: &[u8], path: &Path) -> Result<(), String> {
    let image = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    store_picture(image, path)
}
fn store_picture(image: image::DynamicImage, path: &Path) -> Result<(), String> {
    let image = image
        .resize_exact(1920, 1080, image::imageops::FilterType::Triangle)
        .into_rgb8();
    let mut jpeg = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 92)
        .encode_image(&image)
        .map_err(|error| error.to_string())?;
    store(&jpeg, path)
}
pub fn store(bytes: &[u8], path: &Path) -> Result<(), String> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    // Under its name only once complete.
    let partial = path.with_extension("part");
    let written = std::fs::File::create(&partial)
        .and_then(|mut file| {
            std::io::Write::write_all(&mut file, bytes)?;
            // On the disk before it gets its name: a power cut would leave
            // an empty file that looks complete.
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&partial, path));
    if written.is_err() {
        // A full disk must not stay full: the settings are saved there too.
        let _ = std::fs::remove_file(&partial);
    }
    written.map_err(|error| error.to_string())
}
/// Catalog size before preferences recorded `known_clips`.
pub const CLIPS_BEFORE_TRACKING: usize = 289;
pub const ALL_SOURCES: u8 = 0b11111;
pub const FILTERS: [(&str, &str); 6] = [
    ("All", ""),
    ("Apple", "Apple"),
    ("Amazon", "Amazon"),
    ("Aerial Community", "Community (Aerial)"),
    ("RobinFrcd", "Community (RobinFrcd)"),
    ("Clean Your TV", "Clean Your TV"),
];

pub fn all() -> &'static [Video] {
    static VIDEOS: OnceLock<Vec<Video>> = OnceLock::new();
    VIDEOS.get_or_init(|| {
        serde_json::from_str(include_str!("video_catalog.json"))
            .expect("The wallpaper catalog must be valid JSON")
    })
}
pub fn source_bit(filter_index: usize) -> Option<u8> {
    match filter_index {
        0 => Some(ALL_SOURCES),
        1..=5 => Some(1 << (filter_index - 1)),
        _ => None,
    }
}
pub fn filtered(mask: u8) -> Vec<usize> {
    all()
        .iter()
        .enumerate()
        .filter_map(|(i, video)| {
            let bit = match video.source.as_str() {
                "Apple" => 1,
                "Amazon" => 2,
                "Community (Aerial)" => 4,
                "Community (RobinFrcd)" => 8,
                "Clean Your TV" => 16,
                _ => 0,
            };
            (mask & bit != 0).then_some(i)
        })
        .collect()
}
pub fn display_filter(filter_index: usize) -> Vec<usize> {
    filtered(source_bit(filter_index).unwrap_or(ALL_SOURCES))
}
pub fn selected(excluded: &BTreeSet<String>) -> Vec<usize> {
    all()
        .iter()
        .enumerate()
        .filter_map(|(i, v)| (!excluded.contains(&v.id)).then_some(i))
        .collect()
}
pub fn selected_count(excluded: &BTreeSet<String>) -> usize {
    all().len() - all().iter().filter(|v| excluded.contains(&v.id)).count()
}
pub fn toggle(excluded: &mut BTreeSet<String>, index: usize) -> bool {
    let Some(video) = all().get(index) else {
        return false;
    };
    if excluded.contains(&video.id) {
        excluded.remove(&video.id)
    } else if selected_count(excluded) > 1 {
        excluded.insert(video.id.clone())
    } else {
        false
    }
}
pub fn groups(filter: usize) -> Vec<(String, String, Vec<usize>)> {
    let mut result: Vec<(String, String, Vec<usize>)> = vec![];
    for index in display_filter(filter) {
        let v = &all()[index];
        if let Some(group) = result
            .iter_mut()
            .find(|g| g.0 == v.source && g.1 == v.category)
        {
            group.2.push(index);
        } else {
            result.push((v.source.clone(), v.category.clone(), vec![index]));
        }
    }
    result
}
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
pub fn duration_seconds(index: usize) -> Option<f64> {
    static DURATIONS: OnceLock<Vec<Option<f64>>> = OnceLock::new();
    DURATIONS
        .get_or_init(|| {
            serde_json::from_str(include_str!("video_durations.json"))
                .expect("Invalid clip-duration manifest")
        })
        .get(index)
        .copied()
        .flatten()
}
/// A looped clip never ends by itself: once it has had its turn, the rotation
/// moves on to `next`, unless it is the only clip selected. Without a listed
/// turn it yields at once rather than never.
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
pub fn loop_turn_over(index: usize, played_seconds: f64, next: Option<usize>) -> bool {
    all().get(index).is_some_and(|v| v.looped)
        && duration_seconds(index).is_none_or(|turn| played_seconds >= turn)
        && next.is_some_and(|next| next != index)
}
fn shuffled(mut items: Vec<usize>, seed: u64, last: Option<usize>) -> Vec<usize> {
    let mut rng = seed.wrapping_add(0x9e3779b97f4a7c15);
    for i in (1..items.len()).rev() {
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        let j = (rng.wrapping_mul(0x2545f4914f6cdd1d) % (i + 1) as u64) as usize;
        items.swap(i, j);
    }
    if items.len() > 1 && last == items.first().copied() {
        items.swap(0, 1);
    }
    items
}
pub fn playlist(excluded: &BTreeSet<String>, shuffle: bool, seed: u64) -> Vec<usize> {
    let items = selected(excluded);
    if !shuffle {
        return items;
    }
    if items.len() == 2 {
        return shuffled(items, 0, None);
    }
    let previous_last = if seed == 0 {
        None
    } else {
        shuffled(items.clone(), seed.wrapping_sub(1), None)
            .last()
            .copied()
    };
    shuffled(items, seed, previous_last)
}
pub fn selection_version(excluded: &BTreeSet<String>) -> u64 {
    let mut hasher = DefaultHasher::new();
    excluded.hash(&mut hasher);
    hasher.finish()
}

#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NextChoiceKey {
    pub current: usize,
    pub selection_version: u64,
    pub shuffle: bool,
    pub seed: u64,
}
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
impl NextChoiceKey {
    pub fn new(current: usize, excluded: &BTreeSet<String>, shuffle: bool, seed: u64) -> Self {
        Self {
            current,
            selection_version: selection_version(excluded),
            shuffle,
            seed,
        }
    }
}

#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
#[derive(Default, Debug)]
pub struct NextChoiceCache {
    key: Option<NextChoiceKey>,
    value: Option<Option<(usize, u64)>>,
}
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
impl NextChoiceCache {
    #[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
    pub fn key(&self) -> Option<NextChoiceKey> {
        self.key
    }

    /// Next clip as of the last `resolve`.
    #[cfg(all(feature = "webos", target_os = "linux", target_arch = "arm"))]
    pub fn latest(&self) -> Option<usize> {
        self.value.flatten().map(|(next, _)| next)
    }

    pub fn resolve<F>(&mut self, key: NextChoiceKey, compute: F) -> Option<(usize, u64)>
    where
        F: FnOnce() -> Option<(usize, u64)>,
    {
        if self.key == Some(key) {
            return self.value.flatten();
        }
        let value = compute();
        self.key = Some(key);
        self.value = Some(value);
        value
    }
}

/// Return both the exact prefetch target and the seed used at the next cycle.
pub fn next_choice(
    current: usize,
    excluded: &BTreeSet<String>,
    shuffle: bool,
    seed: u64,
) -> Option<(usize, u64)> {
    let items = playlist(excluded, shuffle, seed);
    if items.is_empty() {
        return None;
    }
    match items.iter().position(|&i| i == current) {
        Some(pos) if pos + 1 < items.len() => Some((items[pos + 1], seed)),
        Some(_) if shuffle => {
            let next_seed = seed.wrapping_add(1);
            Some((
                shuffled(selected(excluded), next_seed, Some(current))[0],
                next_seed,
            ))
        }
        Some(_) => Some((items[0], seed)),
        // If the current item was excluded, restart from the active playlist.
        // This preserves shuffle order instead of falling back to catalog order.
        None => Some((items[0], seed)),
    }
}
pub fn next_index(
    current: usize,
    excluded: &BTreeSet<String>,
    shuffle: bool,
    seed: u64,
) -> Option<usize> {
    next_choice(current, excluded, shuffle, seed).map(|(index, _)| index)
}

/// Previous clip in the active playlist (wraps to the last one).
pub fn prev_index(
    current: usize,
    excluded: &BTreeSet<String>,
    shuffle: bool,
    seed: u64,
) -> Option<usize> {
    let items = playlist(excluded, shuffle, seed);
    let pos = items.iter().position(|&i| i == current)?;
    Some(items[(pos + items.len() - 1) % items.len()])
}

/// Hardware feed schedule, in nanoseconds since the decoder session started.
/// H.264 can be prefetched, but HEVC follows its original decode clock.
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
pub fn video_feed_schedule_ns(decode_ns: u64, is_h264: bool, lead_ms: u64) -> u64 {
    if is_h264 {
        decode_ns.saturating_sub(lead_ms.saturating_mul(1_000_000))
    } else {
        decode_ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefetch_duration_metadata_matches_catalog() {
        assert!(duration_seconds(0).is_some_and(|v| v > 60.0));
        assert!(duration_seconds(139).is_some_and(|v| v > 45.0));
        assert!(duration_seconds(251).is_some_and(|v| v > 45.0));
        assert!(duration_seconds(271).is_some_and(|v| v > 45.0));
        assert_eq!(duration_seconds(290), None);
    }
    #[test]
    fn h264_timing_does_not_wrap_and_amazon_remains_unchanged() {
        assert_eq!(video_feed_schedule_ns(0, true, 250), 0);
        assert_eq!(video_feed_schedule_ns(100_000_000, true, 250), 0);
        assert_eq!(video_feed_schedule_ns(500_000_000, true, 250), 250_000_000);
        assert_eq!(video_feed_schedule_ns(500_000_000, true, 0), 500_000_000);
        assert_eq!(video_feed_schedule_ns(500_000_000, true, 1000), 0);
        assert_eq!(
            video_feed_schedule_ns(500_000_000, false, 1000),
            500_000_000
        );
        assert_eq!(video_feed_schedule_ns(u64::MAX, true, u64::MAX), 0);
    }
    #[test]
    fn metadata() {
        assert_eq!(all().len(), 290);
        assert_eq!(filtered(ALL_SOURCES).len(), 290);
        assert_eq!(filtered(1).len(), 139);
        assert_eq!(filtered(2).len(), 112);
        assert_eq!(filtered(4).len(), 20);
        assert_eq!(filtered(8).len(), 18);
        assert_eq!(filtered(16), [289]);
        assert_eq!(filtered(2 | 4).len(), 132);
        assert!(all().iter().all(|v| v.url.starts_with("https://")));
        assert_eq!(
            groups(1)
                .iter()
                .map(|g| (g.1.as_str(), g.2.len()))
                .collect::<Vec<_>>(),
            vec![
                ("Space", 23),
                ("Landscapes", 65),
                ("Cities", 30),
                ("Underwater", 21)
            ]
        );
        assert_eq!(
            all().iter().map(|v| &v.id).collect::<BTreeSet<_>>().len(),
            290
        );
        assert!(duration_seconds(0).is_some_and(|v| v > 60.0));
        assert!(duration_seconds(139).is_some_and(|v| v > 45.0));
        assert!(duration_seconds(251).is_some_and(|v| v > 45.0));
        assert!(duration_seconds(271).is_some_and(|v| v > 45.0));
        assert_eq!(duration_seconds(290), None);
    }
    #[test]
    fn selection_and_migration() {
        let mut excluded = BTreeSet::new();
        for i in filtered(ALL_SOURCES) {
            if !filtered(4).contains(&i) {
                excluded.insert(all()[i].id.clone());
            }
        }
        assert_eq!(selected_count(&excluded), 20);
        assert!(toggle(&mut excluded, 251));
        assert_eq!(selected_count(&excluded), 19);
        let mut last = BTreeSet::new();
        for i in 1..290 {
            last.insert(all()[i].id.clone());
        }
        assert!(!toggle(&mut last, 0));
    }
    #[test]
    fn downloaded_still_is_saved_at_1080p_and_never_half_written() {
        assert!(all()[289].still_url.is_some());
        let folder = std::env::temp_dir().join(format!("luma-still-{}", std::process::id()));
        let path = folder.join("clip.mp4.jpg");
        let mut source = std::io::Cursor::new(vec![]);
        image::RgbImage::from_pixel(384, 216, image::Rgb([90, 40, 160]))
            .write_to(&mut source, image::ImageFormat::Png)
            .unwrap();
        assert!(store_still(b"<html>not found</html>", &path).is_err());
        assert!(!path.exists());
        store_still(source.get_ref(), &path).unwrap();
        assert_eq!(image::image_dimensions(&path).unwrap(), (1920, 1080));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }
    #[test]
    fn looped_clip_yields_after_its_turn_unless_it_is_alone() {
        assert!(all()[289].looped);
        assert!(!loop_turn_over(289, 119., Some(0)));
        assert!(loop_turn_over(289, 120., Some(0)));
        // Ordinary clips end with their own stream.
        assert!(!loop_turn_over(0, 9_999., Some(1)));
        let alone = all()[..289].iter().map(|v| v.id.clone()).collect();
        for shuffle in [false, true] {
            let next = next_index(289, &alone, shuffle, 7);
            assert!(!loop_turn_over(289, 9_999., next));
        }
    }
    #[test]
    fn a_failed_save_leaves_nothing_behind() {
        let folder = std::env::temp_dir().join(format!("luma-store-{}", std::process::id()));
        let target = folder.join("clip.mp4");
        store(b"clip", &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"clip");
        // A folder in the way: the file cannot get its name.
        let taken = folder.join("taken.mp4");
        std::fs::create_dir_all(taken.join("full")).unwrap();
        assert!(store(b"clip", &taken).is_err());
        assert!(!folder.join("taken.part").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
    #[test]
    fn clips_of_another_size_say_so() {
        for clip in all() {
            let uhd = clip.url.contains("4k") || clip.url.contains("2160");
            assert_eq!(clip.size == [3840, 2160], uhd, "{}", clip.id);
        }
    }
    #[test]
    fn every_clip_has_a_length_and_one_has_sound() {
        // The media player reports no end: the length is what ends a clip.
        assert!((0..all().len()).all(|i| duration_seconds(i).is_some_and(|s| s > 1.)));
        let with_sound: Vec<_> = (0..all().len()).filter(|i| all()[*i].sound).collect();
        assert_eq!(with_sound, [275]);
    }
    #[test]
    fn every_looped_clip_has_a_turn() {
        for (index, clip) in all().iter().enumerate().filter(|(_, v)| v.looped) {
            assert!(duration_seconds(index).is_some(), "{}", clip.name);
        }
    }
    #[test]
    fn shuffle_cycles_and_prefetch_target() {
        let ex = BTreeSet::new();
        let order = playlist(&ex, true, 123);
        assert_eq!(order.len(), 290);
        assert_eq!(order.iter().copied().collect::<BTreeSet<_>>().len(), 290);
        for pair in order.windows(2) {
            assert_eq!(next_index(pair[0], &ex, true, 123), Some(pair[1]));
        }
        let (next, new_seed) = next_choice(*order.last().unwrap(), &ex, true, 123).unwrap();
        assert_eq!(new_seed, 124);
        assert_ne!(next, *order.last().unwrap());
        assert_eq!(
            next_index(*order.last().unwrap(), &ex, true, 123),
            Some(next)
        );
        let mut ex = BTreeSet::new();
        ex.insert(all()[1].id.clone());
        assert_eq!(next_index(0, &ex, false, 0), Some(2));
    }

    #[test]
    fn excluded_current_restarts_from_the_active_shuffled_playlist() {
        let mut excluded = BTreeSet::new();
        excluded.insert(all()[0].id.clone());
        let order = playlist(&excluded, true, 77);
        assert!(!order.is_empty());
        assert_eq!(next_index(0, &excluded, true, 77), Some(order[0]));
    }

    #[test]
    fn next_choice_cache_only_computes_when_its_key_changes() {
        use std::cell::Cell;

        let excluded = BTreeSet::new();
        let key = NextChoiceKey::new(0, &excluded, true, 123);
        let mut cache = NextChoiceCache::default();
        let calls = Cell::new(0);
        let first = cache.resolve(key, || {
            calls.set(calls.get() + 1);
            next_choice(0, &excluded, true, 123)
        });
        let second = cache.resolve(key, || {
            calls.set(calls.get() + 1);
            next_choice(0, &excluded, true, 123)
        });
        assert_eq!(first, second);
        assert_eq!(calls.get(), 1);

        let changed = NextChoiceKey::new(0, &excluded, false, 123);
        let _ = cache.resolve(changed, || {
            calls.set(calls.get() + 1);
            next_choice(0, &excluded, false, 123)
        });
        assert_eq!(calls.get(), 2);
    }
}

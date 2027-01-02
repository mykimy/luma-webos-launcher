//! The first picture of an H.264 clip, decoded by the TV's own libavcodec.
//!
//! For a clip whose licence keeps its still out of the package. The clip is
//! on the TV already, and its own picture matches it better than a separate one.
use crate::loop_mp4::{be32, boxes, find};
use image::RgbImage;
use std::ffi::{CString, c_char, c_int, c_void};

/// Major versions whose public structures begin as declared below.
const VERSIONS: std::ops::RangeInclusive<u32> = 58..=63;
const START: [u8; 4] = [0, 0, 0, 1];

/// The first picture as a plain H.264 stream, its settings in front.
fn stream(file: &[u8]) -> Option<Vec<u8>> {
    let (table, entry) = boxes(find(file, b"moov")?)?
        .into_iter()
        .filter(|(kind, _)| kind == b"trak")
        .find_map(|(_, track)| {
            let table = find(find(find(track, b"mdia")?, b"minf")?, b"stbl")?;
            let entry = find(find(table, b"stsd")?.get(8..)?, b"avc1")?;
            Some((table, entry))
        })?;
    let sizes = find(table, b"stsz")?;
    let size = match be32(sizes, 4)? {
        0 => be32(sizes, 12)?,
        size => size,
    } as usize;
    let at = be32(find(table, b"stco")?, 8)? as usize;
    let mut picture = file.get(at..at.checked_add(size)?)?;

    // The boxes of an entry come after its 78 bytes of fields.
    let config = find(entry.get(78..)?, b"avcC")?;
    let width = usize::from(config.get(4)? & 3) + 1;
    let mut out = vec![];
    let mut rest = config.get(5..)?;
    for mask in [0x1f, 0xff] {
        let (count, after) = rest.split_first()?;
        rest = after;
        for _ in 0..count & mask {
            let length = usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?));
            out.extend(START);
            out.extend(rest.get(2..2 + length)?);
            rest = &rest[2 + length..];
        }
    }
    while !picture.is_empty() {
        let length = picture
            .get(..width)?
            .iter()
            .fold(0, |sum, byte| sum << 8 | usize::from(*byte));
        let end = width.checked_add(length)?;
        out.extend(START);
        out.extend(picture.get(width..end)?);
        picture = &picture[end..];
    }
    Some(out)
}

/// BT.709 to RGB, as HD and 4K clips are coded. `planes` are (data, row length).
fn to_rgb(
    planes: [(&[u8], usize); 3],
    width: usize,
    height: usize,
    full_range: bool,
) -> Option<RgbImage> {
    let (black, luma, chroma) = if full_range {
        (0., 1., 1.)
    } else {
        (16., 255. / 219., 255. / 224.)
    };
    let mut out = Vec::with_capacity(width * height * 3);
    for row in 0..height {
        let line = |plane: usize, row: usize, length: usize| {
            let (data, stride) = planes[plane];
            data.get(row * stride..row * stride + length)
        };
        let y = line(0, row, width)?;
        let u = line(1, row / 2, width.div_ceil(2))?;
        let v = line(2, row / 2, width.div_ceil(2))?;
        for column in 0..width {
            let y = (f32::from(y[column]) - black) * luma;
            let u = (f32::from(u[column / 2]) - 128.) * chroma;
            let v = (f32::from(v[column / 2]) - 128.) * chroma;
            for value in [y + 1.5748 * v, y - 0.1873 * u - 0.4681 * v, y + 1.8556 * u] {
                out.push(value.round().clamp(0., 255.) as u8);
            }
        }
    }
    RgbImage::from_raw(width as u32, height as u32, out)
}

/// The beginning of libavcodec's `AVPacket`.
#[repr(C)]
struct Packet {
    buffer: *mut c_void,
    shown_at: i64,
    decoded_at: i64,
    data: *mut u8,
    size: c_int,
}
/// The beginning of libavutil's `AVFrame`.
#[repr(C)]
struct Frame {
    data: [*mut u8; 8],
    row_length: [c_int; 8],
    extended_data: *mut *mut u8,
    width: c_int,
    height: c_int,
    samples: c_int,
    format: c_int,
}
/// An open library, and what to free with it.
struct Decoder {
    library: *mut c_void,
    context: *mut c_void,
    packet: *mut Packet,
    frame: *mut Frame,
}
impl Decoder {
    /// Null if there is none of that name.
    fn sym<T: Copy>(&self, name: &str) -> Option<T> {
        const { assert!(size_of::<T>() == size_of::<*mut c_void>()) };
        let name = CString::new(name).ok()?;
        // SAFETY: an open library. The caller gives the function's true type,
        // which is as wide as a pointer.
        let found = unsafe { libc::dlsym(self.library, name.as_ptr()) };
        (!found.is_null()).then(|| unsafe { std::mem::transmute_copy(&found) })
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        type Free = unsafe extern "C" fn(*mut *mut c_void);
        for (name, mut item) in [
            ("av_frame_free", self.frame.cast::<c_void>()),
            ("av_packet_free", self.packet.cast()),
            ("avcodec_free_context", self.context),
        ] {
            if !item.is_null()
                && let Some(free) = self.sym::<Free>(name)
            {
                // SAFETY: made by this library, and freed once.
                unsafe { free(&raw mut item) };
            }
        }
        // SAFETY: opened in `decode`; nothing of it is in use any more.
        unsafe { libc::dlclose(self.library) };
    }
}

fn decode(stream: &[u8], library: &str) -> Option<RgbImage> {
    type New<T> = unsafe extern "C" fn() -> *mut T;
    type Find = unsafe extern "C" fn(*const c_char) -> *const c_void;
    type Context = unsafe extern "C" fn(*const c_void) -> *mut c_void;
    type Open = unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> c_int;
    type Fill = unsafe extern "C" fn(*mut Packet, c_int) -> c_int;
    type Send = unsafe extern "C" fn(*mut c_void, *const Packet) -> c_int;
    type Receive = unsafe extern "C" fn(*mut c_void, *mut Frame) -> c_int;

    let name = CString::new(library).ok()?;
    // SAFETY: a system library, without side effects when loaded.
    let library = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if library.is_null() {
        return None;
    }
    let mut it = Decoder {
        library,
        context: std::ptr::null_mut(),
        packet: std::ptr::null_mut(),
        frame: std::ptr::null_mut(),
    };
    let version = it.sym::<unsafe extern "C" fn() -> u32>("avcodec_version")?;
    let find = it.sym::<Find>("avcodec_find_decoder_by_name")?;
    let context = it.sym::<Context>("avcodec_alloc_context3")?;
    let open = it.sym::<Open>("avcodec_open2")?;
    let packet = it.sym::<New<Packet>>("av_packet_alloc")?;
    let fill = it.sym::<Fill>("av_new_packet")?;
    let frame = it.sym::<New<Frame>>("av_frame_alloc")?;
    let send = it.sym::<Send>("avcodec_send_packet")?;
    let receive = it.sym::<Receive>("avcodec_receive_frame")?;
    // SAFETY: libavcodec's documented order of calls, every result checked.
    // The two structures only declare fields that these versions begin with.
    unsafe {
        if !VERSIONS.contains(&(version() >> 16)) {
            return None;
        }
        let codec = find(c"h264".as_ptr());
        if codec.is_null() {
            return None;
        }
        it.context = context(codec);
        it.packet = packet();
        it.frame = frame();
        if it.context.is_null()
            || it.packet.is_null()
            || it.frame.is_null()
            || open(it.context, codec, std::ptr::null_mut()) < 0
            || fill(it.packet, c_int::try_from(stream.len()).ok()?) < 0
        {
            return None;
        }
        std::ptr::copy_nonoverlapping(stream.as_ptr(), (*it.packet).data, stream.len());
        // Then the end of the stream, so that the picture comes out at once.
        if send(it.context, it.packet) < 0
            || send(it.context, std::ptr::null()) < 0
            || receive(it.context, it.frame) < 0
        {
            return None;
        }
        let frame = &*it.frame;
        let (width, height) = (
            usize::try_from(frame.width).ok()?,
            usize::try_from(frame.height).ok()?,
        );
        // 8-bit 4:2:0, in video or in full range.
        let full_range = match frame.format {
            0 => false,
            12 => true,
            _ => return None,
        };
        if !(16..=4096).contains(&width) || !(16..=4096).contains(&height) {
            return None;
        }
        let plane = |index: usize, rows: usize| {
            let stride = usize::try_from(frame.row_length[index]).ok()?;
            let data = frame.data[index];
            (!data.is_null() && stride > 0)
                .then(|| (std::slice::from_raw_parts(data, stride * rows), stride))
        };
        let planes = [
            plane(0, height)?,
            plane(1, height.div_ceil(2))?,
            plane(2, height.div_ceil(2))?,
        ];
        to_rgb(planes, width, height, full_range)
    }
}

/// The first picture of an MP4 file. None if it is not H.264, or if the system
/// has no decoder that this code knows.
pub fn of(file: &[u8]) -> Option<RgbImage> {
    let stream = stream(file)?;
    VERSIONS
        .rev()
        .find_map(|version| decode(&stream, &format!("libavcodec.so.{version}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut out = ((content.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(content);
        out
    }
    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_be_bytes()).collect()
    }
    fn clip(size: u32) -> Vec<u8> {
        // Two pictures; the first has two parts.
        let mdat = boxed(b"mdat", b"\0\0\0\x02ab\0\0\0\x01c\0\0\0\x01d");
        let config = b"\x01\x64\0\x33\xff\xe1\0\x03SPS\x01\0\x02PP";
        let entry = [vec![0; 78], boxed(b"avcC", config)].concat();
        let table = [
            boxed(b"stsd", &[words(&[0, 1]), boxed(b"avc1", &entry)].concat()),
            boxed(b"stsz", &words(&[0, 0, 2, size, 5])),
            boxed(b"stco", &words(&[0, 1, 8])),
        ]
        .concat();
        let media = boxed(b"mdia", &boxed(b"minf", &boxed(b"stbl", &table)));
        [mdat, boxed(b"moov", &boxed(b"trak", &media))].concat()
    }
    #[test]
    fn only_the_first_picture_is_taken() {
        let one = b"\0\0\0\x01SPS\0\0\0\x01PP\0\0\0\x01ab\0\0\0\x01c";
        assert_eq!(stream(&clip(11)).unwrap(), one);
        // A picture that is cut short, or outside the file.
        assert!(stream(&clip(10)).is_none());
        assert!(stream(&clip(9_999)).is_none());
        assert!(of(b"not a clip").is_none());
    }
    #[test]
    fn video_levels_become_full_black_white_and_colour() {
        let one = |y: u8, u: u8, v: u8| {
            let (y, u, v) = ([y; 4], [u], [v]);
            to_rgb([(&y, 2), (&u, 1), (&v, 1)], 2, 2, false)
                .unwrap()
                .get_pixel(1, 1)
                .0
        };
        assert_eq!(one(16, 128, 128), [0, 0, 0]);
        assert_eq!(one(235, 128, 128), [255, 255, 255]);
        let red = one(63, 102, 240);
        assert!(red[0] > 250 && red[1] < 5 && red[2] < 5, "{red:?}");
        assert!(to_rgb([(&[0; 3], 2), (&[0], 1), (&[0], 1)], 2, 2, false).is_none());
    }
    /// LUMA_CLIP: an MP4 file, LUMA_AVCODEC: the library, LUMA_OUT: a PNG.
    #[test]
    #[ignore = "needs a clip and libavcodec"]
    fn a_real_clip_is_decoded() {
        let file = std::fs::read(std::env::var("LUMA_CLIP").unwrap()).unwrap();
        let library = std::env::var("LUMA_AVCODEC").unwrap();
        let picture = decode(&stream(&file).unwrap(), &library).unwrap();
        picture.save(std::env::var("LUMA_OUT").unwrap()).unwrap();
    }
}

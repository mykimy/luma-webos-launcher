//! Makes a short MP4 clip play over and over without a gap.
//!
//! The TV's media player opens a file and plays it once; starting it again
//! leaves a hole. So the index of the file is rewritten to list the same
//! pictures many times, one pass after the other. The pictures themselves are
//! stored once: an hour of a 12 s clip costs about 1 MB more than the clip.

/// Largest index written, so that a strange file cannot fill the memory.
const INDEX_MAX: usize = 16 * 1024 * 1024;

type Kind = [u8; 4];

pub fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}
fn be64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// The boxes directly inside `data`, as (kind, content).
pub fn boxes(data: &[u8]) -> Option<Vec<(Kind, &[u8])>> {
    let mut out = vec![];
    let mut at = 0;
    while at + 8 <= data.len() {
        let kind: Kind = data[at + 4..at + 8].try_into().ok()?;
        let (head, size) = match be32(data, at)? {
            0 => (8, data.len() - at),
            1 => (16, usize::try_from(be64(data, at + 8)?).ok()?),
            size => (8, size as usize),
        };
        let end = at.checked_add(size)?;
        if size < head || end > data.len() {
            return None;
        }
        out.push((kind, &data[at + head..end]));
        at = end;
    }
    Some(out)
}
pub fn find<'a>(data: &'a [u8], kind: &Kind) -> Option<&'a [u8]> {
    boxes(data)?
        .into_iter()
        .find_map(|(k, content)| (&k == kind).then_some(content))
}
fn write_box(out: &mut Vec<u8>, kind: &Kind, content: &[u8]) {
    out.extend(((content.len() + 8) as u32).to_be_bytes());
    out.extend(kind);
    out.extend(content);
}

/// A table of `width`-byte rows: version and flags, row count, rows.
fn rows(content: &[u8], width: usize) -> Option<&[u8]> {
    let count = be32(content, 4)? as usize;
    content.get(8..8usize.checked_add(count.checked_mul(width)?)?)
}
fn write_rows(out: &mut Vec<u8>, kind: &Kind, head: &[u8], width: usize, rows: &[u8]) {
    let mut content = head[..4].to_vec();
    content.extend(((rows.len() / width) as u32).to_be_bytes());
    content.extend(rows);
    write_box(out, kind, &content);
}

/// Repeats the sample table. Chunk offsets are left for `place`.
fn sample_table(stbl: &[u8], passes: u32) -> Option<(Vec<u8>, Vec<u64>, u32)> {
    let sizes = find(stbl, b"stsz")?;
    let samples = be32(sizes, 8)?;
    let chunks: Vec<u64> = match (find(stbl, b"stco"), find(stbl, b"co64")) {
        (Some(t), _) => rows(t, 4)?
            .chunks_exact(4)
            .map(|r| u64::from(be32(r, 0).unwrap_or(0)))
            .collect(),
        (_, Some(t)) => rows(t, 8)?
            .chunks_exact(8)
            .filter_map(|r| be64(r, 0))
            .collect(),
        _ => return None,
    };
    if samples == 0 || chunks.is_empty() {
        return None;
    }
    let repeated = |table: &[u8]| table.repeat(passes as usize);
    // Rows whose first number counts samples or chunks move on with each pass.
    let shifted = |table: &[u8], width: usize, step: u32| {
        let mut out = Vec::with_capacity(table.len() * passes as usize);
        for pass in 0..passes {
            for row in table.chunks_exact(width) {
                out.extend((be32(row, 0).unwrap_or(0) + pass * step).to_be_bytes());
                out.extend(&row[4..]);
            }
        }
        out
    };
    let mut out = vec![];
    for (kind, content) in boxes(stbl)? {
        match &kind {
            b"stsd" => write_box(&mut out, &kind, content),
            b"stts" | b"ctts" => {
                write_rows(&mut out, &kind, content, 8, &repeated(rows(content, 8)?));
            }
            b"stss" => {
                let table = shifted(rows(content, 4)?, 4, samples);
                write_rows(&mut out, &kind, content, 4, &table);
            }
            b"stsc" => {
                let table = shifted(rows(content, 12)?, 12, chunks.len() as u32);
                write_rows(&mut out, &kind, content, 12, &table);
            }
            b"stsz" => {
                let mut table = content.get(..8)?.to_vec();
                table.extend((samples * passes).to_be_bytes());
                // One size for all samples leaves the list empty.
                table.extend(repeated(content.get(12..)?));
                write_box(&mut out, &kind, &table);
            }
            // The offsets are written last. The other tables are hints that
            // would have to be repeated too; players do without.
            _ => {}
        }
    }
    Some((out, chunks, samples))
}

/// Multiplies the 32 or 64 bit duration of a `mvhd`, `tkhd` or `mdhd` box.
fn longer(content: &[u8], short_at: usize, passes: u32) -> Option<Vec<u8>> {
    let mut out = content.to_vec();
    if *content.first()? == 1 {
        // Version 1: two dates of 8 bytes instead of 4 come before it.
        let at = short_at + 8;
        let value = be64(content, at)?.checked_mul(u64::from(passes))?;
        out[at..at + 8].copy_from_slice(&value.to_be_bytes());
    } else {
        let value = be32(content, short_at)?.checked_mul(passes)?;
        out[short_at..short_at + 4].copy_from_slice(&value.to_be_bytes());
    }
    Some(out)
}

/// The edit list says where the picture starts; only one edit is understood.
fn edits(edts: &[u8], passes: u32) -> Option<Vec<u8>> {
    let elst = find(edts, b"elst")?;
    if be32(elst, 4)? != 1 {
        return None;
    }
    let mut content = elst.to_vec();
    if elst[0] == 1 {
        let value = be64(elst, 8)?.checked_mul(u64::from(passes))?;
        content[8..16].copy_from_slice(&value.to_be_bytes());
    } else {
        let value = be32(elst, 8)?.checked_mul(passes)?;
        content[8..12].copy_from_slice(&value.to_be_bytes());
    }
    let mut out = vec![];
    write_box(&mut out, b"elst", &content);
    Some(out)
}

/// The same clip, `seconds` long or a little more. None if the file is not
/// a plain MP4 with one H.264 or HEVC picture track that this code knows.
pub fn looped(file: &[u8], seconds: u32) -> Option<Vec<u8>> {
    let top = boxes(file)?;
    let moov = find(file, b"moov")?;
    let (mut track, mut others) = (None, vec![]);
    for (kind, content) in boxes(moov)? {
        match &kind {
            b"trak" => {
                let media = find(content, b"mdia")?;
                // Sound is left out: a wallpaper is silent.
                if find(media, b"hdlr")?.get(8..12)? == b"vide" && track.is_none() {
                    track = Some((content, media));
                }
            }
            b"mvhd" => others.push(content),
            // Pictures listed outside the index cannot be repeated here.
            b"mvex" => return None,
            _ => {}
        }
    }
    let (track, media) = track?;
    let header = find(media, b"mdhd")?;
    let (scale, length) = if *header.first()? == 1 {
        (be32(header, 20)?, be64(header, 24)?)
    } else {
        (be32(header, 12)?, u64::from(be32(header, 16)?))
    };
    if scale == 0 || length == 0 {
        return None;
    }
    let passes = (u64::from(seconds) * u64::from(scale)).div_ceil(length);
    let passes = u32::try_from(passes).ok()?.max(1);
    let info = find(media, b"minf")?;
    let table = find(info, b"stbl")?;
    if table.len().checked_mul(passes as usize)? > INDEX_MAX {
        return None;
    }
    let (samples, chunks, _) = sample_table(table, passes)?;

    // Everything but the offsets, whose size is known: 4 bytes per chunk.
    let build = |offset: i64| -> Option<Vec<u8>> {
        let mut offsets = Vec::with_capacity(chunks.len() * passes as usize * 4);
        for _ in 0..passes {
            for chunk in &chunks {
                let at = u32::try_from(i64::try_from(*chunk).ok()? + offset).ok()?;
                offsets.extend(at.to_be_bytes());
            }
        }
        let mut stbl = samples.clone();
        write_rows(&mut stbl, b"stco", &[0; 4], 4, &offsets);
        let mut minf = vec![];
        for (kind, content) in boxes(info)? {
            write_box(
                &mut minf,
                &kind,
                if &kind == b"stbl" { &stbl } else { content },
            );
        }
        let mut mdia = vec![];
        for (kind, content) in boxes(media)? {
            match &kind {
                b"mdhd" => write_box(&mut mdia, &kind, &longer(content, 16, passes)?),
                b"minf" => write_box(&mut mdia, &kind, &minf),
                _ => write_box(&mut mdia, &kind, content),
            }
        }
        let mut trak = vec![];
        for (kind, content) in boxes(track)? {
            match &kind {
                b"tkhd" => write_box(&mut trak, &kind, &longer(content, 20, passes)?),
                b"edts" => write_box(&mut trak, &kind, &edits(content, passes)?),
                b"mdia" => write_box(&mut trak, &kind, &mdia),
                _ => {}
            }
        }
        let mut inner = vec![];
        write_box(&mut inner, b"mvhd", &longer(others.first()?, 16, passes)?);
        write_box(&mut inner, b"trak", &trak);
        let mut out = vec![];
        write_box(&mut out, b"moov", &inner);
        Some(out)
    };

    // New layout: file type, index, then the pictures as they were.
    let mut data = top.iter().filter(|(kind, _)| kind == b"mdat");
    let (_, pictures) = data.next()?;
    if data.next().is_some() {
        return None;
    }
    let was = pictures.as_ptr() as usize - file.as_ptr() as usize;
    let inside = |at: u64| (was as u64..(was + pictures.len()) as u64).contains(&at);
    if !chunks.iter().all(|at| inside(*at)) {
        return None;
    }
    let mut out = vec![];
    write_box(&mut out, b"ftyp", find(file, b"ftyp")?);
    let index_size = build(0)?.len();
    let now = out.len() + index_size + 8;
    out.extend(build(now as i64 - was as i64)?);
    write_box(&mut out, b"mdat", pictures);
    Some(out)
}

/// Whether the boxes of a saved file fill it exactly. Reads their headers
/// only: a file cut short or emptied by a power cut is found at once.
pub fn is_whole(path: &std::path::Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let check = || -> Option<bool> {
        let mut file = std::fs::File::open(path).ok()?;
        let length = file.metadata().ok()?.len();
        let (mut at, mut seen) = (0, vec![]);
        while at < length {
            let mut head = [0; 8];
            file.seek(SeekFrom::Start(at)).ok()?;
            file.read_exact(&mut head).ok()?;
            let size = u64::from(be32(&head, 0)?);
            if size < 8 {
                return Some(false);
            }
            seen.push(head[4..].to_vec());
            at += size;
        }
        Some(at == length && seen == [b"ftyp", b"moov", b"mdat"])
    };
    check().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &Kind, content: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        write_box(&mut out, kind, content);
        out
    }
    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }
    /// Three pictures in two chunks, one second long, index at the end.
    fn clip() -> Vec<u8> {
        let ftyp = boxed(b"ftyp", b"isom");
        let first = (ftyp.len() + 8) as u32;
        let mdat = boxed(b"mdat", b"aabbbc");
        let stbl = [
            boxed(b"stsd", b"codec"),
            boxed(b"stts", &words(&[0, 1, 3, 10])),
            boxed(b"ctts", &words(&[0, 3, 1, 10, 1, 20, 1, 0])),
            boxed(b"stss", &words(&[0, 1, 1])),
            boxed(b"stsc", &words(&[0, 2, 1, 2, 1, 2, 1, 1])),
            boxed(b"stsz", &words(&[0, 0, 3, 2, 3, 1])),
            boxed(b"stco", &words(&[0, 2, first, first + 5])),
        ]
        .concat();
        let mut hdlr = vec![0; 8];
        hdlr.extend(b"vide");
        let mdia = [
            boxed(b"mdhd", &words(&[0, 0, 0, 30, 30, 0])),
            boxed(b"hdlr", &hdlr),
            boxed(b"minf", &boxed(b"stbl", &stbl)),
        ]
        .concat();
        let trak = [
            boxed(b"tkhd", &words(&[0, 0, 0, 1, 0, 1000])),
            boxed(b"edts", &boxed(b"elst", &words(&[0, 1, 1000, 10, 1]))),
            boxed(b"mdia", &mdia),
        ]
        .concat();
        let moov = [
            boxed(b"mvhd", &words(&[0, 0, 0, 1000, 1000])),
            boxed(b"trak", &trak),
        ]
        .concat();
        [ftyp, mdat, boxed(b"moov", &moov)].concat()
    }
    fn path<'a>(mut data: &'a [u8], kinds: &[&Kind]) -> &'a [u8] {
        for kind in kinds {
            data = find(data, kind).unwrap();
        }
        data
    }

    #[test]
    fn every_pass_shows_the_same_pictures() {
        let out = looped(&clip(), 3).unwrap();
        let stbl = path(&out, &[b"moov", b"trak", b"mdia", b"minf", b"stbl"]);
        let pictures: Vec<&[u8]> = rows(find(stbl, b"stco").unwrap(), 4)
            .unwrap()
            .chunks_exact(4)
            .map(|r| &out[be32(r, 0).unwrap() as usize..][..1])
            .collect();
        assert_eq!(pictures, [b"a", b"c", b"a", b"c", b"a", b"c"]);
        assert_eq!(
            find(stbl, b"stsz").unwrap(),
            words(&[0, 0, 9, 2, 3, 1, 2, 3, 1, 2, 3, 1])
        );
        assert_eq!(find(stbl, b"stss").unwrap(), words(&[0, 3, 1, 4, 7]));
        assert_eq!(
            find(stbl, b"stsc").unwrap(),
            words(&[0, 6, 1, 2, 1, 2, 1, 1, 3, 2, 1, 4, 1, 1, 5, 2, 1, 6, 1, 1])
        );
        // The pictures are there once.
        assert_eq!(find(&out, b"mdat").unwrap(), b"aabbbc");
    }
    #[test]
    fn every_length_covers_all_passes() {
        let out = looped(&clip(), 3).unwrap();
        let moov = find(&out, b"moov").unwrap();
        assert_eq!(be32(find(moov, b"mvhd").unwrap(), 16), Some(3000));
        let trak = find(moov, b"trak").unwrap();
        assert_eq!(be32(find(trak, b"tkhd").unwrap(), 20), Some(3000));
        assert_eq!(be32(path(trak, &[b"edts", b"elst"]), 8), Some(3000));
        assert_eq!(be32(path(trak, &[b"mdia", b"mdhd"]), 16), Some(90));
    }
    #[test]
    fn a_saved_file_is_checked() {
        let path = std::env::temp_dir().join(format!("luma-whole-{}.mp4", std::process::id()));
        let good = looped(&clip(), 3).unwrap();
        let whole = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            is_whole(&path)
        };
        assert!(whole(&good));
        assert!(!whole(&good[..good.len() - 1]));
        assert!(!whole(b""));
        assert!(!whole(&vec![0; good.len()]));
        std::fs::remove_file(&path).unwrap();
        assert!(!is_whole(&path));
    }
    #[test]
    fn a_damaged_file_is_refused() {
        let clip = clip();
        for cut in 0..clip.len() {
            let _ = looped(&clip[..cut], 3);
        }
        assert!(looped(&clip[..clip.len() - 1], 3).is_none());
        assert!(looped(b"", 3).is_none());
        assert!(looped(&clip, u32::MAX).is_none());
    }
}

//! A picture's size from the start of its file, without decoding it
//! (ADR-077): JPEG, PNG, GIF and WebP. And what a file is, by its name.

use std::io::{Read, Seek, SeekFrom};

/// A side longer than this is not recorded (DESIGN §9 `files.width`).
const MAX_SIDE: u32 = 65535;
/// Far more segments than a real JPEG has before its frame header.
const MAX_JPEG_SEGMENTS: usize = 1024;

/// Width and height in pixels the way the picture is shown: a JPEG whose
/// EXIF orientation is 5 to 8 lies on its side in the file, so the two swap.
/// `None` when the file is none of the four kinds, is cut short, or a side
/// is 0 or over 65535.
pub fn dimensions<R: Read + Seek>(r: &mut R) -> Option<(u32, u32)> {
    let mut head = [0u8; 30];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..]).ok()? {
            0 => break,
            n => got += n,
        }
    }
    let head = &head[..got];
    let (w, h) = if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(head)?
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        gif(head)?
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        webp(head)?
    } else if head.starts_with(&[0xFF, 0xD8]) {
        r.seek(SeekFrom::Start(2)).ok()?;
        jpeg(r)?
    } else {
        return None;
    };
    ((1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h)).then_some((w, h))
}

/// What is told apart, with the endings of each.
const KINDS: [(&str, &[&str]); 34] = [
    ("image/png", &["png"]),
    ("image/jpeg", &["jpg", "jpeg"]),
    ("image/gif", &["gif"]),
    ("image/webp", &["webp"]),
    ("image/avif", &["avif"]),
    ("image/heic", &["heic", "heif"]),
    ("image/bmp", &["bmp"]),
    ("image/tiff", &["tif", "tiff"]),
    ("image/svg+xml", &["svg"]),
    ("video/mp4", &["mp4", "m4v"]),
    ("video/quicktime", &["mov"]),
    ("video/webm", &["webm"]),
    ("video/x-matroska", &["mkv"]),
    ("audio/mpeg", &["mp3"]),
    ("audio/mp4", &["m4a"]),
    ("audio/wav", &["wav"]),
    ("audio/ogg", &["ogg", "opus"]),
    ("audio/flac", &["flac"]),
    ("audio/aac", &["aac"]),
    ("application/pdf", &["pdf"]),
    ("application/json", &["json"]),
    ("application/zip", &["zip"]),
    ("application/gzip", &["gz", "tgz"]),
    ("application/msword", &["doc"]),
    ("application/vnd.ms-excel", &["xls"]),
    ("application/vnd.ms-powerpoint", &["ppt"]),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        &["docx"],
    ),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        &["xlsx"],
    ),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        &["pptx"],
    ),
    ("text/csv; charset=utf-8", &["csv"]),
    ("text/markdown; charset=utf-8", &["md", "markdown"]),
    ("text/calendar; charset=utf-8", &["ics"]),
    // Code and pages are read, not run.
    (
        "text/plain; charset=utf-8",
        &[
            "txt", "log", "tsv", "yaml", "yml", "toml", "ini", "xml", "html", "htm", "css", "js",
            "mjs", "ts", "tsx", "jsx", "py", "rs", "go", "java", "kt", "swift", "c", "h", "cpp",
            "cs", "rb", "php", "sh", "zsh", "sql", "diff", "patch", "srt", "vtt",
        ],
    ),
    (UNTOLD, &[]),
];
const UNTOLD: &str = "application/octet-stream";

/// The media type of the file `name`, by its ending.
pub fn kind(name: &str) -> &'static str {
    let end = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    KINDS
        .iter()
        .find(|(_, ends)| end.as_deref().is_some_and(|e| ends.contains(&e)))
        .map_or(UNTOLD, |(kind, _)| kind)
}

/// Whether a browser shows one of `kind` by itself.
pub fn shows(kind: &str) -> bool {
    ["image/", "video/", "audio/", "text/"]
        .iter()
        .any(|k| kind.starts_with(k))
        || ["application/pdf", "application/json"].contains(&kind)
}

/// The ending a file of media type `kind` has, with its dot; empty when that
/// isn't one of those told apart.
pub fn ending(kind: &str) -> String {
    let bare = |k: &str| {
        k.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase()
    };
    KINDS
        .iter()
        .find(|(k, _)| bare(k) == bare(kind))
        .and_then(|(_, ends)| ends.first())
        .map(|e| format!(".{e}"))
        .unwrap_or_default()
}

fn be16(b: &[u8]) -> u32 {
    u32::from(u16::from_be_bytes([b[0], b[1]]))
}

fn le16(b: &[u8]) -> u32 {
    u32::from(u16::from_le_bytes([b[0], b[1]]))
}

/// The IHDR chunk comes first: width, then height, 4 bytes each.
fn png(head: &[u8]) -> Option<(u32, u32)> {
    if head.get(12..16)? != b"IHDR" {
        return None;
    }
    let side = |at: usize| {
        head.get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    Some((side(16)?, side(20)?))
}

/// The logical screen: width, then height, 2 bytes each.
fn gif(head: &[u8]) -> Option<(u32, u32)> {
    Some((le16(head.get(6..8)?), le16(head.get(8..10)?)))
}

fn webp(head: &[u8]) -> Option<(u32, u32)> {
    let b = head.get(20..30)?;
    match head.get(12..16)? {
        // Lossy: a key frame's start code, then each side in 14 bits under
        // 2 bits of scaling.
        b"VP8 " if b[0] & 1 == 0 && b[3..6] == [0x9D, 0x01, 0x2A] => {
            Some((le16(&b[6..8]) & 0x3FFF, le16(&b[8..10]) & 0x3FFF))
        }
        // Lossless: 14 bits of width − 1, then 14 of height − 1.
        b"VP8L" if b[0] == 0x2F => {
            let bits = u32::from_le_bytes([b[1], b[2], b[3], b[4]]);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        // Extended: the canvas, 24 bits of width − 1 and of height − 1.
        b"VP8X" => Some((
            u32::from_le_bytes([b[4], b[5], b[6], 0]) + 1,
            u32::from_le_bytes([b[7], b[8], b[9], 0]) + 1,
        )),
        _ => None,
    }
}

/// Walks the segments after the start-of-image marker up to the frame
/// header, noting the EXIF orientation on the way.
fn jpeg<R: Read + Seek>(r: &mut R) -> Option<(u32, u32)> {
    let mut exif_seen = false;
    let mut on_its_side = false;
    for _ in 0..MAX_JPEG_SEGMENTS {
        let mut b = [0u8; 2];
        r.read_exact(&mut b).ok()?;
        let marker = match b {
            // A fill byte before the marker.
            [0xFF, 0xFF] => {
                r.seek(SeekFrom::Current(-1)).ok()?;
                continue;
            }
            // These stand alone, with no length after them.
            [0xFF, 0x01 | 0xD0..=0xD7] => continue,
            // The picture's data or its end, and no frame header before it.
            [0xFF, 0xD8..=0xDA] => return None,
            [0xFF, m] => m,
            _ => return None,
        };
        r.read_exact(&mut b).ok()?;
        let len = u16::from_be_bytes(b).checked_sub(2)?;
        match marker {
            // A frame header: sample precision, height, width.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                let mut f = [0u8; 5];
                r.read_exact(&mut f).ok()?;
                let (w, h) = (be16(&f[3..5]), be16(&f[1..3]));
                return Some(if on_its_side { (h, w) } else { (w, h) });
            }
            0xE1 if !exif_seen => {
                let mut seg = vec![0u8; usize::from(len)];
                r.read_exact(&mut seg).ok()?;
                if let Some(tiff) = seg.strip_prefix(b"Exif\0\0") {
                    exif_seen = true;
                    on_its_side = matches!(orientation(tiff), Some(5..=8));
                }
            }
            _ => {
                r.seek(SeekFrom::Current(i64::from(len))).ok()?;
            }
        }
    }
    None
}

/// The Orientation tag (0x0112) in the first directory of an EXIF block,
/// read the way browsers do: one SHORT.
fn orientation(tiff: &[u8]) -> Option<u16> {
    let little = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |b: &[u8]| {
        let b = [b[0], b[1]];
        if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let long = |b: &[u8]| {
        let b = [b[0], b[1], b[2], b[3]];
        if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let dir = tiff.get(usize::try_from(long(tiff.get(4..8)?)).ok()?..)?;
    // Each entry: tag, type, count, value.
    dir.get(2..)?
        .as_chunks::<12>()
        .0
        .iter()
        .take(usize::from(short(dir.get(..2)?)))
        .find(|e| short(&e[..2]) == 0x0112)
        .filter(|e| short(&e[2..4]) == 3 && long(&e[4..8]) == 1)
        .map(|e| short(&e[8..10]))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn size(bytes: &[u8]) -> Option<(u32, u32)> {
        dimensions(&mut Cursor::new(bytes))
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut f = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        f.extend_from_slice(&w.to_be_bytes());
        f.extend_from_slice(&h.to_be_bytes());
        f.extend_from_slice(&[8, 6, 0, 0, 0]);
        f
    }

    fn gif(w: u16, h: u16) -> Vec<u8> {
        let mut f = b"GIF89a".to_vec();
        f.extend_from_slice(&w.to_le_bytes());
        f.extend_from_slice(&h.to_le_bytes());
        f.extend_from_slice(&[0, 0, 0]);
        f
    }

    fn webp(kind: &[u8; 4], chunk: &[u8]) -> Vec<u8> {
        let mut f = b"RIFF\0\0\0\0WEBP".to_vec();
        f.extend_from_slice(kind);
        f.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        f.extend_from_slice(chunk);
        f
    }

    fn webp_lossy(w: u16, h: u16) -> Vec<u8> {
        let mut c = vec![0x10, 0x02, 0x00, 0x9D, 0x01, 0x2A];
        c.extend_from_slice(&w.to_le_bytes());
        c.extend_from_slice(&h.to_le_bytes());
        webp(b"VP8 ", &c)
    }

    fn webp_lossless(w: u32, h: u32) -> Vec<u8> {
        let mut c = vec![0x2F];
        c.extend_from_slice(&((w - 1) | ((h - 1) << 14)).to_le_bytes());
        c.extend_from_slice(&[0; 5]);
        webp(b"VP8L", &c)
    }

    fn webp_extended(w: u32, h: u32) -> Vec<u8> {
        let mut c = vec![0x10, 0, 0, 0];
        c.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        c.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        webp(b"VP8X", &c)
    }

    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, marker];
        s.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
        s.extend_from_slice(body);
        s
    }

    /// A frame header for a picture stored `w` wide and `h` high.
    fn frame(marker: u8, w: u16, h: u16) -> Vec<u8> {
        let mut body = vec![8];
        body.extend_from_slice(&h.to_be_bytes());
        body.extend_from_slice(&w.to_be_bytes());
        body.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        segment(marker, &body)
    }

    /// An APP1 segment whose EXIF block holds only the Orientation tag.
    fn exif(orientation: u16, little: bool) -> Vec<u8> {
        let short = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let long = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut body = b"Exif\0\0".to_vec();
        body.extend_from_slice(if little { b"II*\0" } else { b"MM\0*" });
        body.extend_from_slice(&long(8));
        body.extend_from_slice(&short(1));
        body.extend_from_slice(&short(0x0112));
        body.extend_from_slice(&short(3));
        body.extend_from_slice(&long(1));
        body.extend_from_slice(&short(orientation));
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(&long(0));
        segment(0xE1, &body)
    }

    fn jpeg(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut f = vec![0xFF, 0xD8];
        f.extend(parts.concat());
        f
    }

    #[test]
    fn png_gif_and_webp_sizes_are_read() {
        assert_eq!(size(&png(640, 480)), Some((640, 480)));
        assert_eq!(size(&gif(320, 200)), Some((320, 200)));
        let mut gif87 = gif(1, 65535);
        gif87[..6].copy_from_slice(b"GIF87a");
        assert_eq!(size(&gif87), Some((1, 65535)));
        assert_eq!(size(&webp_lossy(800, 600)), Some((800, 600)));
        assert_eq!(size(&webp_lossless(1, 16384)), Some((1, 16384)));
        assert_eq!(size(&webp_lossless(4000, 3000)), Some((4000, 3000)));
        assert_eq!(size(&webp_extended(1920, 1080)), Some((1920, 1080)));
        assert_eq!(size(&webp_extended(65535, 1)), Some((65535, 1)));
    }

    #[test]
    fn webp_lossy_scaling_bits_are_not_part_of_the_size() {
        assert_eq!(
            size(&webp_lossy(0x4000 | 800, 0xC000 | 600)),
            Some((800, 600))
        );
    }

    #[test]
    fn jpeg_size_comes_from_the_frame_header() {
        let app0 = segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        let tables = segment(0xDB, &[0; 65]);
        for marker in [0xC0, 0xC1, 0xC2] {
            let f = jpeg(&[app0.clone(), tables.clone(), frame(marker, 4032, 3024)]);
            assert_eq!(size(&f), Some((4032, 3024)));
        }
        // 0xC4 defines Huffman tables; it is not a frame header.
        let f = jpeg(&[segment(0xC4, &[0; 30]), frame(0xC0, 30, 20)]);
        assert_eq!(size(&f), Some((30, 20)));
    }

    #[test]
    fn jpeg_on_its_side_swaps_width_and_height() {
        for little in [true, false] {
            for o in 1..=4 {
                let f = jpeg(&[exif(o, little), frame(0xC0, 4032, 3024)]);
                assert_eq!(size(&f), Some((4032, 3024)), "orientation {o}");
            }
            for o in 5..=8 {
                let f = jpeg(&[exif(o, little), frame(0xC0, 4032, 3024)]);
                assert_eq!(size(&f), Some((3024, 4032)), "orientation {o}");
            }
        }
    }

    #[test]
    fn jpeg_thumbnail_inside_exif_is_not_the_picture() {
        // The thumbnail's own frame header sits inside the APP1 segment.
        let mut app1 = b"Exif\0\0II*\0\x08\0\0\0\0\0".to_vec();
        app1.extend(jpeg(&[frame(0xC0, 160, 120)]));
        let f = jpeg(&[segment(0xE1, &app1), frame(0xC0, 4000, 3000)]);
        assert_eq!(size(&f), Some((4000, 3000)));
    }

    #[test]
    fn jpeg_long_segments_and_fill_bytes_are_skipped() {
        let big = segment(0xE2, &vec![0xFF; 65533]);
        let mut f = jpeg(&[big.clone(), big, vec![0xFF, 0xFF, 0xFF]]);
        f.extend(frame(0xC2, 1280, 720));
        assert_eq!(size(&f), Some((1280, 720)));
    }

    #[test]
    fn jpeg_orientation_of_another_type_is_ignored() {
        // Orientation written as a LONG: browsers don't turn the picture.
        let mut app1 = exif(6, true);
        app1[4 + 6 + 8 + 2 + 2] = 4;
        let f = jpeg(&[app1, frame(0xC0, 4032, 3024)]);
        assert_eq!(size(&f), Some((4032, 3024)));
        // An APP1 segment that is not EXIF, then the real one.
        let xmp = segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>");
        let f = jpeg(&[xmp, exif(8, false), frame(0xC0, 4032, 3024)]);
        assert_eq!(size(&f), Some((3024, 4032)));
    }

    #[test]
    fn zero_and_oversized_sides_are_left_out() {
        assert_eq!(size(&png(0, 480)), None);
        assert_eq!(size(&png(640, 0)), None);
        assert_eq!(size(&png(65536, 480)), None);
        assert_eq!(size(&png(640, u32::MAX)), None);
        assert_eq!(size(&png(65535, 65535)), Some((65535, 65535)));
        assert_eq!(size(&gif(0, 10)), None);
        assert_eq!(size(&webp_lossy(0, 600)), None);
        assert_eq!(size(&webp_extended(65536, 1)), None);
        assert_eq!(size(&webp_extended(1 << 24, 1 << 24)), None);
        assert_eq!(size(&jpeg(&[frame(0xC0, 100, 0)])), None);
        assert_eq!(size(&jpeg(&[exif(6, true), frame(0xC0, 0, 100)])), None);
    }

    #[test]
    fn other_and_cut_short_files_have_no_size() {
        assert_eq!(size(b""), None);
        assert_eq!(
            size(b"hello, this is a text file that is long enough"),
            None
        );
        assert_eq!(
            size(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n1 0 obj\n<< /Type /Catalog >>"),
            None
        );
        assert_eq!(size(&png(640, 480)[..20]), None);
        let mut not_ihdr = png(640, 480);
        not_ihdr[12..16].copy_from_slice(b"IDAT");
        assert_eq!(size(&not_ihdr), None);
        assert_eq!(size(&gif(320, 200)[..9]), None);
        assert_eq!(size(&webp_lossy(800, 600)[..29]), None);
        assert_eq!(size(&webp(b"ALPH", &[0; 10])), None);
        // A lossy frame that is not a key frame carries no size.
        let mut inter = webp_lossy(800, 600);
        inter[20] |= 1;
        assert_eq!(size(&inter), None);
        let mut bad_signature = webp_lossless(10, 10);
        bad_signature[20] = 0;
        assert_eq!(size(&bad_signature), None);
    }

    #[test]
    fn jpeg_without_a_frame_header_has_no_size() {
        assert_eq!(size(&[0xFF, 0xD8]), None);
        assert_eq!(size(&[0xFF, 0xD8, 0xFF, 0xD9]), None);
        // The scan starts and no frame header came before it.
        let f = jpeg(&[segment(0xDB, &[0; 65]), segment(0xDA, &[0; 10])]);
        assert_eq!(size(&f), None);
        // Cut off in the middle of a segment.
        let f = jpeg(&[segment(0xE0, &[0; 14]), frame(0xC0, 640, 480)]);
        assert_eq!(size(&f[..f.len() - 14]), None);
        assert_eq!(size(&jpeg(&[vec![0x00, 0x10, 0x00, 0x04]])), None);
        // A segment length under 2 can't be.
        assert_eq!(size(&jpeg(&[vec![0xFF, 0xE0, 0x00, 0x01]])), None);
        // Fill bytes without end.
        assert_eq!(size(&jpeg(&[vec![0xFF; 100_000]])), None);
    }
}

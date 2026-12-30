//! Bounded, platform-independent conversion of Windows icon pixels for RWP.
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub(crate) const MAX_INPUT: usize = 256;
pub(crate) const MAX_EDGE: usize = 64;
// Use the smaller app.list budget even for images shared with window.list.
const PNG_LIMIT: usize = 12 * 1024;

/// Older icons have no alpha channel. Their AND mask is white for transparent
/// pixels and black for opaque pixels. Both buffers are top-down, 32-bit BGRA.
pub(crate) fn apply_mask(color: &mut [u8], mask: &[u8]) -> Option<()> {
    if mask.len() != color.len() || !color.len().is_multiple_of(4) {
        return None;
    }
    for (pixel, mask) in color
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(mask.as_chunks::<4>().0)
    {
        pixel[3] = if mask[0] == 0 { 255 } else { 0 };
    }
    Some(())
}

pub(crate) fn encode(width: usize, height: usize, bgra: &[u8]) -> Option<String> {
    if !(1..=MAX_INPUT).contains(&width)
        || !(1..=MAX_INPUT).contains(&height)
        || bgra.len() != width * height * 4
        || !bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
    {
        return None;
    }
    // A source with a component brighter than its alpha already has straight
    // RGB. Otherwise unpremultiply just once, after averaging the color samples.
    let straight = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] != 0 && p[..3].iter().any(|&c| c > p[3]));
    for limit in [MAX_EDGE, 48] {
        let longest = width.max(height);
        let fit = |n: usize| ((n * limit.min(longest) + longest / 2) / longest).max(1);
        let (w, h) = (fit(width), fit(height));
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0u32; 3];
                let mut alpha = 0;
                let mut count = 0;
                for sy in y * height / h..(y + 1) * height / h {
                    for sx in x * width / w..(x + 1) * width / w {
                        let pixel = &bgra[(sy * width + sx) * 4..][..4];
                        let a = u32::from(pixel[3]);
                        count += 1;
                        if a == 0 {
                            continue;
                        }
                        alpha += a;
                        for (channel, &component) in sum.iter_mut().zip(pixel[..3].iter().rev()) {
                            *channel += u32::from(component) * if straight { a } else { 255 };
                        }
                    }
                }
                if alpha == 0 {
                    rgba.extend_from_slice(&[0; 4]);
                } else {
                    rgba.extend(sum.map(|c| ((c + alpha / 2) / alpha) as u8));
                    rgba.push(((alpha + count / 2) / count) as u8);
                }
            }
        }
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
        writer.finish().ok()?;
        if png.len() <= PNG_LIMIT {
            return Some(STANDARD.encode(png));
        }
        // Even incompressible artwork fits the wire budget at 48x48.
    }
    None
}

struct Cached {
    png: Option<String>,
    used: u64,
    expires: Instant,
}

/// Cache positive and negative lookups. A missing icon can become available
/// as the window finishes starting, so retry misses sooner.
pub(crate) struct IconCache {
    entries: HashMap<String, Cached>,
    capacity: usize,
    clock: u64,
}

impl IconCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            clock: 0,
        }
    }

    pub fn get(&mut self, key: &str) -> Option<Option<String>> {
        let entry = self.entries.get_mut(key)?;
        if Instant::now() >= entry.expires {
            self.entries.remove(key);
            return None;
        }
        self.clock += 1;
        entry.used = self.clock;
        Some(entry.png.clone())
    }

    pub fn insert(&mut self, key: String, png: Option<String>) {
        if self.capacity == 0 {
            return;
        }
        if self.entries.len() == self.capacity && !self.entries.contains_key(&key) {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.clock += 1;
        let ttl = if png.is_some() { 600 } else { 30 };
        self.entries.insert(
            key,
            Cached {
                png,
                used: self.clock,
                expires: Instant::now() + Duration::from_secs(ttl),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(value: &str) -> (u32, u32, Vec<u8>) {
        let bytes = STANDARD.decode(value).unwrap();
        assert!(bytes.len() <= PNG_LIMIT);
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&bytes[12..16], b"IHDR");
        assert!(bytes.windows(4).any(|w| w == b"IDAT"));
        assert_eq!(&bytes[bytes.len() - 8..bytes.len() - 4], b"IEND");
        // png defaults to skipping Adler-32. Require it and every critical
        // chunk CRC, including IEND, independently of the encoder.
        let mut decoder = png::Decoder::new(&bytes[..]);
        decoder.ignore_checksums(false);
        let mut reader = decoder.read_info().unwrap();
        let mut data = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut data).unwrap();
        reader.finish().unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        assert!(info.width <= 64 && info.height <= 64);
        (info.width, info.height, data)
    }

    #[test]
    fn png_checksums_and_straight_rgba_round_trip() {
        let bgra = [3, 2, 1, 255, 32, 64, 128, 128, 99, 0, 0, 0];
        let png = encode(3, 1, &bgra).unwrap();
        assert_eq!(
            decode(&png),
            (3, 1, vec![1, 2, 3, 255, 255, 128, 64, 128, 0, 0, 0, 0])
        );
        let straight = encode(1, 1, &[242, 0, 1, 128]).unwrap();
        assert_eq!(decode(&straight).2, [1, 0, 242, 128]);
    }

    #[test]
    fn legacy_and_mask_controls_opacity() {
        let mut pixels = [12, 34, 56, 0, 1, 2, 3, 0];
        assert_eq!(apply_mask(&mut pixels, &[0; 4]), None);
        apply_mask(&mut pixels, &[0, 0, 0, 0, 255, 255, 255, 0]).unwrap();
        assert_eq!(
            decode(&encode(2, 1, &pixels).unwrap()).2,
            [56, 34, 12, 255, 0, 0, 0, 0]
        );
    }

    #[test]
    fn downscaling_preserves_aspect_ratio_and_avoids_transparent_color_bleeding() {
        let bgra = [0, 0, 255, 255, 255, 0, 0, 0].repeat(64 * 64);
        let png = encode(128, 64, &bgra).unwrap();
        let (w, h, pixels) = decode(&png);
        assert_eq!((w, h), (64, 32));
        assert_eq!(pixels, [255, 0, 0, 128].repeat(64 * 32));
        let thin = encode(1, 256, &[0, 255, 0, 255].repeat(256)).unwrap();
        assert_eq!(decode(&thin), (1, 64, [0, 255, 0, 255].repeat(64)));
    }

    #[test]
    fn noisy_artwork_is_reencoded_below_the_app_limit() {
        let mut state = 12345u32;
        let bgra: Vec<_> = (0..64 * 64 * 4)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (state >> 24) as u8
            })
            .collect();
        let icon = encode(64, 64, &bgra).unwrap();
        assert!(icon.len() <= PNG_LIMIT * 4 / 3);
        let (w, h, _) = decode(&icon);
        assert_eq!((w, h), (48, 48));
    }

    #[test]
    fn invalid_or_empty_artwork_is_not_published() {
        for (w, h) in [(0, 1), (1, 0), (usize::MAX, 1), (1, 257), (2, 1)] {
            assert!(encode(w, h, &[255; 4]).is_none());
        }
        assert!(encode(257, 1, &[255; 257 * 4]).is_none());
        assert!(encode(1, 1, &[0; 4]).is_none());
    }

    #[test]
    fn lru_bounds_successes_and_misses_and_expires_them() {
        let mut cache = IconCache::new(2);
        cache.insert("a".into(), Some("first".into()));
        cache.insert("b".into(), None);
        assert_eq!(cache.get("b"), Some(None));
        assert_eq!(cache.get("a"), Some(Some("first".into())));
        cache.insert("c".into(), None);
        assert_eq!(cache.get("b"), None);
        assert_eq!(cache.get("c"), Some(None));
        cache.insert("a".into(), Some("updated".into()));
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.get("a"), Some(Some("updated".into())));
        assert!(cache.entries["c"].expires < cache.entries["a"].expires);
        cache.entries.get_mut("c").unwrap().expires = Instant::now();
        assert_eq!(cache.get("c"), None);
        for i in 0..1000 {
            cache.insert(i.to_string(), None);
            assert!(cache.entries.len() <= 2);
        }
        let mut disabled = IconCache::new(0);
        disabled.insert("a".into(), None);
        assert_eq!(disabled.get("a"), None);
    }

    #[test]
    #[ignore = "local benchmark of cached icon lookups only, excluding native enumeration and IPC"]
    fn warm_cache_full_catalog() {
        let mut cache = IconCache::new(512 + 128);
        let keys: Vec<_> = (0..640).map(|i| format!("exe-{i:064x}")).collect();
        for key in &keys {
            cache.insert(key.clone(), Some("A".repeat(PNG_LIMIT * 4 / 3)));
        }
        let mut samples = Vec::new();
        for _ in 0..40 {
            let start = Instant::now();
            let rows: Vec<_> = keys
                .iter()
                .map(|k| cache.get(k).unwrap().unwrap())
                .collect();
            std::hint::black_box(&rows);
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        eprintln!(
            "640 warm icon lookups, 16 KiB each, p50={:?} p95={:?}",
            samples[19], samples[37]
        );
    }
}

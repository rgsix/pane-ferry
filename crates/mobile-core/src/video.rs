//! Bound allocation before a byte reaches MediaCodec. A stream is independently
//! decodable only after a validated SPS, its PPS and an IDR for that PPS.
use anyhow::{ensure, Context, Result};
use paneferry_protocol::{dimensions, ColorMode, LOCAL_BINARY_FRAME_MAX_PAYLOAD, MAX_PIXELS};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Copy, Deserialize, PartialEq)]
pub(crate) struct Geometry {
    pub window_id: u32,
    pub geometry_revision: u64,
    pub width: u32,
    pub height: u32,
    #[serde(default = "visible")]
    pub visible: bool,
}
fn visible() -> bool {
    true
}

impl Geometry {
    pub fn parse(value: &Value) -> Result<Self> {
        let g = Self::deserialize(value).ok().context("invalid_protocol")?;
        ensure!(
            g.window_id != 0 && g.geometry_revision != 0 && dimensions(g.width, g.height).is_ok(),
            "invalid_protocol"
        );
        Ok(g)
    }
}

pub(crate) fn windows(snapshot: &Value, display: bool) -> Result<HashMap<u32, Geometry>> {
    let items = snapshot["windows"].as_array().context("invalid_protocol")?;
    ensure!(items.len() <= 128, "invalid_protocol");
    if display {
        ensure!(
            snapshot["mode"] == "extension"
                && items.len() == 1
                && items[0]["role"] == "desktop"
                && items[0]["window_id"] == 1,
            "invalid_protocol"
        );
    } else {
        ensure!(snapshot["mode"] != "extension", "invalid_protocol");
    }
    let mut windows = HashMap::new();
    for item in items {
        let g = Geometry::parse(item)?;
        ensure!(windows.insert(g.window_id, g).is_none(), "invalid_protocol");
    }
    Ok(windows)
}

#[derive(Clone, Copy)]
pub(crate) struct Stream {
    id: u64,
    pps: u32,
}

pub(crate) fn validate(
    meta: &Value,
    bytes: &[u8],
    window: Geometry,
    previous: Option<Stream>,
) -> Result<Stream> {
    let (width, height) = ColorMode::Compatible.dimensions(window.width, window.height)?;
    let id = meta["stream_id"].as_u64().context("invalid_video")?;
    let key = meta["key_frame"].as_bool().context("invalid_video")?;
    ensure!(
        meta["version"] == 1
            && meta["codec"] == "h264"
            && window.visible
            && meta["window_id"] == window.window_id
            && meta["geometry_revision"] == window.geometry_revision
            && meta["width"] == window.width
            && meta["height"] == window.height
            && meta["encoded_width"] == width
            && meta["encoded_height"] == height
            && meta.get("color").is_none_or(|c| c == "420")
            && meta
                .get("frame_id")
                .is_none_or(|v| v.as_u64().is_some_and(|n| n > 0))
            && dimensions(width, height).is_ok()
            && (1..=LOCAL_BINARY_FRAME_MAX_PAYLOAD).contains(&bytes.len()),
        "invalid_video"
    );
    let previous = previous.filter(|old| old.id == id);
    let mut sps_ids = [false; 32];
    let mut has_sps = false;
    let mut pps_ids = [false; 256];
    let mut has_pps = false;
    let mut slice = None;
    let mut rest = bytes;
    let mut count = 0;
    while !rest.is_empty() {
        count += 1;
        ensure!(count <= 4096, "invalid_video");
        rest = rest
            .strip_prefix(&[0, 0, 0, 1])
            .or_else(|| rest.strip_prefix(&[0, 0, 1]))
            .context("invalid_video")?;
        let end = rest
            .windows(3)
            .position(|x| x == [0, 0, 1])
            .unwrap_or(rest.len());
        let (unit, next) = rest.split_at(end);
        rest = next;
        ensure!(unit.len() >= 2 && unit[0] & 0x80 == 0, "invalid_video");
        match unit[0] & 31 {
            7 => {
                // Hardware encoders (e.g. Media Foundation / QuickSync) may repeat
                // valid parameter sets before the first slice of a keyframe.
                ensure!(slice.is_none() && unit.len() <= 4096, "invalid_video");
                let seq = check_sps(&unit[1..], width, height)?;
                sps_ids[seq as usize] = true;
                has_sps = true;
            }
            8 => {
                ensure!(slice.is_none() && unit.len() <= 4096, "invalid_video");
                let mut bits = Bits::new(&unit[1..]);
                let picture = bits.ue()?;
                let seq = bits.ue()?;
                ensure!(
                    picture <= 255 && seq <= 31 && sps_ids[seq as usize],
                    "invalid_video"
                );
                pps_ids[picture as usize] = true;
                has_pps = true;
            }
            kind @ (1 | 5) => {
                ensure!((kind == 5) == key, "invalid_video");
                let mut bits = Bits::new(&unit[1..]);
                let _first_mb = bits.ue()?;
                let ty = bits.ue()?;
                let picture = bits.ue()?;
                let pps_ok = if has_pps {
                    picture <= 255 && pps_ids[picture as usize]
                } else {
                    previous.is_some_and(|s| s.pps == picture)
                };
                ensure!(ty <= 9 && (!key || ty % 5 == 2) && pps_ok, "invalid_video");
                slice = Some(picture);
            }
            6 | 9..=12 => {} // SEI, access-unit delimiter and padding/end markers
            _ => anyhow::bail!("invalid_video"),
        }
    }
    ensure!(
        (previous.is_some() && !has_sps && !has_pps) || (key && has_sps && has_pps),
        "invalid_video"
    );
    Ok(Stream {
        id,
        pps: slice.context("invalid_video")?,
    })
}

// Read only the needed RBSP prefix. Avoid allocating an unescaped copy of
// every slice (a single access unit may be 12 MiB).
struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
    bit: u8,
}
impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            bit: 0,
        }
    }
    fn read(&mut self, count: u8) -> Result<u32> {
        let mut n = 0;
        for _ in 0..count {
            if self.bit == 0
                && self.pos >= 2
                && self.bytes.get(self.pos - 2..=self.pos) == Some(&[0, 0, 3])
            {
                self.pos += 1;
            }
            let byte = self.bytes.get(self.pos).context("invalid_video")?;
            n = (n << 1) | u32::from((byte >> (7 - self.bit)) & 1);
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.pos += 1;
            }
        }
        Ok(n)
    }
    fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            ensure!(zeros <= 24, "invalid_video");
        }
        Ok((1 << zeros) - 1 + self.read(zeros)?)
    }
    fn scaling_lists(&mut self) -> Result<()> {
        for i in 0..8 {
            if self.read(1)? == 0 {
                continue;
            }
            let mut scale = 8i32;
            for _ in 0..if i < 6 { 16 } else { 64 } {
                let code = self.ue()? as i32;
                let delta = if code % 2 == 0 {
                    -code / 2
                } else {
                    (code + 1) / 2
                };
                ensure!((-128..=127).contains(&delta), "invalid_video");
                scale = (scale + delta).rem_euclid(256);
                if scale == 0 {
                    break;
                }
            }
        }
        Ok(())
    }
}

// Same coded-size, crop and decoded-picture-buffer limits as the desktop
// receiver. All untrusted Exp-Golomb values are bounded before arithmetic.
fn check_sps(data: &[u8], width: u32, height: u32) -> Result<u32> {
    let mut b = Bits::new(data);
    let profile = b.read(8)?;
    b.read(16)?;
    let id = b.ue()?;
    ensure!(id <= 31, "invalid_video");
    match profile {
        100 => {
            ensure!(
                b.ue()? == 1 && b.ue()? == 0 && b.ue()? == 0,
                "invalid_video"
            );
            b.read(1)?;
            if b.read(1)? != 0 {
                b.scaling_lists()?;
            }
        }
        66 | 77 | 88 => {}
        _ => anyhow::bail!("invalid_video"),
    }
    ensure!(b.ue()? <= 12, "invalid_video");
    match b.ue()? {
        0 => ensure!(b.ue()? <= 12, "invalid_video"),
        1 => {
            b.read(1)?;
            b.ue()?;
            b.ue()?;
            let count = b.ue()?;
            ensure!(count <= 255, "invalid_video");
            for _ in 0..count {
                b.ue()?;
            }
        }
        2 => {}
        _ => anyhow::bail!("invalid_video"),
    }
    let refs = b.ue()?;
    ensure!(refs <= 16, "invalid_video");
    b.read(1)?;
    let w = (b.ue()? + 1) * 16;
    let rows = b.ue()? + 1;
    let factor = 2 - b.read(1)?;
    if factor == 2 {
        b.read(1)?;
    }
    let h = rows * 16 * factor;
    let pixels = u64::from(w) * u64::from(h);
    ensure!(
        w <= width.next_multiple_of(16)
            && h <= height.next_multiple_of(32)
            && pixels <= MAX_PIXELS + 200_000
            && pixels * u64::from(refs.max(1)) <= MAX_PIXELS * 4,
        "invalid_video"
    );
    b.read(1)?;
    let (crop_x, crop_y) = if b.read(1)? == 1 {
        ((b.ue()? + b.ue()?) * 2, (b.ue()? + b.ue()?) * 2 * factor)
    } else {
        (0, 0)
    };
    ensure!(w == width + crop_x && h == height + crop_y, "invalid_video");
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ue(n: u32) -> String {
        let bits = format!("{:b}", n + 1);
        "0".repeat(bits.len() - 1) + &bits
    }

    fn sps(width: u32, height: u32, right: u32, refs: u32, high: bool) -> Vec<u8> {
        let mut bits = format!("{:08b}{:016b}1", if high { 100 } else { 66 }, 40);
        if high {
            bits.push_str("0101100");
        }
        bits.push_str(&format!(
            "111{}0{}{}1111{}111",
            ue(refs),
            ue(width / 16 - 1),
            ue(height / 16 - 1),
            ue(right)
        ));
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
        bits.as_bytes()
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 2).unwrap())
            .collect()
    }

    #[test]
    fn sps_limits_coded_size_crop_and_reference_memory_before_decode() {
        for high in [false, true] {
            let valid = sps(640, 480, 1, 3, high);
            assert!(check_sps(&valid, 638, 480).is_ok());
            assert!(check_sps(&valid, 640, 480).is_err());
            assert!(check_sps(&valid[..4], 638, 480).is_err());
        }
        assert!(check_sps(&sps(4096, 1920, 0, 16, false), 4096, 1920).is_err());
        assert!(check_sps(&sps(65536, 16, 32760, 1, false), 16, 16).is_err());
        assert!(check_sps(&[0x42, 0, 40, 0, 0, 0, 0, 0], 16, 16).is_err());
    }

    #[test]
    fn validate_every_parameter_set_revision_and_padding() {
        let window = Geometry {
            window_id: 3,
            geometry_revision: 1,
            width: 31,
            height: 32,
            visible: true,
        };
        let mut meta = json!({"version":1,"codec":"h264","window_id":3,"geometry_revision":1,
            "width":31,"height":32,"encoded_width":32,"encoded_height":32,"stream_id":9,"key_frame":true});
        let mut packet = vec![0, 0, 1, 0x67];
        packet.extend(sps(32, 32, 0, 1, false));
        let mut damaged = packet.clone();
        damaged.extend([0, 0, 1, 0x67, 0xff]);
        let rest = [
            0, 0, 1, 0x68, 0xcb, 0x83, 0xcb, 0x20, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0x0a,
        ];
        damaged.extend(rest);
        packet.extend(rest);
        let old = validate(&meta, &packet, window, None).unwrap();
        assert!(validate(&meta, &damaged, window, Some(old)).is_err());
        assert!(validate(&meta, &rest, window, None).is_err());
        meta["geometry_revision"] = json!(2);
        assert!(validate(&meta, &packet, window, Some(old)).is_err());
        meta["geometry_revision"] = json!(1);
        meta["encoded_width"] = json!(31);
        assert!(validate(&meta, &packet, window, None).is_err());
        meta["encoded_width"] = json!(32);
        meta["color"] = json!("444-atlas-v2");
        assert!(validate(&meta, &packet, window, None).is_err());

        // Windows Media Foundation / QuickSync IDR layout: repeated SPS+PPS around AUD + multi-slice.
        let win_window = Geometry {
            window_id: 1,
            geometry_revision: 1,
            width: 1920,
            height: 1080,
            visible: true,
        };
        let win_meta = json!({"version":1,"codec":"h264","window_id":1,"geometry_revision":1,
            "width":1920,"height":1080,"encoded_width":1920,"encoded_height":1080,"stream_id":2,"key_frame":true});
        let win_sps: [u8; 27] = [
            0x67, 0x64, 0x00, 0x2a, 0xac, 0x2b, 0x40, 0x3c, 0x01, 0x13, 0xf2, 0xe0, 0x22, 0x00,
            0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0xf0, 0x1b, 0x41, 0x10, 0x8d,
        ];
        let mut win_idr = Vec::new();
        win_idr.extend([0, 0, 0, 1]);
        win_idr.extend(win_sps);
        win_idr.extend([0x40, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x30]);
        win_idr.extend([0, 0, 0, 1, 0x09, 0x10]);
        win_idr.extend([0, 0, 0, 1]);
        win_idr.extend(win_sps);
        win_idr.extend([0x40, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x30]);
        win_idr.extend([0, 0, 0, 1, 0x65, 0x88, 0x84, 0x0a]);
        win_idr.extend([0, 0, 0, 1, 0x65, 0x88, 0x84, 0x0a]);
        assert!(validate(&win_meta, &win_idr, win_window, None).is_ok());
        // Parameter set appearing after an IDR slice must still be rejected.
        let mut trailing_sps = win_idr.clone();
        trailing_sps.extend([0, 0, 0, 1]);
        trailing_sps.extend(win_sps);
        trailing_sps.push(0x40);
        assert!(validate(&win_meta, &trailing_sps, win_window, None).is_err());
    }

    #[test]
    fn extension_requires_one_bounded_desktop_surface() {
        let window = json!({"window_id":1,"role":"desktop","geometry_revision":1,"width":1920,"height":1080});
        let mut snapshot = json!({"mode":"extension","windows":[window]});
        assert!(windows(&snapshot, true).is_ok());
        assert!(windows(&snapshot, false).is_err());
        for (key, value) in [
            ("role", json!("toplevel")),
            ("width", json!(4097)),
            ("geometry_revision", json!(0)),
            ("window_id", json!(2)),
            ("window_id", json!(u64::MAX)),
        ] {
            snapshot["windows"][0] = window.clone();
            snapshot["windows"][0][key] = value;
            assert!(windows(&snapshot, true).is_err());
        }
        snapshot["windows"] = json!([window, window]);
        assert!(windows(&snapshot, true).is_err());
    }
}

//! Map raw WGC pixels to the visible desktop rectangle. The canvas and input
//! coordinates never include an invisible window resize border.
use super::blend;
use crate::Rect;

/// Bound raw WGC allocations separately from the validated visible surface.
/// A window at the wire pixel limit can still have high-DPI resize borders.
pub(super) fn window_capture_size(width: u32, height: u32) -> anyhow::Result<()> {
    const MAX_BORDER_PER_AXIS: u32 = 64;
    anyhow::ensure!(width > 0 && height > 0, "invalid dimensions");
    paneferry_protocol::dimensions(
        width.saturating_sub(MAX_BORDER_PER_AXIS).max(1),
        height.saturating_sub(MAX_BORDER_PER_AXIS).max(1),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Crop {
    pub offset: [u32; 2],
    pub stride: u32, // pixels in a complete capture row
}

impl Crop {
    pub fn full(stride: u32) -> Self {
        Self {
            offset: [0, 0],
            stride,
        }
    }

    pub fn for_frame(visible: Rect, outer: Option<Rect>, (w, h): (u32, u32)) -> Option<Self> {
        if (w, h) == (visible.width, visible.height) {
            return Some(Self::full(w));
        }
        // Only an exact outer-size match can explain the difference. WGC
        // and DWM can otherwise be on different frames during a resize.
        let outer = outer?;
        if (w, h) != (outer.width, outer.height) {
            return None;
        }
        let offset = |pos: i32, origin: i32, extra: u32| {
            (i64::from(pos) - i64::from(origin)).clamp(0, i64::from(extra)) as u32
        };
        Some(Self {
            offset: [
                offset(visible.x, outer.x, w.checked_sub(visible.width)?),
                offset(visible.y, outer.y, h.checked_sub(visible.height)?),
            ],
            stride: w,
        })
    }
}

pub(super) struct Canvas {
    pub rect: Rect,
    pub width: u32,
    pub height: u32,
}

impl Canvas {
    pub fn paint_base(&self, rect: Rect, crop: Crop, source: &[u8], output: &mut [u8]) {
        if rect == self.rect && rect.width == self.width && rect.height == self.height {
            // Fuse backdrop initialization and blending, keeping the contiguous
            // fast path for uncropped windows and monitors.
            if crop == Crop::full(self.width) && source.len() == output.len() {
                blend::over(source, output, true);
            } else {
                let [x, y] = crop.offset;
                for (row, dst) in output.chunks_exact_mut(self.width as usize * 4).enumerate() {
                    let start = ((y as usize + row) * crop.stride as usize + x as usize) * 4;
                    blend::over(&source[start..][..dst.len()], dst, true);
                }
            }
        } else {
            output.fill(24);
            for pixel in output.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
            self.paint(rect, crop, source, output);
        }
    }

    pub fn paint(&self, rect: Rect, crop: Crop, source: &[u8], output: &mut [u8]) {
        let (cw, ch) = (i64::from(self.rect.width), i64::from(self.rect.height));
        let (w, h) = (i64::from(self.width), i64::from(self.height));
        let dx = i64::from(rect.x) - i64::from(self.rect.x);
        let dy = i64::from(rect.y) - i64::from(self.rect.y);
        let left = (dx * w / cw).max(0);
        let top = (dy * h / ch).max(0);
        let right = (((dx + i64::from(rect.width)) * w + cw - 1) / cw).min(w);
        let bottom = (((dy + i64::from(rect.height)) * h + ch - 1) / ch).min(h);
        if right <= left || bottom <= top {
            return;
        }
        let [src_x, src_y] = crop.offset.map(i64::from);
        let stride = i64::from(crop.stride);
        if (cw, ch) == (w, h) {
            // Native-size scenes can blend entire scanlines without resampling.
            for y in top..bottom {
                let start = ((src_y + y - dy) * stride + src_x + left - dx) as usize * 4;
                let src = &source[start..][..(right - left) as usize * 4];
                let dst = &mut output[(y * w + left) as usize * 4..][..src.len()];
                blend::over(src, dst, false);
            }
            return;
        }
        for y in top..bottom {
            let sy = src_y + (y * ch / h - dy).clamp(0, i64::from(rect.height) - 1);
            for x in left..right {
                let sx = src_x + (x * cw / w - dx).clamp(0, i64::from(rect.width) - 1);
                let src = &source[(sy * stride + sx) as usize * 4..][..4];
                let dst = &mut output[(y * w + x) as usize * 4..][..4];
                let alpha = src[3] as u16;
                if alpha == 0 {
                    continue;
                }
                for c in 0..3 {
                    dst[c] = (src[c] as u16 + (dst[c] as u16 * (255 - alpha) + 127) / 255).min(255)
                        as u8;
                }
                dst[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn raw_allocations_allow_borders_at_the_wire_limit_but_stay_bounded() {
        for (w, h) in [(4096, 1080), (4000, 2000)] {
            assert!(paneferry_protocol::dimensions(w, h).is_ok());
            assert!(paneferry_protocol::dimensions(w + 14, h + 7).is_err());
            assert!(window_capture_size(w + 14, h + 7).is_ok());
        }
        for (w, h) in [
            (0, 1),
            (4161, 1),
            (1, 4161),
            (4096, 4096),
            (u32::MAX, u32::MAX),
        ] {
            assert!(window_capture_size(w, h).is_err());
        }
    }

    #[test]
    fn visible_frames_and_monitors_have_no_offset() {
        let visible = rect(-1200, 40, 1280, 820);
        for outer in [None, Some(visible), Some(rect(-1207, 40, 1294, 827))] {
            assert_eq!(
                Crop::for_frame(visible, outer, (1280, 820)),
                Some(Crop::full(1280))
            );
        }
        assert_eq!(Crop::for_frame(visible, None, (1294, 827)), None);
    }

    #[test]
    fn win10_outer_frames_match_only_the_measured_size() {
        let visible = rect(214, 213, 1274, 838);
        let outer = Some(rect(207, 213, 1288, 845));
        let crop = Crop::for_frame(visible, outer, (1288, 845)).unwrap();
        assert_eq!(crop.offset, [7, 0]);
        assert_eq!(crop.stride, 1288);
        assert_eq!(crop.offset[0] + visible.width, 1281);
        assert_eq!(crop.offset[1] + visible.height, 838);
        for size in [(1000, 700), (1288, 838), (1274, 845), (1289, 845), (0, 0)] {
            assert_eq!(Crop::for_frame(visible, outer, size), None);
        }
        assert_eq!(
            Crop::for_frame(visible, Some(rect(207, 213, 1273, 845)), (1273, 845)),
            None
        );
    }

    #[test]
    fn offsets_use_physical_coordinates_and_clamp_rounding_at_both_edges() {
        let outer = Some(rect(-1918, -408, 810, 612));
        let crop = |x, y| {
            Crop::for_frame(rect(x, y, 800, 600), outer, (810, 612))
                .unwrap()
                .offset
        };
        assert_eq!(crop(-1915, -403), [3, 5]);
        assert_eq!(crop(-1919, -395), [0, 12]);
        assert_eq!(crop(-1907, -409), [10, 0]);
    }

    #[test]
    fn cropped_base_and_popup_use_the_full_stride_at_native_and_scaled_sizes() {
        let visible = rect(-9, -4, 4, 4);
        let outer = rect(-11, -5, 7, 7);
        let crop = Crop::for_frame(visible, Some(outer), (7, 7)).unwrap();
        let pixel = |x: u8, y: u8| [x, y, 7 * y + x, 255];
        let source: Vec<_> = (0..7)
            .flat_map(|y| (0..7).flat_map(move |x| pixel(x, y)))
            .collect();
        for size in [4, 2] {
            let canvas = Canvas {
                rect: visible,
                width: size,
                height: size,
            };
            let step = 4 / size as u8;
            let expected: Vec<_> = (0..size as u8)
                .flat_map(|y| (0..size as u8).flat_map(move |x| pixel(2 + x * step, 1 + y * step)))
                .collect();
            let mut output = vec![111; expected.len()];
            canvas.paint_base(visible, crop, &source, &mut output);
            assert_eq!(output, expected);
            output.fill(222);
            canvas.paint(visible, crop, &source, &mut output);
            assert_eq!(output, expected);
        }

        let canvas = Canvas {
            rect: rect(-10, -5, 6, 6),
            width: 6,
            height: 6,
        };
        let mut output = [10, 20, 30, 255].repeat(36);
        canvas.paint(visible, crop, &source, &mut output);
        for (i, p) in output.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i as u8 % 6, i as u8 / 6);
            let expected = if (1..5).contains(&x) && (1..5).contains(&y) {
                pixel(x + 1, y)
            } else {
                [10, 20, 30, 255]
            };
            assert_eq!(*p, expected);
        }
    }

    #[test]
    fn cropped_translucent_rows_blend_over_the_correct_background() {
        let visible = rect(-3, 2, 2, 2);
        let canvas = Canvas {
            rect: visible,
            width: 2,
            height: 2,
        };
        let crop = Crop::for_frame(visible, Some(rect(-4, 2, 4, 3)), (4, 3)).unwrap();
        let mut source = [255, 0, 0, 255].repeat(12);
        source[4..12].copy_from_slice(&[0, 0, 0, 0, 0, 64, 0, 128]);
        source[20..28].copy_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        let mut output = [10, 20, 30, 255].repeat(4);
        canvas.paint(visible, crop, &source, &mut output);
        assert_eq!(
            output,
            [10, 20, 30, 255, 5, 74, 15, 255, 1, 2, 3, 255, 4, 5, 6, 255]
        );
        canvas.paint_base(visible, crop, &source, &mut output);
        assert_eq!(
            output,
            [24, 24, 24, 255, 12, 76, 12, 255, 1, 2, 3, 255, 4, 5, 6, 255]
        );
    }
}

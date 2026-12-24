//! The colour profile (ICC) a picture carries. Avatars are stored without one,
//! so a picture written for another colour space is converted to sRGB first:
//! iPhone photos are Display P3 and would come out pale otherwise.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use image::DynamicImage;
use moxcms::TransferCharacteristics::{Hlg, Smpte2084};
use moxcms::{ColorProfile, DataColorSpace, Layout, Transform8BitExecutor, TransformOptions};

/// Pixels converted at a time, through a copy of this size.
const AT_ONCE: usize = 4096;

/// Convert to sRGB. A picture with no profile, with one that is sRGB anyway,
/// or with one that is broken or doesn't fit it, comes back as it was.
pub fn to_srgb(img: DynamicImage, icc: Option<Vec<u8>>) -> DynamicImage {
    let kind = img.color();
    // Profiles are uploaded bytes: a panic while reading one counts as none.
    let read = AssertUnwindSafe(|| Change::read(&icc?, kind.has_color(), kind.has_alpha()));
    let Ok(Some(change)) = catch_unwind(read) else {
        return img;
    };
    if kind.has_alpha() {
        let mut img = img.into_rgba8();
        change.apply(&mut img, 4);
        img.into()
    } else {
        let mut img = img.into_rgb8();
        change.apply(&mut img, 3);
        img.into()
    }
}

enum Change {
    /// What each of the 256 greys becomes.
    Gray(Vec<u8>),
    Color(Arc<Transform8BitExecutor>),
}

impl Change {
    /// `None` when there is nothing to change.
    fn read(icc: &[u8], color: bool, alpha: bool) -> Option<Self> {
        let from = ColorProfile::new_from_slice(icc).ok()?;
        // HDR needs tone mapping: converted like this it turns nearly black.
        if from
            .cicp
            .is_some_and(|c| matches!(c.transfer_characteristics, Smpte2084 | Hlg))
        {
            return None;
        }
        let to = |from_layout, to_layout| {
            let to = ColorProfile::new_srgb();
            from.create_transform_8bit(from_layout, &to, to_layout, TransformOptions::default())
                .ok()
        };
        // Told by trying some colours, as every vendor names and writes its
        // sRGB profile differently.
        let same = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) < 2);
        match (from.color_space, color) {
            (DataColorSpace::Gray, false) => {
                let was: Vec<u8> = (0..=255).collect();
                let mut now = vec![0; was.len() * 3];
                to(Layout::Gray, Layout::Rgb)?
                    .transform(&was, &mut now)
                    .ok()?;
                let now: Vec<u8> = now.into_iter().step_by(3).collect();
                (!same(&was, &now)).then_some(Self::Gray(now))
            }
            (DataColorSpace::Rgb, true) => {
                let layout = if alpha { Layout::Rgba } else { Layout::Rgb };
                let change = to(layout, layout)?;
                let mut was = vec![];
                for i in 0..216 {
                    let px = [i / 36, i / 6 % 6, i % 6, 5].map(|n| n as u8 * 51);
                    was.extend_from_slice(&px[..3 + usize::from(alpha)]);
                }
                let mut now = vec![0; was.len()];
                change.transform(&was, &mut now).ok()?;
                (!same(&was, &now)).then_some(Self::Color(change))
            }
            _ => None,
        }
    }

    /// `n` is the bytes per pixel.
    fn apply(&self, raw: &mut [u8], n: usize) {
        match self {
            Self::Gray(to) => {
                for px in raw.chunks_exact_mut(n) {
                    for c in &mut px[..3] {
                        *c = to[usize::from(*c)];
                    }
                }
            }
            Self::Color(change) => {
                let mut was = Vec::with_capacity(AT_ONCE * n);
                for part in raw.chunks_mut(AT_ONCE * n) {
                    was.clear();
                    was.extend_from_slice(part);
                    // The trial run above has passed, so this can't fail.
                    change.transform(&was, part).ok();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use image::{GrayImage, Rgb, RgbImage, Rgba, RgbaImage};

    use super::*;

    fn p3() -> Vec<u8> {
        ColorProfile::new_display_p3().encode().unwrap()
    }

    #[test]
    fn nothing_changes_without_need() {
        let img: DynamicImage = RgbImage::from_fn(256, 256, |x, y| {
            Rgb([x as u8, y as u8, (x * 7 + y * 3) as u8])
        })
        .into();
        for (name, icc) in [
            ("none", None),
            ("sRGB", ColorProfile::new_srgb().encode().ok()),
            ("empty", Some(vec![])),
            ("not a profile", Some(vec![7; 4096])),
            ("gray", ColorProfile::new_gray_with_gamma(1.8).encode().ok()),
            ("HDR", ColorProfile::new_display_p3_pq().encode().ok()),
        ] {
            assert!(to_srgb(img.clone(), icc) == img, "{name}");
        }
        let gray: DynamicImage = GrayImage::from_fn(256, 1, |x, _| [x as u8].into()).into();
        assert!(to_srgb(gray.clone(), Some(p3())) == gray);
    }

    #[test]
    fn broken_profiles_are_ignored() {
        let whole = p3();
        for at in 0..whole.len() {
            let mut bad = whole.clone();
            bad[at] = !bad[at];
            for icc in [bad, whole[..at].to_vec()] {
                let img = RgbImage::from_pixel(2, 2, Rgb([9, 99, 199]));
                let got = to_srgb(img.into(), Some(icc));
                assert_eq!((got.width(), got.height()), (2, 2), "{at}");
            }
        }
    }

    #[test]
    fn alpha_stays_and_gray_is_converted() {
        let img = RgbaImage::from_fn(256, 40, |x, _| Rgba([76, 158, 73, x as u8]));
        let got = to_srgb(img.into(), Some(p3())).into_rgba8();
        for (x, _, p) in got.enumerate_pixels() {
            let [r, g, b, a] = p.0;
            assert_eq!(u32::from(a), x);
            let near = r.abs_diff(30) <= 4 && g.abs_diff(160) <= 1 && b.abs_diff(60) <= 1;
            assert!(near, "{:?}", p.0);
        }
        let gray = GrayImage::from_pixel(2, 2, [128].into());
        let icc = ColorProfile::new_gray_with_gamma(1.8).encode().unwrap();
        let [r, g, b] = to_srgb(gray.into(), Some(icc)).into_rgb8()[(0, 0)].0;
        assert!(r == g && g == b && r.abs_diff(147) <= 2, "{r}");
    }
}

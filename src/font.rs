//! ULJM-05889 bitmap text. Feed plain runs after script controls are removed.
use crate::invalid;
use roukaku_legacy_media::gim::Surface;
use std::io;

/// Selector order at 0x32454. Load the chosen standalone bank with `parts::parts`.
pub const BANKS: [&str; 8] = [
    "gotf.mrg", "seif.mrg", "popf.mrg", "marf.mrg", "gotn.mrg", "sein.mrg", "popn.mrg", "marn.mrg",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph {
    /// Zero-based MRG member, not PSP texture ID.
    pub page: usize,
    pub u: usize,
    pub v: usize,
    pub width: usize,
    pub offset: i8,
    pub bytes: usize,
}

impl Glyph {
    pub const HEIGHT: usize = 22;

    /// Borrow a row of RGBA pixels from the already decoded bank.
    pub fn row<'a>(&self, pages: &'a [Surface], y: usize) -> io::Result<&'a [u8]> {
        let page = pages
            .get(self.page)
            .ok_or_else(|| invalid("missing font page"))?;
        if y >= Self::HEIGHT
            || self.v >= page.height
            || y >= page.height - self.v
            || self.u > page.width
            || self.width > page.width - self.u
        {
            return Err(invalid("glyph outside font page"));
        }
        let start = ((self.v + y) * page.width + self.u) * 4;
        page.pixels
            .get(start..start + self.width * 4)
            .ok_or_else(|| invalid("short font page"))
    }
}

/// Decode the next glyph, stopping at NUL or the end of the run (0x325d4).
/// A missing two-byte code in the PSP table produces invalid texture coordinates;
/// report it here instead of sampling outside the image.
pub fn glyph(text: &[u8]) -> io::Result<Option<Glyph>> {
    let Some(&lead) = text.first() else {
        return Ok(None);
    };
    if lead == 0 {
        return Ok(None);
    }
    if matches!(lead, 0x80..=0x9f | 0xe0..=0xff) {
        let trail = *text
            .get(1)
            .filter(|&&b| b != 0)
            .ok_or_else(|| invalid("truncated font code"))?;
        let code = u16::from_be_bytes([lead, trail]);
        let index = slot(code).ok_or_else(|| invalid("unmapped font code"))?;
        // Texture 17 is member 1. Texture 18 is skipped for the small pages.
        let (page, col, row) = if index < 374 {
            (1, index % 22, 5 + index / 22)
        } else {
            let n = index - 374;
            (3 + n / 55, n % 5, n % 55 / 5)
        };
        Ok(Some(Glyph {
            page,
            u: col * 23,
            v: row * 23,
            width: 22,
            offset: 0,
            bytes: 2,
        }))
    } else {
        let n = usize::from(
            lead.checked_sub(if lead >= 0xa0 { 64 } else { 32 })
                .ok_or_else(|| invalid("control byte in font run"))?,
        );
        Ok(Some(Glyph {
            page: 1,
            u: n % 42 * 12,
            v: n / 42 * 23,
            width: 11,
            offset: if matches!(lead, 0xde | 0xdf) { -2 } else { 0 },
            bytes: 1,
        }))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub scale_x: f32,
    pub scale_y: f32,
    pub spacing: i32,
}

impl Metrics {
    /// Arguments to 0x328d4 at 0x63494 and 0x64b5c.
    pub const NAME: Self = Self {
        scale_x: 0.94,
        scale_y: 0.9,
        spacing: 0,
    };

    /// Message runs at 0x62dc0 and 0x677fc; choices at 0x68324.
    pub const DIALOGUE: Self = Self {
        scale_x: 0.94,
        scale_y: 1.0,
        spacing: 0,
    };

    /// Lay out a single unwrapped run. The callback receives the glyph and its
    /// left edge. Return the next pen position, preserving PSP float rounding.
    pub fn layout(
        self,
        mut text: &[u8],
        mut x: f32,
        mut draw: impl FnMut(Glyph, f32) -> io::Result<()>,
    ) -> io::Result<f32> {
        while let Some(g) = glyph(text)? {
            // 0x33058..0x330bc: dakuten shifts both the ink and the following pen.
            x += f32::from(g.offset);
            draw(g, x)?;
            x += g.width as f32 * self.scale_x + self.spacing as f32;
            text = &text[g.bytes..];
        }
        Ok(x)
    }
}

// Inverse of the PSP code-to-cell lookup at 0x326c8 (pointer 0x4208c).
// JIS level 1 is contiguous except for the Shift-JIS trail-byte gap.
fn slot(code: u16) -> Option<usize> {
    let [lead, trail] = code.to_be_bytes();
    if (0x889f..=0x9872).contains(&code) && matches!(trail, 0x40..=0x7e | 0x80..=0xfc) {
        return Some(
            208 + usize::from(lead - 0x88) * 188 + usize::from(trail - 0x40)
                - usize::from(trail > 0x7f),
        );
    }
    Some(match code {
        0x8140..=0x814a => 0 + usize::from(code - 0x8140),
        0x8152..=0x8156 => 11 + usize::from(code - 0x8152),
        0x8158..=0x815d => 16 + usize::from(code - 0x8158),
        0x8160..=0x8164 => 22 + usize::from(code - 0x8160),
        0x8167..=0x8168 => 27 + usize::from(code - 0x8167),
        0x81e1..=0x81e2 => 29 + usize::from(code - 0x81e1),
        0x8173..=0x8174 => 31 + usize::from(code - 0x8173),
        0x8183..=0x8184 => 33 + usize::from(code - 0x8183),
        0x8151 => 35,
        0x817b..=0x817c => 36 + usize::from(code - 0x817b),
        0x817e => 38,
        0x8180..=0x8181 => 39 + usize::from(code - 0x8180),
        0x817d => 41,
        0x83bf..=0x83c1 => 42 + usize::from(code - 0x83bf),
        0x8169..=0x816a => 45 + usize::from(code - 0x8169),
        0x81a1 => 47,
        0x8171..=0x8172 => 48 + usize::from(code - 0x8171),
        0x8175..=0x817a => 50 + usize::from(code - 0x8175),
        0x818f..=0x8190 => 56 + usize::from(code - 0x818f),
        0x8193..=0x8197 => 58 + usize::from(code - 0x8193),
        0x81a6 => 63,
        0x819b..=0x819c => 64 + usize::from(code - 0x819b),
        0x819e..=0x81a0 => 66 + usize::from(code - 0x819e),
        0x81a3 => 69,
        0x81f4 => 70,
        0x819a => 71,
        0x824f..=0x8258 => 72 + usize::from(code - 0x824f),
        0x8260..=0x8279 => 82 + usize::from(code - 0x8260),
        0x8281..=0x829a => 108 + usize::from(code - 0x8281),
        0x829f..=0x82f1 => 134 + usize::from(code - 0x829f),
        0x8340..=0x837e => 217 + usize::from(code - 0x8340),
        0x8380..=0x838f => 280 + usize::from(code - 0x8380),
        0x8392..=0x8396 => 296 + usize::from(code - 0x8392),
        0x83a6 => 301,
        0x997a => 3267,
        0x998f => 3268,
        0xe359 => 3269,
        0xe944 => 3270,
        0x9fb9 => 3271,
        0x81a5 => 3272,
        0xe8f5 => 3273,
        0x9af8 => 3274,
        0x815e => 3275,
        0x9a62 => 3276,
        0x9f54 => 3277,
        0xe0f8 => 3278,
        0xe753 => 3279,
        0xe74f => 3280,
        0xe1c9 => 3281,
        0x9a91 => 3282,
        0xe19b => 3283,
        0xe5eb => 3284,
        0xe978 => 3285,
        0xe472 => 3286,
        0xe2b4 => 3287,
        0xe2fc => 3288,
        0x9bde => 3289,
        0x9947 => 3290,
        0xe6d2 => 3291,
        0x9a67 => 3292,
        0xe795 => 3293,
        0xe981 => 3294,
        0xe1bf => 3295,
        0xe075 => 3296,
        0x9e42 => 3297,
        0x9d58 => 3298,
        0xe2c4 => 3299,
        0x9b73 => 3300,
        0x9a6b => 3301,
        0xe662 => 3302,
        0xe0ea => 3303,
        0x9bb3 => 3304,
        0xe8b3 => 3305,
        0xe690 => 3306,
        0x9d95 => 3307,
        0x9cdf => 3308,
        0xe444 => 3309,
        0x8199 => 3310,
        0x9fd3 => 3311,
        0x9d86 => 3312,
        0xe3b5 => 3313,
        0xe5fc => 3314,
        0xe453 => 3315,
        0xea72 => 3316,
        0xe0ce => 3317,
        0xe5c1 => 3318,
        0x9c92 => 3319,
        0xe5bf => 3320,
        0x9d98 => 3321,
        0x9d61 => 3322,
        0xe6c3 => 3323,
        0x99ef => 3324,
        0x9a6a => 3325,
        0xe2ad => 3326,
        0xe17a => 3327,
        0x9db9 => 3328,
        0x9a7d => 3329,
        0x9e53 => 3330,
        0xe960 => 3331,
        0x99e9 => 3332,
        0x9a42 => 3333,
        0x9da3 => 3334,
        0x9abd => 3335,
        0x9d7c => 3336,
        0x98fc => 3337,
        0x9ba6 => 3338,
        0xe079 => 3339,
        0x9b59 => 3340,
        0x99f2 => 3341,
        0x9a6c => 3342,
        0x99ea => 3343,
        0x996c => 3344,
        0x9a6e => 3345,
        0x9cdd => 3346,
        0x9ff8 => 3347,
        0xe6f9 => 3348,
        0xe6d1 => 3349,
        0x9f42 => 3350,
        0x9fad => 3351,
        0xe179 => 3352,
        0xe34a => 3353,
        0xe183 => 3354,
        0xe54d => 3355,
        0xe6db => 3356,
        0x9b9e => 3357,
        0xe3a9 => 3358,
        0x9e80 => 3359,
        0x98a5 => 3360,
        0x9a84 => 3361,
        0x849f => 3362,
        0xeaa3 => 3363,
        0x9ca7 => 3364,
        0xe669 => 3365,
        0xe37e => 3366,
        0xe6c8 => 3367,
        0x99f8 => 3368,
        0xe48d => 3369,
        0xe1b0 => 3370,
        0x9952 => 3371,
        0xe0c2 => 3372,
        0xe0cf => 3373,
        0x9b9b => 3374,
        0xe450 => 3375,
        0xe540 => 3376,
        0xe95c => 3377,
        0xe1d9 => 3378,
        0x9f8e => 3379,
        0x9b5a => 3380,
        0x81a4 => 3381,
        0xe761 => 3382,
        0x81ac => 3383,
        0x81a9 => 3384,
        0x81a8 => 3385,
        0x98c8 => 3386,
        0x81aa => 3387,
        0x9e48 => 3388,
        0x9a81 => 3389,
        0x98eb => 3390,
        0xe290 => 3391,
        0x9a58 => 3392,
        0x99f4 => 3393,
        0x9a4b => 3394,
        0xe9b3 => 3395,
        0xe9b1..=0xe9b2 => 3396 + usize::from(code - 0xe9b1),
        0xe250 => 3398,
        0x9e99 => 3399,
        0xe27a => 3400,
        0xe3fc => 3401,
        0xe175 => 3402,
        0x98f8 => 3403,
        0x9953 => 3404,
        0x9e4e..=0x9e4f => 3405 + usize::from(code - 0x9e4e),
        0xe551 => 3407,
        0xe3e8 => 3408,
        0x9ae2 => 3409,
        0xe6f8 => 3410,
        0xe757 => 3411,
        0xe5be => 3412,
        0x9b67 => 3413,
        0x99f0 => 3414,
        0x9a90 => 3415,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_boundaries() {
        for (code, page, u, v) in [
            (0x8140u16, 1, 0, 115),
            (0x88e6, 1, 483, 483),
            (0x88e7, 3, 0, 0),
            (0x897e, 4, 92, 115),
            (0x8980, 4, 0, 138),
            (0x9a90, 58, 23, 69),
        ] {
            let g = glyph(&code.to_be_bytes()).unwrap().unwrap();
            assert_eq!((g.page, g.u, g.v), (page, u, v));
        }
        assert!(glyph(&[0x89, 0x7f]).is_err());
        assert!(glyph(&[0x81]).is_err());
    }

    #[test]
    fn half_width_mark_shifts_next_pen() {
        let metrics = Metrics {
            scale_x: 0.5,
            scale_y: 1.0,
            spacing: 1,
        };
        let mut left = Vec::new();
        let end = metrics
            .layout(&[0xb6, 0xde, 0x81, 0x40, 0, 0x81], 1.0, |_, x| {
                left.push(x);
                Ok(())
            })
            .unwrap();
        assert_eq!(left, [1.0, 5.5, 12.0]);
        assert_eq!(end, 24.0);
    }
}

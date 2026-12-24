//! The two finite STAW tracks in ULJM05889. Units are animation ticks,
//! not the host's presentation sample counter (0x78780, 0x7897c, 0x78e80).
use crate::invalid;
use std::io;

// Entry 350: each strip has an ingress, a hold and an egress. The cut points
// are not a uniform grid; several strips can be visible simultaneously.
const CAPTIONS: [(u16, u16, u16, u16, i16, i16); 14] = [
    (0, 60, 300, 360, 13, 148),
    (40, 100, 340, 400, 39, 229),
    (79, 139, 380, 439, 66, 307),
    (400, 460, 700, 760, 47, 280),
    (719, 779, 1020, 1080, 0, 214),
    (760, 820, 1060, 1120, 200, 293),
    (1080, 1140, 1380, 1439, 36, 160),
    (1120, 1181, 1420, 1480, 33, 241),
    (1440, 1500, 1741, 1801, -62, 190),
    (1480, 1540, 1780, 1840, 113, 282),
    (1801, 1862, 2100, 2159, 2, 163),
    (1840, 1900, 2140, 2200, 15, 244),
    (2159, 2219, 2459, 2519, 12, 177),
    (2480, 2540, 2780, 2839, 49, 210),
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Track {
    Captions,
    Sequence,
}
impl Track {
    pub fn for_name(name: &[u8]) -> io::Result<Self> {
        match name {
            b"ANIM_BG_IMG03.MZP" => Ok(Self::Captions),
            b"ANIM_BG_IMG241_00.MZP" => Ok(Self::Sequence),
            _ => Err(invalid("unknown STAW animation descriptor")),
        }
    }
    pub fn duration(self) -> usize {
        match self {
            Self::Captions => 2839,
            Self::Sequence => 36,
        }
    }
}

pub fn captions(tick: usize) -> impl Iterator<Item = (i32, i32, i32, u8)> {
    CAPTIONS
        .iter()
        .enumerate()
        .filter_map(move |(row, &(start, full, leave, end, x, y))| {
            let t = u16::try_from(tick).ok()?;
            if t < start || t >= end {
                return None;
            }
            let phase = if t < full {
                f32::from(t - start) / f32::from(full - start) - 1.0
            } else if t > leave {
                f32::from(t - leave) / f32::from(end - leave)
            } else {
                0.0
            };
            let opacity = ((1.0 - phase.abs()) * 255.0).round() as u8;
            let y = (f32::from(y) - phase * 30.0) * 272.0 / 600.0;
            Some((
                row as i32,
                i32::from(x) * 36 / 5,
                (y * 16.0).round() as i32,
                opacity,
            ))
        })
}

// Entry 47: the first cell also covers the six-tick lead-in.
pub fn sequence_row(tick: usize) -> i32 {
    match tick {
        0..=15 => 0,
        16..=25 => 1,
        _ => 2,
    }
}

#[test]
fn simultaneous_captions_and_end_points() {
    let visible = |t| {
        captions(t)
            .filter(|c| c.3 != 0)
            .map(|c| c.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(visible(150), [0, 1, 2]);
    assert_eq!(visible(500), [3]);
    assert_eq!(visible(730), [3, 4]);
    assert!(visible(Track::Captions.duration()).is_empty());
    assert_eq!([15, 16, 25, 26, 36].map(sequence_row), [0, 1, 1, 2, 2]);
}

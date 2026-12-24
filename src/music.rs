use crate::invalid;
use std::{io, ops::Range};

/// Mashiro BGM WAVE profile. Positions are in audible sample frames,
/// independent of the decoder's treatment of leading padding.
#[derive(Debug, PartialEq)]
pub struct MusicTiming {
    pub rate: u32,
    pub samples: u32,
    pub first_sample: u32,
    pub loop_region: Range<u32>,
}
impl MusicTiming {
    pub fn parse(d: &[u8]) -> io::Result<Self> {
        // Limit interpretation to the verified fmt(52), fact(8), smpl(60) layout.
        if d.len() < 164 {
            return Err(invalid("short music header"));
        }
        let word = |p: usize| u32::from_le_bytes(d[p..p + 4].try_into().unwrap());
        if &d[..4] != b"RIFF"
            || word(4) as usize != d.len() - 8
            || &d[8..16] != b"WAVEfmt "
            || word(16) != 52
            || &d[20..24] != b"\xfe\xff\x02\0"
            || word(24) != 44100
            || &d[44..60] != b"\xbf\xaa\x23\xe9\x58\xcb\x71\x44\xa1\x19\xff\xfa\x01\xe4\xce\x62"
            || &d[72..76] != b"fact"
            || word(76) != 8
            || &d[88..92] != b"smpl"
            || word(92) != 60
            || word(124) != 1
            || word(136) != 0
            || word(148) != 0
            || word(152) != 0
            || &d[156..160] != b"data"
            || word(160) == 0
            || word(160) as usize != d.len() - 164
        {
            return Err(invalid("unsupported music profile"));
        }
        Self::from_points(word(80), word(84), word(140), word(144))
    }
    fn from_points(samples: u32, first_sample: u32, start: u32, last: u32) -> io::Result<Self> {
        let err = || invalid("invalid music loop");
        let start = start.checked_sub(first_sample).ok_or_else(err)?;
        let end = last
            .checked_sub(first_sample)
            .and_then(|v| v.checked_add(1))
            .ok_or_else(err)?;
        if start >= end || end > samples {
            return Err(err());
        }
        Ok(Self {
            rate: 44100,
            samples,
            first_sample,
            loop_region: start..end,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn points() {
        assert_eq!(
            MusicTiming::from_points(100, 30, 30, 129)
                .unwrap()
                .loop_region,
            0..100
        );
        assert_eq!(
            MusicTiming::from_points(100, 30, 60, 129)
                .unwrap()
                .loop_region,
            30..100
        );
        for (s, e) in [(29, 129), (31, 30), (30, 130), (30, 29)] {
            assert!(MusicTiming::from_points(100, 30, s, e).is_err())
        }
        assert!(MusicTiming::from_points(u32::MAX, 0, 0, u32::MAX).is_err());
    }
}

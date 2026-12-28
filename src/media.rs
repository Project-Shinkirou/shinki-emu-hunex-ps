//! In-process PSP codecs for platforms without a desktop FFmpeg executable.
//! Retain the existing bounded pipe, clocks, cancellation and Kira mixer.
use crate::invalid;
use rust_h264::{
    decoder::{Frame, OrderedDecoder},
    nal::parse_annex_b,
};
use std::{
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub enum Input {
    #[cfg_attr(not(portable_media), allow(dead_code))]
    H264,
    Oma,
}
#[derive(Clone, Copy)]
pub enum Output {
    Stereo16 { rate: u32 },
    #[cfg_attr(not(portable_media), allow(dead_code))]
    Rgba { width: usize, height: usize },
}

struct Blocks<F> {
    refill: F,
    data: Vec<u8>,
    offset: usize,
}

impl<F: FnMut(&mut Vec<u8>) -> io::Result<()>> Read for Blocks<F> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.offset == self.data.len() {
            self.offset = 0;
            self.data.clear();
            (self.refill)(&mut self.data)?;
        }
        let n = self.data[self.offset..].as_ref().read(out)?;
        self.offset += n;
        Ok(n)
    }
}

fn read_blocks<T>(
    refill: impl FnMut(&mut Vec<u8>) -> io::Result<()>,
    consume: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    consume(&mut Blocks {
        refill,
        data: Vec::new(),
        offset: 0,
    })
}

fn rgba(frame: Frame, w: usize, h: usize, out: &mut Vec<u8>) -> io::Result<()> {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0
        || height == 0
        || frame.bit_depth != 8
        || frame.u.len() != width.div_ceil(2) * height.div_ceil(2)
    {
        return Err(invalid("expected 8-bit 4:2:0 PSP video"));
    }
    let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
    out.reserve(w * h * 4);
    for y in 0..h {
        let sy = y * height / h;
        for x in 0..w {
            let sx = x * width / w;
            let uv = (sy / 2) * width.div_ceil(2) + sx / 2;
            let l = 298 * (i32::from(frame.y[sy * width + sx]) - 16);
            let u = i32::from(frame.u[uv]) - 128;
            let v = i32::from(frame.v[uv]) - 128;
            out.extend_from_slice(&[
                clamp(l + 409 * v),
                clamp(l - 100 * u - 208 * v),
                clamp(l + 516 * u),
                255,
            ]);
        }
    }
    Ok(())
}

pub fn decode<T>(
    _: &Path,
    input: Input,
    bytes: &[u8],
    output: Output,
    cancel: &AtomicBool,
    consume: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    let check = || {
        if cancel.load(Ordering::Acquire) {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    check()?;
    match (input, output) {
        (Input::H264, Output::Rgba { width, height }) => {
            let mut nals = parse_annex_b(bytes).into_iter();
            let mut decoder = OrderedDecoder::new();
            let mut pending = Vec::new().into_iter();
            let mut drained = false;
            read_blocks(
                move |out| loop {
                    check()?;
                    if let Some(frame) = pending.next() {
                        return rgba(frame, width, height, out);
                    }
                    if let Some(nal) = nals.next() {
                        pending = decoder
                            .decode_nal(&nal)
                            .map_err(|_| invalid("invalid PSP H.264 stream"))?
                            .into_iter();
                    } else if !drained {
                        pending = decoder.flush().into_iter();
                        drained = true;
                    } else {
                        return Ok(());
                    }
                },
                consume,
            )
        }
        (
            Input::Oma,
            Output::Stereo16 {
                rate: rate @ (44100 | 48000),
            },
        ) => {
            if bytes.len() <= 96
                || !bytes.starts_with(b"EA3")
                || bytes[32] != 1
                || !matches!(bytes[34] & 0xfc, 0x24 | 0x28)
            {
                return Err(invalid("unsupported PSP OMA header"));
            }
            let channels = ((bytes[34] >> 2) & 7) as usize;
            let packet = (usize::from(u16::from_be_bytes([bytes[34], bytes[35]]) & 1023) + 1) * 8;
            let mut packets = bytes[96..].chunks_exact(packet);
            if !packets.remainder().is_empty() {
                return Err(invalid("truncated ATRAC3plus frame"));
            }
            let mut decoder = libatrac::Atrac3PlusDecoder::new(channels as u16, packet)
                .map_err(io::Error::other)?;
            let mut pcm = [0i16; 4096];
            let mut phase = 0;
            let mut previous = None;
            read_blocks(
                move |out| {
                    check()?;
                    let Some(data) = packets.next() else {
                        return Ok(());
                    };
                    let count = decoder
                        .decode_i16(data, &mut pcm)
                        .map_err(io::Error::other)?;
                    for frame in pcm[..count * channels].chunks_exact(channels) {
                        let pair = [frame[0], frame[channels - 1]];
                        let prev = previous.unwrap_or(pair);
                        // Preserve phase across packets when resampling PMF audio.
                        phase += rate;
                        while phase >= 44100 {
                            phase -= 44100;
                            for (a, b) in prev.into_iter().zip(pair) {
                                let v = i64::from(b)
                                    + (i64::from(a) - i64::from(b)) * i64::from(phase)
                                        / i64::from(rate);
                                out.extend_from_slice(&(v as i16).to_le_bytes());
                            }
                        }
                        previous = Some(pair);
                    }
                    Ok(())
                },
                consume,
            )
        }
        _ => Err(invalid("unsupported PSP decoder configuration")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_truncated_audio_and_honors_cancellation() {
        let stop = AtomicBool::new(false);
        let run = || {
            decode(
                Path::new(""),
                Input::Oma,
                b"EA3",
                Output::Stereo16 { rate: 44100 },
                &stop,
                |_| Ok(()),
            )
        };
        assert_eq!(run().unwrap_err().kind(), io::ErrorKind::InvalidData);
        stop.store(true, Ordering::Release);
        assert_eq!(run().unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    #[ignore = "requires a local PSP movie via HUNEX_TEST_MOVIE"]
    fn decodes_psp_movie() -> io::Result<()> {
        let stop = AtomicBool::new(false);
        let bytes =
            std::fs::read(std::env::var_os("HUNEX_TEST_MOVIE").expect("set HUNEX_TEST_MOVIE"))?;
        let streams = roukaku_legacy_media::psmf::split(&bytes, &stop)?;
        let mut frame = vec![0; 480 * 272 * 4];
        decode(
            Path::new(""),
            Input::H264,
            &streams.avc,
            Output::Rgba {
                width: 480,
                height: 272,
            },
            &stop,
            |reader| {
                reader.read_exact(&mut frame)?;
                assert!(frame.chunks_exact(4).all(|p| p[3] == 255));
                let n = io::copy(reader, &mut io::sink())?;
                assert!(n > 0 && n.is_multiple_of(frame.len() as u64));
                eprintln!("{} video frames", 1 + n / frame.len() as u64);
                Ok(())
            },
        )?;
        if !streams.oma.is_empty() {
            decode(
                Path::new(""),
                Input::Oma,
                &streams.oma,
                Output::Stereo16 { rate: 48000 },
                &stop,
                |reader| {
                    let n = io::copy(reader, &mut io::sink())?;
                    assert!(n > 0 && n.is_multiple_of(4));
                    eprintln!("{} stereo frames", n / 4);
                    Ok(())
                },
            )?;
        }
        Ok(())
    }
}

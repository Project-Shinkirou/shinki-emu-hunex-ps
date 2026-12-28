//! Session-paced audio. Kira renders into the host buffer; no device backend is opened.
use crate::media::{self, Input, Output};
use crate::{Catalog, Member, banks, invalid, scene::Bgm, voice_wave};
use kira::{
    AudioManager, AudioManagerSettings, Frame, Tween,
    backend::{Backend, Renderer},
    sound::{
        PlaybackPosition::Samples,
        PlaybackState,
        static_sound::{StaticSoundData, StaticSoundHandle},
    },
};
use roukaku_legacy_media::cri;
use shinki_emu_sdk::{
    host_audio::HostAudioSink,
    runtime::{AudioSink, PcmFormat, PcmFormatSpec},
};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const RATE: u32 = 48_000;
const TICK: usize = RATE as usize / 60;

struct Host(Option<Renderer>);

impl Backend for Host {
    type Settings = ();
    type Error = io::Error;

    fn setup(_: (), _: usize) -> io::Result<(Self, u32)> {
        Ok((Self(None), RATE))
    }

    fn start(&mut self, renderer: Renderer) -> io::Result<()> {
        self.0 = Some(renderer);
        Ok(())
    }
}

pub struct Sound {
    sink: Arc<HostAudioSink>,
    mixer: AudioManager<Host>,
    buffer: Vec<f32>,
    cancel: Arc<AtomicBool>,
    ffmpeg: PathBuf,
    bgm: File,
    voices: [File; 2],
    vse: File,
    se: Vec<u8>,
    clips: Vec<Member>,
    labels: [Vec<Vec<u8>>; 2],
    music: Option<StaticSoundHandle>,
    voice: Option<StaticSoundHandle>,
    effects: [Option<StaticSoundHandle>; 3],
}

impl Sound {
    pub fn new(root: &Path, sink: Arc<HostAudioSink>) -> io::Result<Self> {
        let names = fs::read(root.join("se_nam.mrg"))?;
        let table = |bank| -> io::Result<Vec<Vec<u8>>> {
            let mut rows = banks::labels(&names, bank)?;
            if rows.pop() != Some(&[][..]) {
                return Err(invalid("missing effect label terminator"));
            }
            Ok(rows.into_iter().map(<[u8]>::to_vec).collect())
        };
        let se = fs::read(root.join("se.acx"))?;
        let clips = banks::acx(&se)?;
        let labels = [table(2)?, table(3)?];
        if labels[1].len() != clips.len() {
            return Err(invalid("SE label count mismatch"));
        }
        sink.configure(PcmFormatSpec {
            sample_rate: RATE,
            channels: 2,
            format: PcmFormat::F32,
        })
        .map_err(io::Error::other)?;
        Ok(Self {
            sink,
            mixer: AudioManager::new(AudioManagerSettings::default())?,
            buffer: vec![0.; TICK * 2],
            cancel: Arc::default(),
            ffmpeg: PathBuf::new(),
            bgm: File::open(root.join("bgm.afs"))?,
            voices: [
                File::open(root.join("voice.mrg"))?,
                File::open(root.join("voice2.mrg"))?,
            ],
            vse: File::open(root.join("vse.afs"))?,
            se,
            clips,
            labels,
            music: None,
            voice: None,
            effects: Default::default(),
        })
    }

    pub fn set_ffmpeg(&mut self, path: &Path) {
        self.ffmpeg = path.to_owned();
    }

    pub fn set_cancel(&mut self, cancel: Arc<AtomicBool>) {
        self.cancel = cancel;
    }

    /// Fade duration is in milliseconds, after the VM's argument scaling.
    pub fn music(&mut self, c: &Catalog, track: i16, fade: i16) -> io::Result<()> {
        self.start_music(c, Bgm { track, volume: 255 }, fade)
    }

    pub(crate) fn resume_audio(
        &mut self,
        c: &Catalog,
        bgm: Bgm,
        effects: [i16; 3],
    ) -> io::Result<()> {
        let mut clips = [None, None, None];
        for (clip, id) in clips.iter_mut().zip(effects) {
            if id != -1 {
                *clip = Some(self.effect_data(c, id)?.loop_region(..));
            }
        }
        self.start_music(c, bgm, 0)?;
        self.stop_voice();
        for (channel, clip) in clips.into_iter().enumerate() {
            self.stop_effect(channel, 0);
            if let Some(data) = clip {
                self.effects[channel] = Some(self.mixer.play(data).map_err(io::Error::other)?);
            }
        }
        Ok(())
    }

    fn start_music(&mut self, c: &Catalog, bgm: Bgm, fade: i16) -> io::Result<()> {
        let Some((mut wave, timing)) = bgm.load(c, &mut self.bgm)? else {
            self.stop(fade);
            return Ok(());
        };
        let region = timing.loop_region;
        let data = self
            .atrac(&mut wave, 164)?
            .volume(kira::Decibels(
                20.0 * (f32::from(bgm.volume) / 255.0).max(0.0001).log10(),
            ))
            .loop_region(Samples(region.start as usize)..Samples(region.end as usize))
            .fade_in_tween((fade > 0).then(|| tween(fade)));
        let next = self.mixer.play(data).map_err(io::Error::other)?;
        self.stop(fade);
        self.music = Some(next);
        Ok(())
    }

    pub fn stop(&mut self, fade: i16) {
        if let Some(mut handle) = self.music.take() {
            handle.stop(tween(fade));
        }
    }

    /// `id` is the numeric script ordinal, not the bank-tagged archive ID.
    pub fn voice(&mut self, c: &Catalog, id: u32) -> io::Result<()> {
        let id = id as usize;
        let split = c.voices[0].len();
        let (bank, index) = if id < split { (0, id) } else { (1, id - split) };
        let entry = c.voices[bank]
            .get(index)
            .ok_or_else(|| invalid("unknown voice"))?;
        let mut bytes = Vec::with_capacity(entry.length as usize);
        entry
            .reader(&mut self.voices[bank])?
            .read_to_end(&mut bytes)?;
        let mut wave = voice_wave(&bytes)?;
        let data = self.atrac(&mut wave, 96)?;
        let next = self.mixer.play(data).map_err(io::Error::other)?;
        self.stop_voice();
        self.voice = Some(next);
        Ok(())
    }

    pub fn stop_voice(&mut self) {
        if let Some(mut handle) = self.voice.take() {
            handle.stop(tween(0));
        }
    }

    pub fn voicing(&self) -> bool {
        self.voice
            .as_ref()
            .is_some_and(|h| h.state() != PlaybackState::Stopped)
    }

    pub fn stop_effect(&mut self, channel: usize, fade: i16) {
        if let Some(mut h) = self.effects[channel % 3].take() {
            h.stop(tween(fade));
        }
    }

    pub(crate) fn effect_id(&self, name: &[u8]) -> io::Result<i16> {
        let lookup = |bank: usize| {
            self.labels[bank]
                .iter()
                .position(|n| n.eq_ignore_ascii_case(name))
        };
        let id = lookup(1)
            .map(|i| 10000 + i)
            .or_else(|| lookup(0))
            .ok_or_else(|| invalid("unknown sound effect"))?;
        i16::try_from(id).map_err(|_| invalid("invalid sound effect index"))
    }

    fn effect_data(&mut self, c: &Catalog, id: i16) -> io::Result<StaticSoundData> {
        let owned;
        let bytes = if id >= 10000 {
            let clip = self
                .clips
                .get((id - 10000) as usize)
                .ok_or_else(|| invalid("invalid ACX effect"))?;
            &self.se[clip.offset as usize..(clip.offset + clip.length) as usize]
        } else {
            owned = c
                .effects
                .get(id as usize)
                .ok_or_else(|| invalid("invalid VSE effect"))?
                .read(&mut self.vse, 16 << 20)?;
            &owned[..]
        };
        let cri::Audio::Pcm {
            sample_rate,
            frames,
            ..
        } = cri::decode(bytes, &self.cancel)?
        else {
            return Err(invalid("expected PCM sound effect"));
        };
        if frames.is_empty() {
            return Err(invalid("empty sound effect"));
        }
        Ok(StaticSoundData {
            sample_rate,
            frames: frames.into_iter().map(|[l, r]| Frame::new(l, r)).collect(),
            settings: Default::default(),
            slice: None,
        })
    }

    pub(crate) fn effect(
        &mut self,
        c: &Catalog,
        channel: usize,
        id: i16,
        looping: bool,
    ) -> io::Result<()> {
        let data = self.effect_data(c, id)?;
        let data = if looping { data.loop_region(..) } else { data };
        let next = self.mixer.play(data).map_err(io::Error::other)?;
        self.stop_effect(channel, 0);
        self.effects[channel % 3] = Some(next);
        Ok(())
    }

    /// Advance only on an unpaused game tick. A cancelled write retires its buffer.
    pub fn tick(&mut self) -> io::Result<()> {
        let renderer = self
            .mixer
            .backend_mut()
            .0
            .as_mut()
            .expect("started Kira backend");
        renderer.on_start_processing();
        renderer.process(&mut self.buffer, 2);
        self.buffer = self
            .sink
            .write(std::mem::take(&mut self.buffer))
            .map_err(io::Error::other)?
            .ok_or(io::ErrorKind::Interrupted)?;
        Ok(())
    }

    fn atrac(&self, wave: &mut [u8], payload: usize) -> io::Result<StaticSoundData> {
        if !crate::PORTABLE_MEDIA && (!self.ffmpeg.is_absolute() || !self.ffmpeg.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "ATRAC playback requires an absolute FFmpeg executable path",
            ));
        }
        let (oma, skip, samples) = oma_stream(wave, payload)?;
        media::decode(
            &self.ffmpeg,
            Input::Oma,
            oma,
            Output::Stereo16 { rate: 44100 },
            &self.cancel,
            |reader| {
                let mut scratch = [0u8; 16384];
                let mut discard = skip * 4;
                while discard > 0 {
                    let n = discard.min(scratch.len());
                    reader.read_exact(&mut scratch[..n])?;
                    discard -= n;
                }
                let mut frames = Vec::with_capacity(samples);
                while frames.len() < samples {
                    let n = (samples - frames.len()).min(scratch.len() / 4) * 4;
                    reader.read_exact(&mut scratch[..n])?;
                    frames.extend(scratch[..n].as_chunks::<4>().0.iter().map(|&[a, b, c, d]| {
                        Frame::new(
                            i16::from_le_bytes([a, b]) as f32 / 32768.,
                            i16::from_le_bytes([c, d]) as f32 / 32768.,
                        )
                    }));
                }
                io::copy(reader, &mut io::sink())?;
                Ok(StaticSoundData {
                    sample_rate: 44100,
                    frames: frames.into(),
                    settings: Default::default(),
                    slice: None,
                })
            },
        )
    }
}

fn tween(ms: i16) -> Tween {
    Tween {
        duration: Duration::from_millis(ms.max(0) as u64),
        ..Default::default()
    }
}

/// Playback accepts OMA, not WAVE. Replace the already-consumed RIFF metadata
/// with an EA3 header in place; preserve every compressed packet unchanged.
pub(crate) fn oma_stream(wave: &mut [u8], payload: usize) -> io::Result<(&[u8], usize, usize)> {
    // Voice banks contain 280-byte mono and 376-byte mono/stereo packets.
    // BGM uses 744-byte stereo packets.
    if wave.len() < payload || !matches!(payload, 96 | 164) {
        return Err(invalid("short ATRAC WAVE"));
    }
    let word = |p: usize| u32::from_le_bytes(wave[p..p + 4].try_into().unwrap()) as usize;
    if !matches!(
        (payload, &wave[22..24], &wave[62..64]),
        (96, [1, 0], [0x24, 0x22 | 0x2e])
            | (96, [2, 0], [0x28, 0x2e])
            | (164, [2, 0], [0x28, 0x5c])
    ) {
        return Err(invalid("unsupported ATRAC packet profile"));
    }
    let packet = u16::from_le_bytes([wave[32], wave[33]]) as usize;
    let params = [wave[62], wave[63]];
    let len = wave.len() - payload;
    if &wave[12..16] != b"fmt "
        || word(16) != 52
        || wave[20..22] != [0xfe, 0xff]
        || word(24) != 44100
        || wave[44..60] != *b"\xbf\xaa\x23\xe9\x58\xcb\x71\x44\xa1\x19\xff\xfa\x01\xe4\xce\x62"
        || &wave[72..76] != b"fact"
        || word(76) != 8
        || &wave[payload - 8..payload - 4] != b"data"
        || word(payload - 4) != len
        || packet != ((u16::from_be_bytes(params) as usize & 0x3ff) + 1) * 8
        || !len.is_multiple_of(packet)
    {
        return Err(invalid("unsupported ATRAC3plus WAVE profile"));
    }
    // Raw ATRAC3plus output includes the decoder's 368-frame delay in
    // addition to the stream-specific offset in fact. Loop points are audible.
    let skip = word(84) + 368;
    let samples = word(80);
    if samples == 0 || skip + samples > len / packet * 2048 {
        return Err(invalid("invalid ATRAC sample span"));
    }
    let oma = &mut wave[payload - 96..];
    oma[..96].fill(0);
    oma[..8].copy_from_slice(b"EA3\x01\x00\x60\xff\xff");
    oma[32..36].copy_from_slice(&[1, 0, params[0], params[1]]);
    Ok((oma, skip, samples))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atrac_rewrap_preserves_packets_and_rejects_audible_overrun() {
        let mut wave = vec![0; 96 + 280];
        wave[12..16].copy_from_slice(b"fmt ");
        wave[16] = 52;
        wave[20..24].copy_from_slice(&[0xfe, 0xff, 1, 0]);
        wave[24..28].copy_from_slice(&44100u32.to_le_bytes());
        wave[32..34].copy_from_slice(&280u16.to_le_bytes());
        wave[44..60]
            .copy_from_slice(b"\xbf\xaa\x23\xe9\x58\xcb\x71\x44\xa1\x19\xff\xfa\x01\xe4\xce\x62");
        wave[62..64].copy_from_slice(&[0x24, 0x22]);
        wave[72..76].copy_from_slice(b"fact");
        wave[76] = 8;
        wave[80..84].copy_from_slice(&1600u32.to_le_bytes());
        wave[84] = 81;
        wave[88..92].copy_from_slice(b"data");
        wave[92..96].copy_from_slice(&280u32.to_le_bytes());
        wave[96..].fill(0xab);
        assert!(oma_stream(&mut wave, 96).is_err());
        wave[84] = 80;
        for (channels, mode) in [(1, 0x24), (2, 0x28)] {
            let mut regular = wave.clone();
            regular.resize(96 + 376, 0xab);
            regular[22] = channels;
            regular[32..34].copy_from_slice(&376u16.to_le_bytes());
            regular[62..64].copy_from_slice(&[mode, 0x2e]);
            regular[92..96].copy_from_slice(&376u32.to_le_bytes());
            let (oma, _, _) = oma_stream(&mut regular, 96).unwrap();
            assert_eq!(&oma[32..36], &[1, 0, mode, 0x2e]);
        }
        let (oma, skip, count) = oma_stream(&mut wave, 96).unwrap();
        assert_eq!((skip, count), (448, 1600));
        assert_eq!(&oma[32..36], &[1, 0, 0x24, 0x22]);
        assert_eq!(&oma[96..], &[0xab; 280]);
    }
}

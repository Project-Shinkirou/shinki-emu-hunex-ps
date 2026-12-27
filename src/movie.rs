//! ULJM05889 movie actions. Only the session thread writes host audio. While a
//! movie owns the output, the ordinary mixer and the script are suspended.
use crate::invalid;
use crate::media::{self, Input, Output};
use roukaku_legacy_media::{frames, psmf};
use shinki_emu_formats::psp::{Button, SCREEN_SIZE};
use shinki_emu_sdk::{host_audio::HostAudioSink, runtime::AudioSink};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    thread::{self, JoinHandle},
};

const RATE: u32 = 48_000;
const TICK: usize = RATE as usize / 60;
const RGBA: usize = SCREEN_SIZE.0 * SCREEN_SIZE.1 * 4;
const SKIP: u32 = Button::Start as u32 | Button::Circle as u32 | Button::Cross as u32;

#[derive(Clone, Copy)]
pub struct Clip {
    file: &'static str,
    skippable: bool,
    bypass_on_fast_forward: bool,
}

impl Clip {
    // 0x674bc resolves the second field before queuing action 1. The two
    // language tables at 0x42f24 have identical entries in this release.
    pub fn mvpl_resolved(index: i16, skippable: bool) -> io::Result<Self> {
        let file = *crate::profile::MOVIES
            .get(index as usize)
            .ok_or_else(|| invalid("unknown MVPL index"))?;
        Ok(Self {
            file,
            skippable,
            bypass_on_fast_forward: index < 2,
        })
    }

    // 0x69d00 queues action 10 with skip enabled. The first three rows of
    // 0x4306c refer to 1, 1 and 21 consecutive ALLPAC members respectively.
    // Their concatenations are byte-identical to these standalone streams.
    pub fn stmv(index: i16) -> io::Result<Self> {
        let file = *crate::profile::MOTIONS
            .get(index as usize)
            .ok_or_else(|| invalid("unknown STMV index"))?;
        Ok(Self {
            file,
            skippable: true,
            bypass_on_fast_forward: true,
        })
    }

    pub fn bypass(self, fast_forward: bool) -> bool {
        fast_forward && self.bypass_on_fast_forward
    }
}

// A fixed number of buffers circulates between the decoder and the player.
// Closing the return path releases a worker stalled by a pause or slow host.
struct Pipe {
    recycle: Option<Sender<Vec<u8>>>,
    ready: Receiver<Vec<u8>>,
    worker: Option<JoinHandle<io::Result<()>>>,
    cancel: Arc<AtomicBool>,
}

impl Pipe {
    fn spawn(
        exe: PathBuf,
        input: Input,
        data: Vec<u8>,
        output: Output,
        shift: i64,
        cancel: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let (size, count) = match output {
            Output::Rgba { .. } => (RGBA, 4),
            Output::Stereo16 { .. } => (4 * TICK, 8),
        };
        let (recycle, free) = channel();
        let (send, ready) = channel();
        for _ in 0..count {
            recycle.send(vec![0; size]).expect("open buffer pool");
        }
        let stop = cancel.clone();
        let worker = thread::Builder::new()
            .name("hunex-pmf".into())
            .spawn(move || {
                media::decode(&exe, input, &data, output, &stop, |source| {
                    // Move the PCM origin before packetization, even when the
                    // offset crosses a 60 Hz packet boundary.
                    let trim = shift.min(0).unsigned_abs() * 4;
                    if io::copy(&mut Read::take(&mut *source, trim), &mut io::sink())? != trim {
                        return Err(invalid("PMF audio ends before its origin"));
                    }
                    let pad = shift.max(0) as u64 * 4;
                    let mut reader = io::repeat(0).take(pad).chain(source);
                    let mut empty = true;
                    while let Ok(mut buf) = free.recv() {
                        let mut n = 0;
                        while n < size {
                            let read = reader.read(&mut buf[n..])?;
                            if read == 0 {
                                break;
                            }
                            n += read;
                        }
                        if n == 0 {
                            return if empty {
                                Err(invalid("empty PMF stream"))
                            } else {
                                Ok(())
                            };
                        }
                        if n != size && (matches!(output, Output::Rgba { .. }) || n % 4 != 0) {
                            return Err(invalid("partial PMF frame"));
                        }
                        empty = false;
                        buf.truncate(n);
                        send.send(buf).map_err(|_| io::ErrorKind::Interrupted)?;
                        if n < size {
                            return Ok(());
                        }
                    }
                    Err(io::ErrorKind::Interrupted.into())
                })
            })?;
        Ok(Self {
            recycle: Some(recycle),
            ready,
            worker: Some(worker),
            cancel,
        })
    }

    fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self.ready.try_recv() {
            Ok(buf) => Ok(Some(buf)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                if let Some(worker) = self.worker.take() {
                    worker
                        .join()
                        .map_err(|_| io::Error::other("PMF decoder panicked"))??;
                }
                Ok(None)
            }
        }
    }

    fn recycle(&self, buf: Vec<u8>) {
        if let Some(tx) = &self.recycle {
            let _ = tx.send(buf);
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.recycle.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub struct Movie {
    clip: Clip,
    sink: Option<Arc<HostAudioSink>>,
    exe: PathBuf,
    cancel: Arc<AtomicBool>,
    prepare: Option<JoinHandle<io::Result<psmf::Streams>>>,
    delay: u8,
    playing: Option<Playing>,
}

struct Playing {
    timing: psmf::Timing,
    video: Pipe,
    audio: Option<Pipe>,
    frame: Option<Vec<u8>>,
    next: u64,
    submitted: u64,
    pcm: Vec<f32>,
}

impl Movie {
    pub fn start(root: &Path, clip: Clip, sink: Option<Arc<HostAudioSink>>) -> io::Result<Self> {
        let exe = if crate::PORTABLE_MEDIA {
            PathBuf::new()
        } else {
            std::env::var_os("SHINKI_EMU_FFMPEG")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute() && p.is_file())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "PMF requires an absolute SHINKI_EMU_FFMPEG path",
                    )
                })?
        };
        let mut file = File::open(root.join("MOVIE").join(clip.file))?;
        let size = file.metadata()?.len();
        if size > 64 << 20 {
            return Err(invalid("oversized PMF"));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let prepare = thread::Builder::new()
            .name("hunex-psmf".into())
            .spawn(move || {
                let mut data = vec![0; size as usize];
                for block in data.chunks_mut(256 << 10) {
                    if stop.load(Ordering::Acquire) {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    file.read_exact(block)?;
                }
                psmf::split(&data, &stop)
            })?;
        Ok(Self {
            clip,
            sink,
            exe,
            cancel,
            prepare: Some(prepare),
            // 0x5cb64 and 0x5ccbc: pre-roll before entering the player.
            delay: 20,
            playing: None,
        })
    }

    /// The decoder may retain the same picture across several 60 Hz ticks.
    pub fn frame_number(&self) -> Option<u64> {
        let playing = self.playing.as_ref()?;
        playing.frame.as_ref().map(|_| playing.next)
    }

    pub fn frame(&self) -> Option<&[u8]> {
        self.playing.as_ref()?.frame.as_deref()
    }

    /// Call only on unpaused 60 Hz ticks. Retire the movie on true or error.
    pub fn tick(&mut self, pressed: u32) -> io::Result<bool> {
        if let Some(task) = &self.prepare
            && task.is_finished()
        {
            let streams = self
                .prepare
                .take()
                .unwrap()
                .join()
                .map_err(|_| io::Error::other("PSMF demuxer panicked"))??;
            let video = Pipe::spawn(
                self.exe.clone(),
                Input::H264,
                streams.avc,
                Output::Rgba {
                    width: SCREEN_SIZE.0,
                    height: SCREEN_SIZE.1,
                },
                0,
                self.cancel.clone(),
            )?;
            let audio = if streams.oma.is_empty() || self.sink.is_none() {
                None
            } else {
                Some(Pipe::spawn(
                    std::mem::take(&mut self.exe),
                    Input::Oma,
                    streams.oma,
                    Output::Stereo16 { rate: RATE },
                    streams.timing.audio_samples(RATE),
                    self.cancel.clone(),
                )?)
            };
            self.playing = Some(Playing {
                timing: streams.timing,
                video,
                audio,
                frame: None,
                next: 0,
                submitted: 0,
                pcm: Vec::with_capacity(TICK * 2),
            });
        }
        self.delay = self.delay.saturating_sub(1);
        if self.delay != 0 {
            return Ok(false);
        }
        if self.clip.skippable && pressed & SKIP != 0 {
            self.cancel.store(true, Ordering::Release);
            if let Some(sink) = &self.sink {
                sink.discard_pending().map_err(io::Error::other)?;
            }
            return Ok(true);
        }
        match &mut self.playing {
            Some(p) => p.tick(self.sink.as_deref()),
            None => Ok(false),
        }
    }
}

impl Drop for Movie {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(task) = self.prepare.take() {
            let _ = task.join();
        }
    }
}

impl Playing {
    fn tick(&mut self, sink: Option<&HostAudioSink>) -> io::Result<bool> {
        // Pending includes any tail of the previous mixer. Subtract it from
        // this movie's submissions so queued PCM never advances the picture.
        let pending = if let Some(sink) = sink
            && self.audio.is_some()
        {
            if let Some(p) = sink.progress_v2().map_err(io::Error::other)? {
                p.accepted_frames
                    .saturating_sub(p.played_frames + p.discarded_frames)
            } else {
                let p = sink.progress().map_err(io::Error::other)?;
                p.accepted_frames.saturating_sub(p.played_frames)
            }
        } else {
            0
        };
        let played = self.submitted.saturating_sub(pending);
        while self.timing.at(self.next).as_nanos() * RATE as u128 <= played as u128 * 1_000_000_000
        {
            let Some(frame) = self.video.poll()? else {
                if self.video.worker.is_some() {
                    return Ok(false);
                }
                break;
            };
            if let Some(old) = self.frame.replace(frame) {
                self.video.recycle(old);
            }
            self.next += 1;
        }
        let Some(audio) = &mut self.audio else {
            self.submitted += TICK as u64;
            return Ok(self.video.worker.is_none());
        };
        let sink = sink.expect("audio decoder requires host output");
        self.pcm.clear();
        if let Some(buf) = audio.poll()? {
            self.pcm.extend(frames::pcm16(&buf, 2, 0, TICK)?.flatten());
            audio.recycle(buf);
        } else if audio.worker.is_some() {
            return Ok(false);
        } else if self.video.worker.is_none() {
            sink.flush().map_err(io::Error::other)?;
            return Ok(true);
        } else {
            // Keep the same host clock for a video tail after audio EOF.
            self.pcm.resize(TICK * 2, 0.0);
        }
        self.pcm = sink
            .write(std::mem::take(&mut self.pcm))
            .map_err(io::Error::other)?
            .ok_or(io::ErrorKind::Interrupted)?;
        self.submitted += self.pcm.len() as u64 / 2;
        Ok(false)
    }
}

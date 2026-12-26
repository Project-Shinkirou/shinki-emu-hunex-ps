// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{game::Game, player::Player, render::gpu::Gpu};
use shinki_emu_abi as abi;
use shinki_emu_formats::psp::{Button, FrameClock, Pad, keyboard};
#[cfg(not(target_arch = "wasm32"))]
use shinki_emu_sdk::gpu_scene::GpuSceneHost;
#[cfg(target_arch = "wasm32")]
type GpuSceneHost = ();
use shinki_emu_sdk::native::{NativeFailure as Failure, ServiceContext, lease_cpu};
use shinki_emu_sdk::{
    host_audio::HostAudioSink, presentation::PresentationRequests, runtime::AudioSink,
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const INITIAL_CONTEXT: u64 = 1;
pub(super) const OUTPUT_EPOCH: u64 = 1; // The raster size is fixed for each session.
const QUEUE_CAPACITY: usize = 32;

pub(super) enum Command {
    Key(Button, bool, bool),
    Move(i32, i32),
    Pointer(u32, bool),
    CancelPointer,
    Clear,
    Advance,
    SetPaused(bool),
    Wake,
}

struct Published {
    generation: u64,
    timestamp_ns: u64,
    pixels: Arc<Vec<u8>>,
}

struct Shared {
    services: ServiceContext,
    surface: abi::SurfaceInfo,
    published: Mutex<Option<Published>>,
    leases: Arc<AtomicUsize>,
    state: AtomicU32,
    pacing: PresentationRequests,
    audio: Option<Arc<HostAudioSink>>,
    stop: Arc<AtomicBool>,
    advance: AtomicBool,
    failure: Mutex<Option<String>>,
}

impl Shared {
    fn new(
        services: ServiceContext,
        surface: abi::SurfaceInfo,
        audio: Option<Arc<HostAudioSink>>,
    ) -> Self {
        Self {
            services,
            audio,
            stop: Arc::default(),
            advance: AtomicBool::new(false),
            failure: Mutex::default(),
            pacing: PresentationRequests::default(),
            surface,
            published: Mutex::new(None),
            leases: Arc::new(AtomicUsize::new(0)),
            state: AtomicU32::new(abi::SESSION_RUNNING),
        }
    }

    fn frame(&self, previous: abi::FrameIdentity) -> Result<abi::FrameSurface, Failure> {
        if self.state.load(Ordering::Acquire) == abi::SESSION_FAILED {
            return Err(worker_failure());
        }
        if self.services.cancelled.load(Ordering::Acquire) {
            return Err(cancelled());
        }
        let mut output = abi::FrameSurface {
            state: abi::FRAME_PENDING,
            reserved: 0,
            identity: abi::FrameIdentity {
                session_epoch: self.services.session,
                output_epoch: OUTPUT_EPOCH,
                generation: 0,
            },
            timestamp_ns: 0,
            info: self.surface,
            cpu: abi::CpuLease {
                pixels: abi::Bytes::EMPTY,
                owner: ptr::null_mut(),
                release: None,
            },
        };
        if let Some(published) = self.published.lock().unwrap().as_ref() {
            output.identity.generation = published.generation;
            output.timestamp_ns = published.timestamp_ns;
            if output.identity == previous {
                output.state = abi::FRAME_UNCHANGED;
            } else {
                output.cpu = lease_cpu(&published.pixels, &self.leases, |pixels| pixels.as_slice())
                    .ok_or_else(|| {
                        Failure::new(abi::CAPACITY, "HUNEX_LEASES", "return a CPU frame lease")
                    })?;
                output.state = abi::FRAME_READY;
            }
        }
        Ok(output)
    }
}

pub(super) struct Session {
    shared: Arc<Shared>,
    commands: SyncSender<Command>,
    worker: JoinHandle<bool>,
}

impl Session {
    pub(super) fn services(session: u64, cancellation: abi::CancellationService) -> ServiceContext {
        ServiceContext {
            session,
            epoch: AtomicU64::new(INITIAL_CONTEXT),
            cancelled: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            text: None,
            window: None,
            host_cancel: Some(cancellation),
        }
    }

    pub(super) fn start(
        services: ServiceContext,
        game: Game,
        surface: abi::SurfaceInfo,
        audio: Option<Arc<HostAudioSink>>,
        gpu: Option<GpuSceneHost>,
    ) -> Result<Self, Failure> {
        // The client owns a thread-affine GPU target. Negotiate on its worker
        // before exposing a raster to the host, including a declined target.
        let (opened, ready) = sync_channel::<Result<Arc<Shared>, String>>(1);
        let (commands, receiver) = sync_channel(QUEUE_CAPACITY);

        let worker = thread::Builder::new()
            .name("hunex".into())
            .spawn(move || {
                #[cfg(target_arch = "wasm32")]
                let gpu: Option<Box<Gpu>> = {
                    let _ = gpu;
                    None
                };
                #[cfg(not(target_arch = "wasm32"))]
                let gpu = match crate::render::gpu::Hosted::open(gpu, surface.raster) {
                    Ok(gpu) => gpu.map(|target| Box::new(target) as Box<Gpu>),
                    Err(err) => {
                        let _ = opened.send(Err(err.to_string()));
                        return false;
                    }
                };
                let actual = if gpu.is_some() {
                    surface
                } else {
                    self::surface()
                };
                let worker_shared = Arc::new(Shared::new(services, actual, audio));
                if opened.send(Ok(worker_shared.clone())).is_err() {
                    return false;
                }
                let result = catch_unwind(AssertUnwindSafe(|| {
                    run(&worker_shared, receiver, game, gpu)
                }));
                let completed =
                    matches!(result, Ok(Ok(()))) || worker_shared.stop.load(Ordering::Acquire);
                if let Ok(Err(e)) = result {
                    *worker_shared.failure.lock().unwrap() = Some(e.to_string());
                }
                worker_shared.services.invalidate();
                worker_shared.state.store(
                    if completed {
                        abi::SESSION_FINISHED
                    } else {
                        abi::SESSION_FAILED
                    },
                    Ordering::Release,
                );
                completed
            })
            .map_err(|_| {
                Failure::new(
                    abi::CORE_ERROR,
                    "HUNEX_WORKER_START",
                    "could not start the HuneX PS worker",
                )
            })?;
        let shared = match ready.recv() {
            Ok(Ok(shared)) => shared,
            failure => {
                let _ = worker.join();
                let message = failure
                    .ok()
                    .and_then(Result::err)
                    .unwrap_or_else(|| "worker failed during setup".into());
                return Err(Failure::new(abi::CORE_ERROR, "HUNEX_GPU_SETUP", message));
            }
        };
        Ok(Self {
            shared,
            commands,
            worker,
        })
    }

    pub(super) fn check_cancelled(&self) -> Result<(), Failure> {
        check_cancelled(&self.shared.services)
    }

    pub(super) fn surface(&self) -> abi::SurfaceInfo {
        self.shared.surface
    }

    pub(super) fn valid_frame(&self, id: abi::FrameIdentity) -> bool {
        id.session_epoch == self.shared.services.session
            && id.output_epoch == OUTPUT_EPOCH
            && id.generation != 0
    }
    pub(super) fn pacing(&self, hint: abi::FramePacingHint) -> abi::Status {
        self.shared.pacing.update_pacing(hint)
    }
    pub(super) fn in_story(&self) -> bool {
        self.shared.advance.load(Ordering::Acquire)
            && self.shared.state.load(Ordering::Acquire) == abi::SESSION_RUNNING
    }
    pub(super) fn enqueue(&self, command: Command) -> Result<(), Failure> {
        self.check_cancelled()?;
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => Failure::new(
                    abi::CAPACITY,
                    "HUNEX_QUEUE_FULL",
                    "HuneX PS input queue is full",
                ),
                TrySendError::Disconnected(_) => worker_failure(),
            })
    }

    pub(super) fn state(&self) -> abi::SessionState {
        let shared = &self.shared;
        let mut state = shared.state.load(Ordering::Acquire);
        let error = if state == abi::SESSION_FAILED {
            Failure::new(
                abi::CORE_ERROR,
                "HUNEX_SESSION",
                shared
                    .failure
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "worker failed".into()),
            )
            .diagnostic()
        } else {
            if shared.services.cancelled.load(Ordering::Acquire) {
                state = abi::SESSION_FINISHED;
            }
            abi::Error::default()
        };
        abi::SessionState {
            state,
            flags: 0,
            context_epoch: shared.services.epoch.load(Ordering::Acquire),
            output_epoch: OUTPUT_EPOCH,
            error,
        }
    }

    pub(super) fn frame(&self, previous: abi::FrameIdentity) -> Result<abi::FrameSurface, Failure> {
        self.shared.frame(previous)
    }

    pub(super) fn cancel(&self) {
        if self.shared.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shared.services.cancel();
        if let Some(audio) = &self.shared.audio {
            let _ = audio.cancel();
        }
        // A full queue already wakes the worker; a disconnected queue needs no wakeup.
        let _ = self.commands.try_send(Command::Wake);
    }

    pub(super) fn stop(self) -> Result<(), Failure> {
        self.cancel();
        match self.worker.join() {
            Ok(true) => Ok(()),
            Ok(false) | Err(_) => Err(worker_failure()),
        }
    }
}

pub(super) fn check_cancelled(services: &ServiceContext) -> Result<(), Failure> {
    if services.is_cancelled() {
        return Err(cancelled());
    }
    Ok(())
}

fn cancelled() -> Failure {
    Failure::new(
        abi::CANCELLED,
        "HUNEX_CANCELLED",
        "HuneX PS session cancelled",
    )
}

fn worker_failure() -> Failure {
    Failure::new(abi::PANICKED, "HUNEX_WORKER", "HuneX PS worker failed")
}

pub(super) fn surface() -> abi::SurfaceInfo {
    let size = abi::Extent {
        width: 480,
        height: 270,
    };
    abi::SurfaceInfo {
        kind: abi::SURFACE_CPU,
        pixel_format: abi::PIXEL_RGBA8,
        color: abi::COLOR_SRGB,
        alpha: abi::ALPHA_OPAQUE,
        rows: abi::ROWS_TOP_DOWN,
        logical: size,
        raster: size,
        stride: 480 * 4,
    }
}
pub(super) fn key(code: &str) -> Option<Button> {
    match code {
        "Enter" => Some(Button::Start),
        "KeyX" | "Space" => Some(Button::Circle),
        "KeyZ" => Some(Button::Cross),
        "KeyA" => Some(Button::Triangle),
        "KeyE" => Some(Button::R),
        "KeyQ" => Some(Button::L),
        _ => keyboard(code),
    }
}
pub(super) fn gamepad(index: u32) -> Option<Button> {
    use Button::*;
    [
        Cross, Triangle, Select, Start, Up, Down, Left, Right, Circle, Square, L, R,
    ]
    .get(index as usize)
    .copied()
}
fn run(
    shared: &Shared,
    commands: Receiver<Command>,
    game: Game,
    mut gpu: Option<Box<Gpu>>,
) -> std::io::Result<()> {
    let mut player = Player::new(&game, shared.audio.clone(), shared.stop.clone())?;
    let mut pad = Pad::default();
    let mut pointer = None;
    let mut cursor = (-1, -1);
    let mut holds = shinki_emu_sdk::input::KeyHolds::default();
    let mut clock = FrameClock::<60>::default();
    clock.restart();
    let start = Instant::now();
    let mut generation = 0;
    let mut last = 0;
    let mut paused = false;
    let mut next_present = start;
    let mut interval = Duration::ZERO;
    while !shared.services.is_cancelled() {
        if let Some(h) = shared.pacing.take_pacing() {
            interval = h.minimum_interval;
            next_present = h.next_refresh.unwrap_or_else(Instant::now);
        }
        if !paused {
            let frame = clock.frames();
            if frame != last {
                last = frame;
                player.tick(&pad)?;
                pad.update(pad.held, pad.analog);
            }
            shared
                .advance
                .store(player.can_advance(), Ordering::Release);
            if player.dirty && Instant::now() >= next_present {
                let pixels = player.draw(gpu.as_deref_mut())?;
                generation += 1;
                if let Some(target) = &mut gpu {
                    target.submit(generation, pixels)?;
                } else {
                    if pixels.len() != 480 * 270 * 4 {
                        return Err(crate::invalid("unexpected frame size"));
                    }
                    *shared.published.lock().unwrap() = Some(Published {
                        generation,
                        timestamp_ns: start.elapsed().as_nanos() as u64,
                        pixels: Arc::new(pixels),
                    });
                }
                next_present = Instant::now()
                    .checked_add(interval)
                    .unwrap_or_else(Instant::now);
            }
        }
        let timeout = if paused {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(4)
        };
        match commands.recv_timeout(timeout) {
            Ok(Command::SetPaused(value)) if value != paused => {
                paused = value;
                clock.freeze(value);
                pad.clear();
                holds.clear();
                pointer = None;
                if value && let Some(sink) = &shared.audio {
                    sink.discard_pending().map_err(std::io::Error::other)?;
                }
                shared.state.store(
                    if value {
                        abi::SESSION_PAUSED
                    } else {
                        abi::SESSION_RUNNING
                    },
                    Ordering::Release,
                );
            }
            Ok(Command::Clear) => {
                pointer = None;
                pad.clear();
                holds.clear();
            }
            Ok(Command::CancelPointer) => pointer = None,
            Ok(Command::Move(x, y)) => cursor = (x, y),
            Ok(Command::Pointer(button, true)) if !paused => {
                pointer = (cursor.0 >= 0 && cursor.1 >= 0).then_some((button, cursor.0, cursor.1))
            }
            Ok(Command::Pointer(button, false)) if !paused => {
                let (x, y) = cursor;
                if let Some((b, px, py)) = pointer.take()
                    && b == button
                    && x.abs_diff(px) < 16
                    && y.abs_diff(py) < 16
                    && (0..480).contains(&x)
                    && (0..270).contains(&y)
                {
                    player.tap(button, x, y)?;
                }
            }
            Ok(Command::Key(button, down, controller)) if !paused => {
                let Some(button) = holds.transition((controller, button), button, down) else {
                    continue;
                };
                let flag = button as u32;
                pad.update(
                    if down {
                        pad.held | flag
                    } else {
                        pad.held & !flag
                    },
                    [0, 0],
                );
                if pad.pressed != 0 {
                    player.press(&pad)?;
                }
            }
            Ok(Command::Advance) if !paused && player.can_advance() => player.advance()?,
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

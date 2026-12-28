// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{allpac::AllpacSpec, game::Game, session};
use session::{Command, Session};
use shinki_emu_abi as abi;
use shinki_emu_sdk::host_audio::HostAudioSink;
use shinki_emu_sdk::native::NativeFailure as Failure;
use shinki_emu_sdk::runtime::ConfigValue;
use std::sync::Arc;
use std::{
    ffi::c_void,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    ptr,
};

const FORMAT: abi::Bytes = abi::Bytes::from_static(b"psp-umd");
const PLUGIN_ID: abi::Bytes = abi::Bytes::from_static(b"shinki.emu.hunex-ps");
const KEY_FILE_FIELD: &str = "key_file";
const PATH_LIMIT: usize = 32_768;
const INPUT_LIMIT: usize = 256;

const KEY_EXTENSIONS: [abi::Bytes; 1] = [abi::Bytes::from_static(b"toml")];
static PATH_FIELDS: [abi::ConfigPathFieldV1; 1] = [abi::ConfigPathFieldV1 {
    field_id: abi::Bytes::from_static(KEY_FILE_FIELD.as_bytes()),
    filter_label: abi::Bytes::from_static(b"HuneX PS key.toml"),
    extensions: KEY_EXTENSIONS.as_ptr(),
    extension_count: KEY_EXTENSIONS.len(),
    validate: Some(validate_key_path),
}];
static CONFIG_PATHS: abi::ConfigPathsV1 = abi::ConfigPathsV1 {
    header: abi::ConfigPathsV1::HEADER,
    fields: PATH_FIELDS.as_ptr(),
    count: PATH_FIELDS.len(),
};
struct ConfigFields([abi::ConfigField; 1]);
// SAFETY: all fields reference static immutable memory for the library lifetime.
unsafe impl Sync for ConfigFields {}

static CONFIG_FIELDS: ConfigFields = ConfigFields([abi::ConfigField {
    id: abi::Bytes::from_static(KEY_FILE_FIELD.as_bytes()),
    label: abi::Bytes::from_static("密钥文件（key.toml）".as_bytes()),
    group: abi::Bytes::from_static("文件".as_bytes()),
    default_value: abi::ConfigValue {
        kind: abi::VALUE_STRING,
        reserved: 0,
        integer: 0,
        number: 0.0,
        text: abi::Bytes::EMPTY,
    },
    integer_min: 0,
    integer_max: 0,
    number_min: 0.0,
    number_max: 0.0,
    max_bytes: 1024,
    flags: abi::CONFIG_FLAG_FILE_PATH | abi::CONFIG_FLAG_GAME_RELATIVE,
    choices: ptr::null(),
    choice_count: 0,
    description: abi::Bytes::from_static(
        "解密加密 ALLPAC.MRG 所需的私有 key.toml；留空时自动读取游戏目录内 key.toml，明文目录无需提供。".as_bytes(),
    ),
    choice_labels: ptr::null(),
    step: 0.0,
    unit: abi::Bytes::EMPTY,
}]);

unsafe extern "C" fn validate_key_path(
    path: abi::Bytes,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let path = unsafe { path.text(abi::MAX_CONFIG_PATH_BYTES) }.map_err(invalid)?;
        let path = Path::new(path);
        if !path.is_absolute() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        AllpacSpec::from_key_file(path)
            .map(drop)
            .map_err(|_| Failure::new(abi::INVALID_ARGUMENT, "HUNEX_KEY_FILE", "invalid HuneX PS key.toml"))
    })
}

fn descriptor() -> abi::Descriptor {
    abi::Descriptor {
        header: abi::Header::of::<abi::Descriptor>(),
        family_id: abi::Bytes::from_static(b"hunex-ps"),
        plugin_id: PLUGIN_ID,
        version: abi::Bytes::from_static(
            option_env!("SHINKI_EMU_PRODUCT_VERSION")
                .unwrap_or(env!("CARGO_PKG_VERSION"))
                .as_bytes(),
        ),
        #[cfg(target_arch = "wasm32")]
        behavior: Some(abi::behaviors!(abi::CAP_CPU_SURFACE => 1)),
        #[cfg(not(target_arch = "wasm32"))]
        behavior: Some(abi::behaviors!(
            abi::CAP_CPU_SURFACE => 1,
            abi::CAP_RENDER_EXTENT => 1,
            abi::GPU_SCENE_SERVICE => 1,
            abi::ASSET_UPSCALE_SERVICE => 1,
        )),
        formats: &FORMAT,
        format_count: 1,
        configuration: CONFIG_FIELDS.0.as_ptr(),
        configuration_count: CONFIG_FIELDS.0.len(),
        display_name: abi::Bytes::from_static(b"Shinki HuneX PS"),
        family_name: abi::Bytes::from_static(b"HuneX PS"),
        #[cfg(target_arch = "wasm32")]
        render: abi::RenderExtentSupport::default(),
        #[cfg(not(target_arch = "wasm32"))]
        render: abi::RenderExtentSupport {
            min: abi::Extent {
                width: 480,
                height: 270,
            },
            max: abi::Extent {
                width: 4096,
                height: 4096,
            },
            flags: abi::RENDER_PRESERVE_ASPECT,
            ..Default::default()
        },
    }
}

static API: abi::CoreApi = abi::CoreApi {
    header: abi::Header::of::<abi::CoreApi>(),
    layout: abi::CORE_LAYOUT,
    describe: Some(describe),
    open: Some(open),
    input: Some(input),
    state: Some(state),
    cancel: Some(cancel),
    close: Some(close),
    extension: Some(shinki_emu_sdk::vfs_extension!(crate::vfs::mount, extension, mount_tree)),
};

/// Query entry for a statically linked host.
///
/// # Safety
/// A non-null `output` must be writable for one table pointer.
pub unsafe extern "C" fn hunex_query(
    version: u32,
    output: *mut *const abi::CoreApi,
) -> abi::Status {
    if output.is_null() {
        return abi::INVALID_ARGUMENT;
    }
    unsafe { output.write(ptr::null()) };
    if version != abi::ABI_VERSION {
        return abi::UNSUPPORTED;
    }
    unsafe { output.write(&API) };
    abi::OK
}

/// Query entry for a dynamically loaded core package.
///
/// # Safety
/// A non-null `output` must be writable for one table pointer.
#[cfg(feature = "dynamic-plugin-export")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shinki_emu_query(
    version: u32,
    output: *mut *const abi::CoreApi,
) -> abi::Status {
    unsafe { hunex_query(version, output) }
}

fn invalid(status: abi::Status) -> Failure {
    Failure::new(status, "HUNEX_REQUEST", "invalid HuneX PS ABI request")
}

fn boundary(error: *mut abi::Error, run: impl FnOnce() -> Result<(), Failure>) -> abi::Status {
    let result = catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| {
        Err(Failure::new(
            abi::PANICKED,
            "HUNEX_PANICKED",
            "HuneX PS callback panicked",
        ))
    });
    let (status, diagnostic) = match result {
        Ok(()) => (abi::OK, abi::Error::default()),
        Err(cause) if cause.status == abi::NO_MATCH => (abi::NO_MATCH, abi::Error::default()),
        Err(cause) => (cause.status, cause.diagnostic()),
    };
    if !error.is_null() {
        unsafe { error.write(diagnostic) };
    }
    status
}

unsafe extern "C" fn initialize(
    diagnostics: *const abi::Diagnostics,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let sink = unsafe { diagnostics.as_ref() }.ok_or_else(|| invalid(abi::INVALID_ARGUMENT))?;
        if !sink.header.accepts::<abi::Diagnostics>() || sink.emit.is_none() || sink.flush.is_none()
        {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        // HuneX PS emits no logs; errors are returned directly to the caller.
        Ok(())
    })
}

unsafe extern "C" fn describe(output: *mut abi::Descriptor, error: *mut abi::Error) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe {
            output.write(descriptor());
        }
        Ok(())
    })
}

fn load_game(
    path: &Path,
    key_file: Option<&Path>,
    cancelled: impl Fn() -> bool,
) -> Result<Game, Failure> {
    if path.as_os_str().is_empty() {
        return Err(invalid(abi::INVALID_ARGUMENT));
    }
    Game::load_with_key(path, key_file, cancelled).map_err(|e| match e.kind() {
        io::ErrorKind::Interrupted => invalid(abi::CANCELLED),
        io::ErrorKind::NotFound | io::ErrorKind::InvalidData | io::ErrorKind::Unsupported => {
            Failure::new(abi::NO_MATCH, "", "")
        }
        _ => Failure::new(abi::CORE_ERROR, "HUNEX_RESOURCE_IO", e.to_string()),
    })
}

unsafe extern "C" fn probe(
    path: abi::Bytes,
    output: *mut abi::ProbeResult,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        let path = Path::new(unsafe { path.text(PATH_LIMIT) }.map_err(invalid)?);
        let game = load_game(path, None, || false)?;
        // ProbeResult borrows module storage until the next ordinary ABI call.
        static PROBE_ID: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        let mut id = PROBE_ID.lock().unwrap();
        *id = game.game_id;
        let game_id = abi::Bytes::new(id.as_bytes());
        unsafe {
            output.write(abi::ProbeResult {
                game_id,
                format: FORMAT,
                confidence_permyriad: 10_000,
                reserved: 0,
            });
        }
        Ok(())
    })
}

unsafe extern "C" fn open(
    request: *const abi::OpenRequest,
    output: *mut abi::OpenResult,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        // Leave no owned handle on any failed open, even without a successful result.
        unsafe { (&raw mut (*output).session).write(ptr::null_mut()) };
        let request = unsafe { request.as_ref() }.ok_or_else(|| invalid(abi::INVALID_ARGUMENT))?;
        if !request.header.accepts::<abi::OpenRequest>()
            || !request.host.header.accepts::<abi::HostServices>()
            || request.host.cancellation.is_cancelled.is_none()
            || request.session_epoch == 0
            || descriptor()
                .render
                .validate_request(!cfg!(target_arch="wasm32"), request.render_extent)
                .is_err()
        {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        let entries = unsafe { shinki_emu_sdk::native::config_entries(descriptor(), request) }
            .map_err(invalid)?;
        let mut key_file: Option<PathBuf> = None;
        for entry in entries {
            if entry.id == KEY_FILE_FIELD
                && let ConfigValue::String(text) = entry.value
                && !text.is_empty()
            {
                key_file = Some(PathBuf::from(text));
            }
        }
        let path = Path::new(unsafe { request.game_path.text(PATH_LIMIT) }.map_err(invalid)?);
        let services = Session::services(request.session_epoch, request.host.cancellation);
        session::check_cancelled(&services)?;
        let game = load_game(path, key_file.as_deref(), || services.is_cancelled())?;
        session::check_cancelled(&services)?;
        #[cfg(target_arch = "wasm32")]
        let gpu: Option<()> = None;
        #[cfg(not(target_arch = "wasm32"))]
        let gpu = unsafe { shinki_emu_sdk::gpu_scene::GpuSceneHost::from_request(request) }
            .map_err(invalid)?;
        let mut surface = session::surface();
        if gpu.is_some() && request.render_extent != abi::Extent::default() {
            surface.raster = request.render_extent;
            surface.stride = u64::from(surface.raster.width) * 4;
        }
        let audio = unsafe { HostAudioSink::from_request(request) }
            .map_err(invalid)?
            .map(Arc::new);
        let session = Session::start(services, game, surface, audio, gpu)?;
        let surface = session.surface();
        if let Err(cause) = session.check_cancelled() {
            session.stop()?;
            return Err(cause);
        }
        unsafe {
            output.write(abi::OpenResult {
                session: Box::into_raw(Box::new(session)).cast(),
                context_epoch: session::INITIAL_CONTEXT,
                output_epoch: session::OUTPUT_EPOCH,
                surface,
            });
        }
        Ok(())
    })
}

/// The host serializes ordinary callbacks, and close waits for cancel to finish.
unsafe fn session_ref<'a>(handle: abi::Session) -> Result<&'a Session, Failure> {
    unsafe { handle.cast::<Session>().as_ref() }.ok_or_else(|| invalid(abi::INVALID_ARGUMENT))
}

unsafe extern "C" fn input(
    handle: abi::Session,
    events: *const abi::InputEvent,
    count: usize,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { session_ref(handle) }?;
        let events = unsafe { abi::borrowed_array(events, count, INPUT_LIMIT) }.map_err(invalid)?;
        for event in events {
            if event.pressed > 1 || event.repeat > 1 {
                return Err(invalid(abi::INVALID_ARGUMENT));
            }
            let command = match event.kind {
                abi::INPUT_KEY if event.repeat == 0 => {
                    let key = unsafe { event.physical_key.text(128) }.map_err(invalid)?;
                    let Some(button) = session::key(key) else {
                        continue;
                    };
                    Command::Key(button, event.pressed != 0, false)
                }
                0x10001 => {
                    if !event.x.is_finite() || event.x.abs() > 1.0 {
                        return Err(invalid(abi::INVALID_ARGUMENT));
                    }
                    let Some(button) = session::gamepad(event.button) else {
                        continue;
                    };
                    Command::Key(button, event.x > 0.5, true)
                }
                abi::INPUT_POINTER_MOVE => {
                    if !event.x.is_finite() || !event.y.is_finite() {
                        return Err(invalid(abi::INVALID_ARGUMENT));
                    }
                    let (x, y) = logical_point(session.surface().raster, event.x, event.y);
                    Command::Move(x, y)
                }
                abi::INPUT_POINTER_CANCEL => Command::CancelPointer,
                abi::INPUT_POINTER_BUTTON => {
                    if !event.x.is_finite() || !event.y.is_finite() {
                        return Err(invalid(abi::INVALID_ARGUMENT));
                    }
                    if !session.valid_frame(event.displayed) {
                        return Err(invalid(abi::STALE_CONTEXT));
                    }
                    Command::Pointer(event.button, event.pressed != 0)
                }
                abi::INPUT_WINDOW if event.window.focused == 0 || event.window.suspended != 0 => {
                    Command::Clear
                }
                _ => continue,
            };
            session.enqueue(command)?;
        }
        Ok(())
    })
}

unsafe extern "C" fn control(
    handle: abi::Session,
    code: u32,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { session_ref(handle) }?;
        match code {
            abi::CONTROL_PAUSE | abi::CONTROL_RESUME => {
                session.enqueue(Command::SetPaused(code == abi::CONTROL_PAUSE))
            }
            abi::CONTROL_CORE_BASE if session.in_story() => session.enqueue(Command::Advance),
            abi::CONTROL_CORE_BASE => Err(invalid(abi::INVALID_STATE)),
            _ => Err(invalid(abi::UNSUPPORTED)),
        }
    })
}
static ITEMS: [abi::SessionMenuItem; 1] = [abi::SessionMenuItem {
    control: abi::CONTROL_CORE_BASE,
    icon: abi::MENU_ICON_GENERIC,
    label: abi::Bytes::from_static(b"Advance"),
}];
static MENU: abi::SessionMenuApi = abi::SessionMenuApi {
    header: abi::SessionMenuApi::HEADER,
    items: ITEMS.as_ptr(),
    count: ITEMS.len(),
};
static PACING: abi::FramePacingV1 = abi::FramePacingV1 {
    header: abi::FramePacingV1::HEADER,
    update: Some(pacing),
};
unsafe extern "C" fn pacing(handle: abi::Session, hint: abi::FramePacingHint) -> abi::Status {
    match unsafe { session_ref(handle) } {
        Ok(s) => s.pacing(hint),
        Err(e) => e.status,
    }
}
static POINTER: abi::Header = abi::Header::of::<abi::Header>();
static GAMEPAD: abi::Header = abi::Header {
    size: std::mem::size_of::<abi::Header>() as u32,
    version: 1,
};
unsafe extern "C" fn set_paused(
    handle: abi::Session,
    paused: u32,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if paused > 1 {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { session_ref(handle) }?.enqueue(Command::SetPaused(paused != 0))
    })
}

static PAUSE: abi::SessionPauseV1 = abi::SessionPauseV1 {
    header: abi::SessionPauseV1::HEADER,
    set_paused: Some(set_paused),
};

unsafe extern "C" fn state(
    handle: abi::Session,
    output: *mut abi::SessionState,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { session_ref(handle) }?;
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { output.write(session.state()) };
        Ok(())
    })
}

unsafe extern "C" fn frame(
    handle: abi::Session,
    previous: abi::FrameIdentity,
    output: *mut abi::FrameSurface,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { session_ref(handle) }?;
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { output.write(session.frame(previous)?) };
        Ok(())
    })
}

unsafe extern "C" fn cancel(handle: abi::Session) {
    if let Some(session) = unsafe { handle.cast::<Session>().as_ref() } {
        session.cancel();
    }
}

unsafe extern "C" fn close(handle: abi::Session, error: *mut abi::Error) -> abi::Status {
    boundary(error, || {
        if handle.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { Box::from_raw(handle.cast::<Session>()) }.stop()
    })
}

unsafe extern "C" fn extension(
    name: abi::Bytes,
    version: u32,
    output: *mut *const std::ffi::c_void,
) -> abi::Status {
    unsafe { abi::extensions_v1(resolve_v1, name, version, output) }
}

unsafe extern "C" fn resolve_v1(
    name: abi::Bytes,
    version: u32,
    output: *mut *const c_void,
) -> abi::Status {
    if output.is_null() {
        return abi::INVALID_ARGUMENT;
    }
    unsafe { output.write(ptr::null()) };
    const STANDARD: abi::StandardExtensions =
        abi::standard_extensions!(Some(initialize), Some(probe), Some(control), Some(frame));
    if let Some(table) =
        STANDARD.resolve(unsafe { name.as_slice(128) }.unwrap_or_default(), version)
    {
        unsafe { output.write(table) };
        return abi::OK;
    }
    let table: *const c_void = match unsafe { name.as_slice(128) }.unwrap_or_default() {
        abi::CONFIG_PATHS_EXTENSION => ptr::from_ref(&CONFIG_PATHS).cast(),
        abi::FRAME_PACING_EXTENSION => ptr::from_ref(&PACING).cast(),
        b"shinki.emu.gamepad" => ptr::from_ref(&GAMEPAD).cast(),
        abi::INPUT_POINTER_CANCEL_EXTENSION => ptr::from_ref(&POINTER).cast(),
        abi::SESSION_MENU_EXTENSION => ptr::from_ref(&MENU).cast(),
        abi::AUDIO_OUTPUT_EXTENSION => ptr::from_ref(&abi::AUDIO_OUTPUT_MARKER).cast(),
        _ => ptr::null(),
    };
    if !table.is_null() {
        unsafe { output.write(table) };
        return abi::OK;
    }
    if version == abi::SESSION_PAUSE_VERSION
        && unsafe { name.as_slice(128) } == Ok(abi::SESSION_PAUSE_EXTENSION)
    {
        unsafe { output.write(ptr::from_ref(&PAUSE).cast()) };
        return abi::OK;
    }
    abi::UNSUPPORTED
}

#[test]
fn negotiated_marker_headers_and_rejection() {
    assert!(unsafe { API.table::<abi::VfsV1>(abi::VFS_EXTENSION, abi::VfsV1::HEADER) }
        .unwrap().unwrap().valid());
    let mut ptr = ptr::null();
    unsafe {
        assert_eq!(
            extension(
                abi::Bytes::new(abi::INPUT_POINTER_CANCEL_EXTENSION),
                1,
                &mut ptr
            ),
            abi::OK
        );
        assert!((*ptr.cast::<abi::Header>()).accepts::<abi::Header>());
        assert_eq!(
            extension(abi::Bytes::new(abi::CONFIG_PATHS_EXTENSION), 1, &mut ptr),
            abi::OK
        );
        let header = (*ptr.cast::<abi::ConfigPathsV1>()).header;
        assert_eq!(header.size, abi::ConfigPathsV1::HEADER.size);
        assert_eq!(header.version, abi::ConfigPathsV1::HEADER.version);
        assert!(abi::validate_config(&CONFIG_FIELDS.0, &[]).is_ok());
        assert_eq!(
            extension(abi::Bytes::from_static(b"shinki.emu.unknown"), 1, &mut ptr),
            abi::UNSUPPORTED
        );
        assert!(ptr.is_null());
        assert_eq!(
            extension(abi::Bytes::new(abi::SESSION_PAUSE_EXTENSION), 2, &mut ptr),
            abi::INCOMPATIBLE
        );
        assert!(ptr.is_null());
    }
}

fn logical_point(raster: abi::Extent, x: f64, y: f64) -> (i32, i32) {
    use roukaku_media_core::Extent2D;
    let point = [x as f32, y as f32];
    let Ok(canvas) = shinki_emu_sdk::StageCanvas::new(
        Extent2D::new(480, 270),
        Extent2D::new(raster.width, raster.height),
    ) else {
        return (-1, -1);
    };
    if canvas.contains_raster_point(point)
        && let Ok([x, y]) = canvas.raster_to_logical_point(point)
    {
        (x.floor() as i32, y.floor() as i32)
    } else {
        (-1, -1)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn hosted_pointer_uses_the_displayed_raster() {
    let uhd = abi::Extent {
        width: 3840,
        height: 2160,
    };
    assert_eq!(logical_point(uhd, 1920., 1080.), (240, 135));
    assert_eq!(logical_point(uhd, -0.5, 80.), (-1, -1));
    let square = abi::Extent {
        width: 960,
        height: 960,
    };
    assert_eq!(logical_point(square, 100., 40.), (-1, -1));
    assert_eq!(logical_point(square, 480., 480.), (240, 135));
    let d = descriptor();
    unsafe { d.validate() }.unwrap();
    for name in [
        abi::GPU_SCENE_SERVICE,
        abi::CAP_RENDER_EXTENT,
        abi::ASSET_UPSCALE_SERVICE,
    ] {
        assert!(unsafe { d.supports(name, 1) }.unwrap());
    }
    d.render.validate_request(true, uhd).unwrap();
}

#[cfg(test)]
pub(crate) fn test_browser(root: &Path) -> shinki_emu_sdk::vfs::Browser {
    // SAFETY: these static core callbacks are resident for the full test.
    let table = unsafe { API.table::<abi::VfsV1>(abi::VFS_EXTENSION, abi::VfsV1::HEADER) }
        .unwrap().unwrap();
    unsafe { shinki_emu_sdk::vfs::Browser::open(table, root) }.unwrap()
}

fn mount_tree(tree: abi::FileTreeV1) -> io::Result<Box<dyn shinki_emu_sdk::vfs::ReadOnlyVfs>> {
    // SAFETY: the VFS host retains the tree until the session closes.
    crate::vfs::mount_tree(unsafe { shinki_emu_sdk::vfs::FileTreeVfs::new(tree)? })
}

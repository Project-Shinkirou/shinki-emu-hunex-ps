use crate::{
    allpac::AllpacArchive,
    game::Game,
    images::Images,
    invalid,
    layers::{Change, Stage},
    profile::{self, animation::Track, calendar::Calendar, story_menu::StoryMenu, title::Title},
    render::Renderer,
    scene::{Bgm, Choices, Event, Machine, ReadPosition, TextEnd, Wait},
    script::{Branch, Calls, Pc, Script, Variables},
    sound::Sound,
};
use shinki_emu_formats::psp::{Button, Pad};
use shinki_emu_sdk::host_audio::HostAudioSink;
use std::{
    io,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

mod saves;

#[derive(PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
enum Screen {
    #[default]
    Logo,
    Splash,
    Demo,
    Standby(u32),
    Title,
    Running,
    Text,
    Selecting(Option<usize>),
    Animation {
        duration: usize,
    },
    Timer(u32),
    SkippableTimer(u32),
    Voice,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct View {
    screen: Screen,
    selected: usize,
    choices: Choices,
    rows: Vec<Vec<u8>>,
    stage: Stage,
    speaker: Vec<u8>,
    text: Vec<u8>,
    page_finished: bool,
    save_title: Vec<u8>,
    #[serde(skip)]
    checkpoint: bool,
    #[serde(skip)]
    previous: Option<Box<[u8; 0x600]>>,
    #[serde(skip)]
    previous_stage: Option<Box<[u8; 0x280]>>,
    #[serde(skip)]
    speaker_id: u8,
    #[serde(skip)]
    pending_actor: u8,
    #[serde(skip)]
    record_index: u16,
    #[serde(skip)]
    record_serial: u16,
    #[serde(skip)]
    line_voice: Option<u32>,
    #[serde(skip, default = "no_effects")]
    effects: [i16; 3],
    position: Option<ReadPosition>,
    #[serde(skip)]
    read: Vec<u8>,
    cell: usize,
    voice: Option<u32>,
    window: i16,
    colors: Vec<(usize, [u8; 3])>,
    frame_size: Option<(i16, i16)>,
    special_image: bool,
    shake: Option<(u8, i16, u32)>,
    fade: Option<(i16, u32, u32)>,
    snow: Option<(bool, u32)>,
}
fn no_effects() -> [i16; 3] {
    [-1; 3]
}
pub struct Player<'a> {
    calendar: Option<Calendar>,
    movie: Option<crate::movie::Movie>,
    sink: Option<Arc<HostAudioSink>>,
    movie_input: u32,
    game: &'a Game,
    images: Images<'a>,
    scripts: Vec<Script<'a>>,
    archive: AllpacArchive,
    title: Title,
    splash: Option<(usize, u16, Vec<u8>)>,
    menu: StoryMenu,
    saves: saves::Store,
    notice: Option<&'static [u8]>,
    renderer: Renderer,
    sound: Option<Sound>,
    machine: Machine,
    ordinary: [i16; 1200],
    special: [i16; 256],
    history: [u8; 120],
    gallery: [u8; 330],
    view: View,
    pub dirty: bool,
}

fn initial() -> Machine {
    Machine {
        pc: Pc {
            script: 0,
            offset: 0,
        },
        calls: Calls::default(),
        background: -1,
        bgm: Bgm {
            track: -1,
            volume: 255,
        },
    }
}
impl<'a> Player<'a> {
    pub fn new(
        game: &'a Game,
        audio: Option<Arc<HostAudioSink>>,
        cancel: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let mut archive = game.archive.try_clone()?;
        let title = Title::new(&game.catalog, &mut archive)?;
        let logo = crate::movie::Movie::start(
            &game.root,
            crate::movie::Clip::mvpl_resolved(3, true)?,
            audio.clone(),
        )?;
        let menu = StoryMenu::new(&game.catalog, &mut archive)?;
        let renderer = Renderer::new(&game.root)?;
        let sound = if let Some(sink) = audio.clone() {
            let mut s = Sound::new(&game.root, sink)?;
            s.set_cancel(cancel);
            if let Some(exe) = std::env::var_os("SHINKI_EMU_FFMPEG") {
                s.set_ffmpeg(&PathBuf::from(exe));
            }
            Some(s)
        } else {
            None
        };
        let mut player = Self {
            game,
            calendar: None,
            movie: Some(logo),
            splash: None,
            movie_input: 0,
            sink: audio,
            archive,
            title,
            menu,
            saves: saves::Store::new(game),
            renderer,
            sound,
            images: Images::new(&game.catalog)?,
            scripts: game.scripts()?,
            machine: initial(),
            gallery: [0; 330],
            ordinary: [0; 1200],
            special: [0; 256],
            history: [0; 120],
            view: View {
                effects: no_effects(),
                read: vec![0; profile::READ_GROUPS],
                ..View::default()
            },
            dirty: true,
            notice: None,
        };
        player.restore_system_on_start();
        Ok(player)
    }
    fn menu_active(&self) -> bool {
        self.notice.is_some() || self.menu.controller.screen() != crate::menu::Screen::Story
    }
    pub fn can_advance(&self) -> bool {
        !self.menu_active() && matches!(self.view.screen, Screen::Text | Screen::Animation { .. })
    }
    pub fn advance(&mut self) -> io::Result<()> {
        match self.view.screen {
            Screen::Standby(_) => {
                self.view.screen = Screen::Title;
                self.dirty = true;
            }
            Screen::Title if self.view.selected == 0 => {
                self.machine = initial();
                self.ordinary.fill(0);
                let read = std::mem::take(&mut self.view.read);
                self.view = View {
                    screen: Screen::Running,
                    effects: no_effects(),
                    read,
                    ..View::default()
                };
            }
            Screen::Title => {
                match self.view.selected {
                    1 => {
                        let (page, row) = self.saves.cursor;
                        self.menu.page = page;
                        self.menu.controller = crate::menu::Controller::continue_game(row).unwrap();
                        self.refresh_slots();
                    }
                    2 => self.notice = Some(b"Settings unavailable"),
                    3 => {
                        self.menu.controller = crate::menu::Controller::confirm_title_load();
                    }
                    4 => self.notice = Some(b"Reading the local game folder"),
                    _ => return Err(invalid("invalid title selection")),
                }
                self.dirty = true;
            }
            Screen::Text => {
                self.remember_stage()?;
                // SELD overlays the preceding dialogue until the next page.
                self.view.page_finished = true;
                self.view.screen = Screen::Running;
            }
            Screen::Selecting(Some(row)) => {
                self.view
                    .choices
                    .confirm(row, &mut self.ordinary, &mut self.history)?;
                self.view.rows.clear();
                self.view.screen = Screen::Running;
            }
            Screen::Animation { duration } => {
                self.remember_stage()?;
                self.view.cell = duration;
                self.dirty = true;
                self.view.screen = Screen::Running;
            }
            _ => {}
        }
        Ok(())
    }
    pub fn tap(&mut self, button: u32, x: i32, y: i32) -> io::Result<()> {
        if self.menu_active() || button == shinki_emu_abi::BUTTON_SECONDARY || self.movie.is_some()
        {
            let mut pad = Pad::default();
            let action = match button {
                shinki_emu_abi::BUTTON_SECONDARY if self.menu_active() => Button::Cross,
                shinki_emu_abi::BUTTON_SECONDARY => Button::Triangle,
                shinki_emu_abi::BUTTON_PRIMARY => Button::Circle,
                _ => return Ok(()),
            };
            pad.update(action as u32, [0; 2]);
            return self.press(&pad);
        }
        if button != shinki_emu_abi::BUTTON_PRIMARY {
            return Ok(());
        }
        match self.view.screen {
            Screen::Splash => {
                if let Some((_, time, _)) = &mut self.splash {
                    *time = 0;
                }
                return Ok(());
            }
            Screen::Title => {
                if x < 300 || !(20..185).contains(&y) {
                    return Ok(());
                }
                self.view.selected = ((y - 20) / 33) as usize;
                self.dirty = true;
            }
            Screen::Selecting(_) => {
                let count = self.view.rows.len();
                let (top, step) = crate::render::choice_layout(count);
                if !(16..464).contains(&x) || !(top..top + step * count as i32).contains(&y) {
                    return Ok(());
                }
                self.view.screen = Screen::Selecting(Some(((y - top) / step) as usize));
            }
            _ => {}
        }
        self.advance()
    }
    pub fn press(&mut self, pad: &Pad) -> io::Result<()> {
        if self.movie.is_some() {
            self.movie_input |= pad.pressed;
            return Ok(());
        }
        let pressed = |b: Button| pad.pressed & b as u32 != 0;
        if self.notice.is_some() {
            if pressed(Button::Circle) || pressed(Button::Cross) {
                self.notice = None;
                self.dirty = true;
            }
            return Ok(());
        }
        if matches!(self.view.screen, Screen::Standby(_)) {
            if pressed(Button::Start) {
                self.advance()?;
            }
            return Ok(());
        }
        if self.view.screen == Screen::Splash {
            if (pressed(Button::Circle) || pressed(Button::Start) || pressed(Button::Cross))
                && let Some((_, time, _)) = &mut self.splash
            {
                *time = 0;
            }
            return Ok(());
        }
        if self.view.screen == Screen::Title
            && pressed(Button::Cross)
            && matches!(
                self.menu.controller.screen(),
                crate::menu::Screen::Slots { .. }
            )
        {
            self.menu.controller = crate::menu::Controller::story();
            self.dirty = true;
            return Ok(());
        }
        if self.menu_active()
            || (pressed(Button::Triangle)
                && (self.can_advance() || matches!(self.view.screen, Screen::Selecting(_))))
        {
            let previous = self.menu.controller.screen();
            let previous_page = self.menu.page;
            match self.menu.press(pad) {
                crate::menu::Outcome::Changed => {
                    if matches!(
                        self.menu.controller.screen(),
                        crate::menu::Screen::Slots { .. }
                    ) && (previous_page != self.menu.page
                        || !matches!(previous, crate::menu::Screen::Slots { .. }))
                    {
                        self.refresh_slots();
                    }
                    self.dirty = true;
                }
                crate::menu::Outcome::Submit(request) => self.submit(request),
                crate::menu::Outcome::Unknown | crate::menu::Outcome::Idle => {}
            }
            if self.menu.controller.screen() == crate::menu::Screen::TitleSystemLoad {
                self.menu.controller = crate::menu::Controller::story();
            }
            return Ok(());
        }
        if self
            .view
            .screen
            .release_delay(pressed(Button::Circle) || pressed(Button::R))
        {
            return Ok(());
        }
        if pressed(Button::Circle) || pressed(Button::Start) {
            return self.advance();
        }
        if pressed(Button::Up) || pressed(Button::Down) {
            let up = pressed(Button::Up);
            match &mut self.view.screen {
                Screen::Title => self.view.selected = next_row(Some(self.view.selected), 5, up),
                Screen::Selecting(row) => *row = Some(next_row(*row, self.view.rows.len(), up)),
                _ => return Ok(()),
            }
            self.dirty = true;
        }
        Ok(())
    }
    pub fn tick(&mut self, pad: &Pad) -> io::Result<()> {
        if let Some(movie) = &mut self.movie {
            let previous = movie.frame_number();
            if !movie.tick(std::mem::take(&mut self.movie_input))? {
                // A pacing deadline can delay a fresh picture past this tick.
                self.dirty = movie_needs_draw(previous, movie.frame_number(), self.dirty);
                return Ok(());
            }
            self.movie = None;
            self.dirty = false;
            match self.view.screen {
                Screen::Logo => {
                    let pixels = Title::splash(&self.game.catalog, &self.game.root, 4)?;
                    self.splash = Some((4, 140, pixels));
                    self.view.screen = Screen::Splash;
                    self.dirty = true;
                    return Ok(());
                }
                Screen::Demo => {
                    self.view.screen = Screen::Standby(0);
                    self.dirty = true;
                    return Ok(());
                }
                _ => {}
            }
        }
        if let Some(s) = &mut self.sound {
            s.tick()?;
        }
        if self.menu_active() {
            return Ok(());
        }
        if let Screen::Standby(tick) = &mut self.view.screen {
            *tick = tick.wrapping_add(1);
            self.dirty = true;
            return Ok(());
        }
        if let Some((index, time, _)) = &mut self.splash {
            *time = time.saturating_sub(1);
            if *time == 0 {
                if *index == 4 {
                    self.splash = Some((
                        5,
                        140,
                        Title::splash(&self.game.catalog, &self.game.root, 5)?,
                    ));
                } else {
                    self.splash = None;
                    self.movie = Some(crate::movie::Movie::start(
                        &self.game.root,
                        crate::movie::Clip::mvpl_resolved(0, true)?,
                        self.sink.clone(),
                    )?);
                    self.view.screen = Screen::Demo;
                }
                self.dirty = true;
            }
            return Ok(());
        }
        if let Some(calendar) = &mut self.calendar {
            self.dirty = true;
            if !calendar.tick(pad.held & (Button::R as u32 | Button::Circle as u32) != 0) {
                return Ok(());
            }
            self.calendar = None;
        }
        let fast = pad.held & Button::R as u32 != 0;
        self.dirty |= self.view.stage.tick();
        if self.view.stage.busy() {
            return Ok(());
        }
        if let Some((_, _, remaining)) = &mut self.view.shake {
            *remaining = remaining.saturating_sub(1);
            self.dirty = true;
            if *remaining == 0 {
                self.view.shake = None;
            }
        }
        if let Some((_, _, remaining)) = &mut self.view.fade {
            *remaining = remaining.saturating_sub(1);
            self.dirty = true;
            if *remaining == 0 {
                self.view.fade = None;
            }
        }
        self.view.screen.release_delay(fast);
        match &mut self.view.screen {
            Screen::Timer(left) | Screen::SkippableTimer(left) => {
                *left = left.saturating_sub(1);
                if *left == 0 {
                    self.view.screen = Screen::Running;
                }
            }
            Screen::Voice if !self.sound.as_ref().is_some_and(Sound::voicing) => {
                self.view.screen = Screen::Running
            }
            Screen::Animation { duration } => {
                self.view.cell += 1;
                self.dirty = true;
                if self.view.cell >= *duration || fast {
                    self.advance()?;
                }
            }
            Screen::Text if fast => self.advance()?,
            _ => {}
        }
        if self.view.screen != Screen::Running {
            return Ok(());
        }
        let ctx = Branch {
            scripts: &self.scripts,
            ids: self.game.scene_ids,
            blocked: false,
            condition: 0,
        };
        let bytes = self
            .game
            .scenes
            .get(self.machine.pc.script as usize)
            .ok_or_else(|| invalid("invalid scene index"))?;
        let mut vars = Variables {
            ordinary: &mut self.ordinary,
            special: &mut self.special,
        };
        let view = &mut self.view;
        let sound = &mut self.sound;
        let catalog = &self.game.catalog;
        let images = &self.images;
        let mut heard = 0i16;
        self.machine
            .run_slice(&ctx, bytes, &mut vars, &self.game.backgrounds, |event| {
                if view.page_finished
                    && matches!(
                        &event,
                        Event::Speaker { .. }
                            | Event::Message { .. }
                            | Event::Append { .. }
                            | Event::MessageColor(_)
                    )
                {
                    view.clear_page();
                }
                match event {
                    Event::Append { text, end } => {
                        view.text.extend_from_slice(text);
                        if end != TextEnd::Continue {
                            view.next_record();
                            view.screen = Screen::Text;
                        }
                    }
                    // MCOL changes subsequent MSAD glyphs, not the whole line.
                    Event::MessageColor(rgb) => view.colors.push((view.text.len(), rgb)),
                    Event::FrameSize(x, y) => view.frame_size = Some((x, y)),
                    Event::Snow { enabled, ticks } => view.snow = Some((enabled, ticks)),
                    Event::SpecialImage(value) => view.special_image = value,
                    Event::Shake {
                        direction,
                        amplitude,
                        ticks,
                    } => {
                        view.shake = Some((direction, amplitude, ticks));
                    }
                    Event::Fade { mode, ticks } => {
                        view.fade = Some((mode, ticks, ticks));
                        view.screen = Screen::Timer(ticks);
                    }
                    Event::UnlockImage(name) => {
                        let id = images.background_id(name)? as usize;
                        self.gallery[id / 8] |= 1 << (id % 8);
                    }
                    Event::BackgroundWait => view.screen = Screen::Running,
                    Event::StopEffect { channel, fade } => {
                        view.effects[channel as usize % 3] = -1;
                        if let Some(s) = sound {
                            s.stop_effect(channel as usize, fade);
                        }
                    }
                    Event::ReturnToMenu => {
                        if let Some(s) = sound {
                            s.stop(0);
                            s.stop_voice();
                        }
                        view.screen = Screen::Title;
                        view.selected = 0;
                    }
                    Event::Position(pos) | Event::Label { position: pos, .. } => view.mark(pos)?,
                    Event::Message {
                        position,
                        text,
                        end,
                    } => {
                        if !fast
                            && let Some(id) = view.voice
                            && let Some(s) = sound
                        {
                            s.voice(catalog, id)?;
                        }
                        view.speaker_id = std::mem::take(&mut view.pending_actor);
                        view.line_voice = view.voice;
                        view.voice = None;
                        view.mark(position)?;
                        view.text.extend_from_slice(text);
                        if end != TextEnd::Continue {
                            view.next_record();
                            view.screen = Screen::Text;
                        }
                    }
                    Event::Layer(Change::Wait { slot }) => {
                        let layer = &view.stage.layers[slot];
                        if layer.animation != 0
                            && let Some(member) = layer.member
                        {
                            let track = Track::for_name(&catalog.names[member])
                                .ok_or_else(|| invalid("unknown STAW animation descriptor"))?;
                            view.cell = 0;
                            view.screen = Screen::Animation {
                                duration: track.duration() * usize::from(layer.animation),
                            };
                            view.next_record();
                        }
                    }
                    Event::Layer(change) => {
                        view.stage.apply(change, |key| images.character(key))?
                    }
                    Event::Speaker { name, .. } => {
                        view.speaker.clear();
                        view.speaker.extend_from_slice(name);
                    }
                    Event::Voice {
                        immediate,
                        id,
                        speaker,
                    } => {
                        let actor = profile::voice_actor(speaker);
                        if (1..=11).contains(&actor) {
                            heard |= 1 << (actor - 1);
                        }
                        if immediate {
                            view.speaker_id = actor;
                            view.line_voice = id;
                            if let Some(id) = id
                                && !fast
                                && let Some(s) = sound
                            {
                                s.voice(catalog, id)?;
                            }
                        } else {
                            view.pending_actor = actor;
                            view.voice = id;
                        }
                    }
                    Event::Effect {
                        channel,
                        name,
                        looping,
                    } => {
                        let i = channel as usize % 3;
                        view.effects[i] = -1;
                        if let Some(s) = sound {
                            if name.is_empty() {
                                s.stop_effect(i, 0);
                            } else if !fast || looping {
                                let id = s.effect_id(name)?;
                                s.effect(catalog, i, id, looping)?;
                                if looping {
                                    view.effects[i] = id;
                                }
                            }
                        }
                    }
                    Event::Music { track, fade } => {
                        if let Some(s) = sound {
                            s.music(catalog, track, fade)?;
                        }
                        if let Some(flag) = self.gallery.get_mut(250 + track as usize) {
                            *flag = 1;
                        }
                    }
                    Event::Stop => {
                        if let Some(s) = sound {
                            s.stop(0);
                        }
                    }
                    Event::MusicFade(fade) => {
                        if let Some(s) = sound {
                            s.stop(fade);
                        }
                    }
                    Event::RegisterChoice { value, text } => {
                        view.choices.register(value)?;
                        view.rows.push(text.to_vec());
                    }
                    Event::ShowChoices {
                        destination,
                        history,
                    } => {
                        if view.rows.is_empty() {
                            return Err(invalid("empty choice list"));
                        }
                        view.choices.show(destination, history)?;
                        // 0x6E398: the first directional input establishes focus.
                        view.screen = Screen::Selecting(None);
                    }
                    Event::Wait(wait) => {
                        view.screen = match wait {
                            Wait::Voice(_) => Screen::Voice,
                            Wait::Timed { ticks, parameter } if parameter <= 0 => {
                                Screen::SkippableTimer(ticks as u32)
                            }
                            Wait::Timed { ticks, .. } => Screen::Timer(ticks as u32),
                            _ => Screen::Text,
                        }
                    }
                    Event::CloseWindow => {
                        view.clear_page();
                        view.window = 0;
                    }
                    Event::WindowMode(mode) => view.window = mode,
                    Event::SaveTitle(text) => {
                        view.save_title.clear();
                        view.save_title.extend_from_slice(text);
                    }
                    Event::AutoSave { .. } => {
                        view.next_record();
                        view.checkpoint = true;
                    }
                    Event::FadeBarrier { .. } => view.screen = Screen::Timer(1),
                    Event::Background(_) => view.stage.reset_scroll(),
                    Event::Fallthrough(_) => {}
                    Event::VisualEvent(fields) => {
                        self.calendar = Some(Calendar::new(catalog, &mut self.archive, fields)?);
                    }
                    Event::Motion(_) | Event::Movie { .. } => {
                        use crate::movie::{Clip, Movie};
                        let clip = match event {
                            Event::Motion(index) => Clip::stmv(index)?,
                            Event::Movie { index, skippable } => {
                                Clip::mvpl_resolved(index, skippable)?
                            }
                            _ => unreachable!(),
                        };
                        if !clip.bypass(pad.held & Button::R as u32 != 0) {
                            self.movie =
                                Some(Movie::start(&self.game.root, clip, self.sink.clone())?);
                        }
                        if matches!(event, Event::Movie { .. })
                            && let Some(s) = sound
                        {
                            s.stop(0);
                        }
                    }
                }
                Ok(())
            })?;
        self.special[73] |= heard;
        if self.machine.background >= 0 {
            let id = self.machine.background as usize;
            self.gallery[id / 8] |= 1 << (id % 8);
        }
        if view.checkpoint {
            view.checkpoint = false;
            self.autosave();
        }
        self.dirty |= self.calendar.is_some()
            || self.view.screen != Screen::Running
            || self.view.stage.busy();
        Ok(())
    }
    pub fn draw(&mut self, gpu: Option<&mut crate::render::gpu::Gpu>) -> io::Result<Vec<u8>> {
        let gpu = gpu.filter(|_| {
            !self.menu_active() && self.view.shake.is_none() && self.view.fade.is_none()
        });
        let v = &self.view;
        let mut pixels =
            if let Some(frame) = self.movie.as_ref().and_then(crate::movie::Movie::frame) {
                frame[480 * 4..271 * 480 * 4].to_vec()
            } else if let Some((_, _, image)) = &self.splash {
                image.clone()
            } else if matches!(v.screen, Screen::Logo | Screen::Demo) {
                [0, 0, 0, 255].repeat(480 * 270)
            } else if let Screen::Standby(tick) = v.screen {
                self.title.standby(tick, gpu)?
            } else if let Some(calendar) = &self.calendar {
                calendar.draw(gpu)?
            } else if v.screen == Screen::Title {
                self.title.draw(v.selected, gpu)?
            } else {
                self.renderer.set_animation_tick(v.cell);
                self.renderer.draw(
                    &self.game.catalog,
                    &mut self.archive,
                    self.machine.background,
                    &v.stage,
                    &v.speaker,
                    &v.text,
                    &v.colors,
                    &v.rows,
                    match v.screen {
                        Screen::Selecting(row) => row,
                        _ => None,
                    },
                    gpu,
                )?
            };
        if let Some((direction, amplitude, left)) = v.shake {
            let step = i32::from(amplitude) * if left % 2 == 0 { 1 } else { -1 };
            let (x, y) = match direction {
                b'H' => (step, 0),
                b'V' => (0, step),
                _ => (step, if left % 4 < 2 { step } else { -step }),
            };
            let mut shifted = vec![0; pixels.len()];
            let src = roukaku_legacy_media::composite::Raster::new(&pixels, 480, 270)
                .ok_or_else(|| invalid("invalid shake source"))?;
            src.modulated_region(&mut shifted, 480, (x, y), [0, 0, 480, 270], [255; 4]);
            pixels = shifted;
        }
        if let Some((_, total, left)) = v.fade {
            for pixel in pixels.chunks_exact_mut(4) {
                for c in &mut pixel[..3] {
                    *c = (u32::from(*c) * left / total) as u8;
                }
            }
        }
        if self.menu_active() {
            self.menu.draw(&mut pixels, self.renderer.font())?;
        }
        if let Some(text) = self.notice {
            self.menu.notice(&mut pixels, self.renderer.font(), text)?;
        }
        self.dirty = false;
        Ok(pixels)
    }
}
impl View {
    fn next_record(&mut self) {
        self.record_index = (self.record_index + 1) % 800;
        self.record_serial = (self.record_serial + 1) & 0x7fff;
    }

    fn clear_page(&mut self) {
        self.text.clear();
        self.colors.clear();
        self.speaker.clear();
        self.page_finished = false;
        self.line_voice = None;
        self.speaker_id = 0;
    }

    fn mark(&mut self, pos: ReadPosition) -> io::Result<()> {
        if pos.group as usize >= self.read.len() {
            return Err(invalid("read group outside history"));
        }
        if let Some(prev) = self.position.replace(pos) {
            let row = &mut self.read[prev.group as usize];
            *row = (*row).max(prev.line);
        }
        Ok(())
    }
}

impl Screen {
    // 0x6d384: positive field 2 prevents a held R or a confirm edge from
    // clearing the timer. Neither input may confirm the next line as well.
    fn release_delay(&mut self, requested: bool) -> bool {
        if requested && matches!(self, Self::SkippableTimer(_)) {
            *self = Self::Running;
            true
        } else {
            false
        }
    }
}

#[test]
fn skip_respects_timer_gate_and_choice_boundary() {
    let mut delay = Screen::SkippableTimer(1200);
    assert!(!delay.release_delay(false));
    assert!(delay.release_delay(true));
    assert!(!delay.release_delay(true));
    assert!(delay == Screen::Running);
    let mut required = Screen::Timer(5);
    assert!(!required.release_delay(true));
    assert!(required == Screen::Timer(5));
    let mut choice = Screen::Selecting(None);
    assert!(!choice.release_delay(true));
    assert!(choice == Screen::Selecting(None));
}

fn next_row(current: Option<usize>, count: usize, up: bool) -> usize {
    match (current, up) {
        (None, true) | (Some(0), true) => count - 1,
        (None, false) => 0,
        (Some(i), true) => i - 1,
        (Some(i), false) => (i + 1) % count,
    }
}

#[test]
fn first_direction_focuses_an_edge_before_wrapping() {
    for n in [2, 4] {
        assert_eq!(next_row(None, n, false), 0);
        assert_eq!(next_row(None, n, true), n - 1);
        assert_eq!(next_row(Some(0), n, true), n - 1);
        assert_eq!(next_row(Some(n - 1), n, false), 0);
    }
}

fn movie_needs_draw(previous: Option<u64>, current: Option<u64>, pending: bool) -> bool {
    current.is_some() && (pending || previous != current)
}

#[test]
fn movie_only_republishes_after_decode_or_while_pending() {
    assert!(!movie_needs_draw(None, None, true));
    assert!(movie_needs_draw(None, Some(1), false));
    assert!(!movie_needs_draw(Some(1), Some(1), false));
    assert!(movie_needs_draw(Some(1), Some(1), true));
    assert!(movie_needs_draw(Some(1), Some(3), false));
}

//! Native HuneX PS saves. Never open PSP SAVEDATA or use paths from a slot.
use super::*;
use crate::menu::Request;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use shinki_emu_sdk::storage;
use std::{
    fs,
    io::Read,
    time::{SystemTime, UNIX_EPOCH},
};

const MAGIC: &[u8; 8] = b"HXPS\x01\0\0\0";
const LIMIT: usize = 512 * 1024;
const AUTO: usize = 72;
const SYSTEM: usize = 80;

pub(super) struct Store {
    root: PathBuf,
    scripts: u32,
    lengths: Vec<u32>,
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

impl Store {
    pub(super) fn new(game: &Game) -> Self {
        let mut hash = crc32fast::Hasher::new();
        let lengths = game
            .scenes
            .iter()
            .map(|s| {
                let len = s.len() as u32;
                hash.update(&len.to_le_bytes());
                hash.update(s);
                len
            })
            .collect();
        Self {
            root: game.game_dir.clone(),
            scripts: hash.finalize(),
            lengths,
        }
    }

    fn path(&self, slot: usize, create: bool) -> io::Result<PathBuf> {
        let mut dir = self.root.clone();
        for part in [".shinki", "hunex-ps", "ULJM05889"] {
            dir.push(part);
            if create
                && let Err(e) = fs::create_dir(&dir)
                && e.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(e);
            }
            let info = dir.symlink_metadata()?;
            if !info.is_dir() || linked(&info) {
                return Err(invalid("unsafe save directory"));
            }
        }
        match slot {
            SYSTEM => dir.push("system.hxs"),
            0..SYSTEM => dir.push(format!("slot-{:02}.hxs", slot + 1)),
            _ => return Err(invalid("invalid slot")),
        }
        Ok(dir)
    }

    fn read<T: DeserializeOwned>(&self, slot: usize) -> io::Result<T> {
        let path = self.path(slot, false)?;
        let info = path.symlink_metadata()?;
        if linked(&info) || !info.is_file() || !(20..=LIMIT as u64).contains(&info.len()) {
            return Err(invalid("invalid save file"));
        }
        let mut data = Vec::with_capacity(info.len() as usize);
        fs::File::open(path)?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut data)?;
        if data.len() != info.len() as usize
            || &data[..8] != MAGIC
            || data[8..12] != self.scripts.to_le_bytes()
            || data[12..16] != (slot as u32).to_le_bytes()
            || data[16..20] != crc32fast::hash(&data[20..]).to_le_bytes()
        {
            return Err(invalid("wrong version, script set, slot or checksum"));
        }
        Ok(serde_json::from_slice(&data[20..])?)
    }

    fn write(&self, slot: usize, value: &impl Serialize, replace: bool) -> io::Result<()> {
        let mut data = Vec::from(*MAGIC);
        data.extend(self.scripts.to_le_bytes());
        data.extend((slot as u32).to_le_bytes());
        data.extend([0; 4]);
        serde_json::to_writer(&mut data, value)?;
        if data.len() > LIMIT {
            return Err(invalid("save exceeds size limit"));
        }
        let crc = crc32fast::hash(&data[20..]);
        data[16..20].copy_from_slice(&crc.to_le_bytes());
        let path = self.path(slot, true)?;
        if replace {
            let meta = path.symlink_metadata()?;
            if linked(&meta) || !meta.is_file() {
                return Err(invalid("unsafe save target"));
            }
            storage::replace_file(&path, &data, None)
        } else {
            storage::stage_bytes(path.parent().unwrap(), &data, None)?
                .persist_noclobber(path)
                .map_err(|e| e.error)?;
            Ok(())
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Progress {
    special: Vec<i16>,
    history: Vec<u8>,
    gallery: Vec<u8>,
    read: Vec<u8>,
}
impl Progress {
    fn check(&self) -> io::Result<()> {
        if (
            self.special.len(),
            self.history.len(),
            self.gallery.len(),
            self.read.len(),
        ) != (101, 256, 114, 0xfb4)
        {
            return Err(invalid("invalid progress banks"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Slot<V> {
    saved_ms: u64,
    machine: Vec<u8>,
    ordinary: Vec<i16>,
    progress: Progress,
    view: V,
    music_seconds: f64,
}

impl Slot<View> {
    fn label(&self, pc: Pc, font: &[roukaku_legacy_media::gim::Surface]) -> Vec<u8> {
        let mut label = format!(
            "Scene {:04}  /  {:06}  ",
            IDS[pc.script as usize], pc.offset
        )
        .into_bytes();
        let mut text = if self.view.save_title.is_empty() {
            self.view.text.as_slice()
        } else {
            self.view.save_title.as_slice()
        };
        while let Ok(Some(glyph)) = crate::font::glyph(text) {
            if label.len() + glyph.bytes > 59
                || text[0] == b'^'
                || glyph.row(font, crate::font::Glyph::HEIGHT - 1).is_err()
            {
                break;
            }
            label.extend_from_slice(&text[..glyph.bytes]);
            text = &text[glyph.bytes..];
        }
        label
    }

    fn validate(&self, game: &Game, store: &Store) -> io::Result<Machine> {
        self.progress.check()?;
        let view = &self.view;
        let n = view.rows.len();
        let valid_screen = match view.screen {
            Screen::Text => n == 0,
            Screen::Animation { duration } => {
                n == 0 && view.cell < duration && duration <= 1_000_000
            }
            Screen::Selecting(row) => n > 0 && row.is_none_or(|i| i < n),
            _ => false,
        };
        if !valid_screen
            || !view.choices.valid_snapshot(n)
            || self.ordinary.len() != 1200
            || self.machine.len() != 0x5a6
            || view
                .position
                .is_some_and(|p| usize::from(p.group) >= self.progress.read.len())
            || view.stage.layers.iter().any(|l| {
                l.member.is_some_and(|m| m >= game.catalog.all.len())
                    || l.parent.is_some_and(|i| i >= 32)
            })
            || view.cell > 1_000_000
            || view
                .fade
                .is_some_and(|(_, total, left)| total == 0 || left > total || total > 1_000_000)
            || view.text.len() > 8192
            || view.speaker.len() > 400
            || view.rows.iter().any(|r| r.len() >= 100)
        {
            return Err(invalid("invalid story state"));
        }
        let machine = Machine::restore(&self.machine, &store.lengths)?;
        for pc in std::iter::once(&machine.pc).chain(machine.calls.frames()) {
            let scene = &game.scenes[pc.script as usize];
            if pc.offset != 0 && scene[pc.offset as usize - 1] != b';' {
                return Err(invalid("save PC inside instruction"));
            }
            crate::script::scan(scene, pc.offset)?;
        }
        Ok(machine)
    }
}

impl Player<'_> {
    fn progress(&self) -> Progress {
        Progress {
            special: self.special.to_vec(),
            history: self.history.to_vec(),
            gallery: self.gallery.to_vec(),
            read: self.view.read.clone(),
        }
    }
    fn apply_progress(&mut self, progress: Progress) {
        self.special.copy_from_slice(&progress.special);
        self.history.copy_from_slice(&progress.history);
        self.gallery.copy_from_slice(&progress.gallery);
        self.view.read = progress.read;
    }
    fn load_system(&mut self) -> io::Result<()> {
        let progress: Progress = self.saves.read(SYSTEM)?;
        progress.check()?;
        self.apply_progress(progress);
        Ok(())
    }
    pub(super) fn restore_system_on_start(&mut self) {
        if let Err(err) = self.load_system()
            && err.kind() != io::ErrorKind::NotFound
        {
            self.notice = Some(b"Could not read system data");
        }
    }
    fn save_slot(&self, slot: usize, replace: bool) -> io::Result<()> {
        let mut machine = vec![0; 0x5a6];
        self.machine.patch(&mut machine, &self.saves.lengths)?;
        let data = Slot {
            saved_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis() as u64,
            machine,
            ordinary: self.ordinary.to_vec(),
            progress: self.progress(),
            view: &self.view,
            music_seconds: self.sound.as_ref().map_or(0.0, Sound::music_position),
        };
        self.saves.write(slot, &data, replace)
    }
    pub(super) fn refresh_slots(&mut self) {
        self.menu.entries = std::array::from_fn(|row| {
            let slot = self.menu.page * 8 + row;
            match self.saves.read::<Slot<View>>(slot) {
                Ok(data) => match data.validate(self.game, &self.saves) {
                    Ok(m) => Some(data.label(m.pc, self.renderer.font())),
                    Err(_) => Some(b"Invalid save".to_vec()),
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => Some(b"Unreadable save".to_vec()),
            }
        });
    }
    fn load_slot(&mut self, row: usize) -> io::Result<()> {
        let data: Slot<View> = self.saves.read(self.menu.page * 8 + row)?;
        let machine = data.validate(self.game, &self.saves)?;
        let view = data.view;
        // Resolve the presentation before replacing the VM or stopping the live audio.
        self.renderer.set_animation_tick(view.cell);
        self.renderer.draw(
            &self.game.catalog,
            &mut self.archive,
            machine.background,
            &view.stage,
            &view.speaker,
            &view.text,
            &view.colors,
            &view.rows,
            match view.screen {
                Screen::Selecting(row) => row,
                _ => None,
            },
        )?;
        if let Some(sound) = &mut self.sound {
            sound.resume_music(&self.game.catalog, machine.bgm.track, data.music_seconds)?;
        }
        self.menu
            .controller
            .restore(row, &mut self.view, |_| Ok::<_, io::Error>(view))?;
        self.machine = machine;
        self.ordinary.copy_from_slice(&data.ordinary);
        self.apply_progress(data.progress);
        self.calendar = None;
        Ok(())
    }
    pub(super) fn autosave(&mut self) {
        let mut oldest = None;
        for i in AUTO..SYSTEM {
            match self.saves.read::<Slot<View>>(i) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    oldest = Some((0, i, false));
                    break;
                }
                Ok(s)
                    if s.validate(self.game, &self.saves).is_ok()
                        && oldest.is_none_or(|(t, _, _)| s.saved_ms < t) =>
                {
                    oldest = Some((s.saved_ms, i, true))
                }
                _ => {}
            }
        }
        if !oldest.is_some_and(|(_, slot, replace)| self.save_slot(slot, replace).is_ok()) {
            self.notice = Some(b"Auto save failed");
        }
    }
    pub(super) fn submit(&mut self, request: Request) {
        let result = match request {
            Request::Save(row) => {
                self.save_slot(self.menu.page * 8 + row, self.menu.entries[row].is_some())
            }
            Request::Load(row) => self.load_slot(row),
            Request::SaveSystem => self.saves.path(SYSTEM, true).and_then(|path| {
                self.saves
                    .write(SYSTEM, &self.progress(), path.try_exists()?)
            }),
            Request::LoadSystem => self.load_system(),
        };
        match result {
            Ok(()) if matches!(request, Request::Load(_)) => {}
            Ok(()) => {
                self.menu.controller.complete(request);
                if matches!(request, Request::Save(_)) {
                    self.refresh_slots();
                } else {
                    self.notice = Some(b"System data OK");
                }
            }
            Err(_) => {
                self.menu.controller.abort(request);
                self.notice = Some(match request {
                    Request::Load(_) | Request::LoadSystem => b"Load failed. State unchanged.",
                    _ => b"Save failed. No write made.",
                });
            }
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    fn store(dir: &Path) -> Store {
        Store {
            root: dir.to_owned(),
            scripts: 123,
            lengths: vec![],
        }
    }
    #[test]
    fn slots_survive_reopen_and_require_overwrite_consent() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let s = store(temp.path());
        s.write(0, &42, false)?;
        s.write(1, &7, false)?;
        assert!(s.write(0, &91, false).is_err());
        let reopened = store(temp.path());
        assert_eq!(reopened.read::<u32>(0)?, 42);
        reopened.write(0, &91, true)?;
        assert_eq!(s.read::<u32>(0)?, 91);
        assert_eq!(s.read::<u32>(1)?, 7);
        Ok(())
    }
    #[test]
    fn damaged_or_incompatible_records_are_not_loaded() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let mut s = store(temp.path());
        s.write(0, &42, false)?;
        s.scripts += 1;
        assert!(s.read::<u32>(0).is_err());
        s.scripts -= 1;
        let path = s.path(0, false)?;
        let bytes = fs::read(&path)?;
        fs::write(s.path(1, false)?, &bytes)?;
        assert!(s.read::<u32>(1).is_err());
        for i in [4, 20] {
            let mut bad = bytes.clone();
            bad[i] ^= 1;
            fs::write(&path, bad)?;
            assert!(s.read::<u32>(0).is_err());
        }
        for len in [0, 8, 19, bytes.len() - 1] {
            fs::write(&path, &bytes[..len])?;
            assert!(s.read::<u32>(0).is_err());
        }
        Ok(())
    }
    #[test]
    fn write_error_leaves_existing_data_intact() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let s = store(temp.path());
        s.write(0, &42, false)?;
        assert!(s.write(0, &"x".repeat(LIMIT), true).is_err());
        assert_eq!(s.read::<u32>(0)?, 42);
        Ok(())
    }
}

//! Native HuneX PS saves. Never open PSP SAVEDATA or use paths from a slot.
use super::*;
use crate::menu::Request;
use serde::{Deserialize, de::DeserializeOwned};
use shinki_emu_sdk::storage;
use std::{fs, io::Read};
mod layout;
use layout::Image;

const MAGIC: &[u8; 8] = b"HXPS\x01\0\0\0";
const LIMIT: usize = 512 * 1024;
const QUICK: usize = 64;
const AUTO: usize = 72;
const SYSTEM: usize = 80;
const IMAGE: usize = SYSTEM + 1;

pub(super) struct Store {
    root: PathBuf,
    game_id: String,
    legacy: Option<String>,
    scripts: u32,
    lengths: Vec<u32>,
    pub(super) cursor: (usize, usize),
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

// Old builds wrote all slots to one disc-code directory, even for flattened
// games. Only read a unique matching namespace. Never migrate or rewrite it.
fn legacy_namespace(root: &std::path::Path, scripts: u32) -> Option<String> {
    let mut dir = root.to_owned();
    for part in [".shinki", "hunex-ps"] {
        dir.push(part);
        let info = dir.symlink_metadata().ok()?;
        if linked(&info) || !info.is_dir() {
            return None;
        }
    }
    let mut found = None;
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !crate::save_meta::disc_code(&id) {
            continue;
        }
        let meta = entry.path().symlink_metadata().ok()?;
        if linked(&meta) || !meta.is_dir() {
            continue;
        }
        for slot in 0..=SYSTEM {
            let name = if slot == SYSTEM {
                String::from("system.hxs")
            } else {
                format!("slot-{:02}.hxs", slot + 1)
            };
            let path = entry.path().join(name);
            if !path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && !linked(&m))
            {
                continue;
            }
            let mut header = [0; 16];
            if fs::File::open(path)
                .and_then(|mut f| f.read_exact(&mut header))
                .is_ok()
                && &header[..8] == MAGIC
                && header[8..12] == scripts.to_le_bytes()
                && header[12..] == (slot as u32).to_le_bytes()
            {
                if found.is_some() {
                    return None;
                }
                found = Some(id);
                break;
            }
        }
    }
    found
}

impl Store {
    pub(super) fn new(game: &Game) -> Self {
        let lengths = game.scenes.iter().map(|s| s.len() as u32).collect();
        Self {
            root: game.game_dir.clone(),
            game_id: game.game_id.clone(),
            legacy: if game.game_id.starts_with("HXPS-") {
                legacy_namespace(&game.game_dir, game.script_crc)
            } else {
                None
            },
            cursor: (0, 0),
            scripts: game.script_crc,
            lengths,
        }
    }

    fn path(&self, slot: usize, create: bool) -> io::Result<PathBuf> {
        self.path_for(&self.game_id, slot, create)
    }

    fn path_for(&self, id: &str, slot: usize, create: bool) -> io::Result<PathBuf> {
        let mut dir = self.root.clone();
        for part in [".shinki", "hunex-ps", id] {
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
            IMAGE => dir.push(format!("memory-{:08X}.bin", self.scripts)),
            SYSTEM => dir.push("system.hxs"),
            0..SYSTEM => dir.push(format!("slot-{:02}.hxs", slot + 1)),
            _ => return Err(invalid("invalid slot")),
        }
        Ok(dir)
    }

    fn read<T: DeserializeOwned>(&self, slot: usize) -> io::Result<T> {
        let current = self
            .path(slot, false)
            .and_then(|p| Ok((p.symlink_metadata()?, p)));
        let (info, path) = match (current, self.legacy.as_deref()) {
            (Err(err), Some(id)) if err.kind() == io::ErrorKind::NotFound => {
                let path = self.path_for(id, slot, false)?;
                (path.symlink_metadata()?, path)
            }
            (result, _) => result?,
        };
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

    fn image(&self) -> io::Result<Option<Image>> {
        let result = self
            .path(IMAGE, false)
            .and_then(|path| Ok((path.symlink_metadata()?, path)));
        let (meta, path) = match result {
            Ok(pair) => pair,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if linked(&meta) || !meta.is_file() || meta.len() != layout::SIZE as u64 {
            return Err(invalid("invalid game memory file"));
        }
        let mut bytes = Vec::with_capacity(layout::SIZE);
        fs::File::open(path)?
            .take(layout::SIZE as u64 + 1)
            .read_to_end(&mut bytes)?;
        Image::parse(bytes).map(Some)
    }

    fn commit(&self, image: &Image, replace: bool) -> io::Result<()> {
        let path = self.path(IMAGE, true)?;
        let bytes = image.bytes();
        if replace {
            let info = path.symlink_metadata()?;
            if linked(&info) || !info.is_file() || info.len() != layout::SIZE as u64 {
                return Err(invalid("unsafe memory file"));
            }
            storage::replace_file(&path, bytes, None)
        } else {
            storage::stage_bytes(path.parent().unwrap(), bytes, None)?
                .persist_noclobber(path)
                .map_err(|e| e.error)?;
            Ok(())
        }
    }

    #[cfg(test)]
    fn write(&self, slot: usize, value: &impl serde::Serialize, replace: bool) -> io::Result<()> {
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
        if replace && path.try_exists()? {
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

#[derive(Deserialize)]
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
        ) != (101, 256, profile::GALLERY_BYTES, profile::READ_GROUPS)
        {
            return Err(invalid("invalid progress banks"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct LegacySlot {
    saved_ms: u64,
    machine: Vec<u8>,
    ordinary: Vec<i16>,
    progress: Progress,
    view: View,
}

impl View {
    fn label(&self, pc: Pc, ids: &[i16], font: &[roukaku_legacy_media::gim::Surface]) -> Vec<u8> {
        let mut label = format!(
            "Scene {:04}  /  {:06}  ",
            ids[pc.script as usize], pc.offset
        )
        .into_bytes();
        let mut text = if self.save_title.is_empty() {
            self.text.as_slice()
        } else {
            self.save_title.as_slice()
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
}

impl LegacySlot {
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
    pub(super) fn remember_stage(&mut self) -> io::Result<()> {
        layout::remember_stage(self)
    }
    fn apply_progress(&mut self, mut progress: Progress) {
        // 0x513E0: persistent G flags are ORed, never rolled back by an older slot.
        for (dst, src) in progress.special.iter_mut().zip(&self.special).take(90) {
            *dst |= *src;
        }
        progress.special.resize(self.special.len(), 0);
        progress.gallery.resize(self.gallery.len(), 0);
        progress.history.resize(self.history.len(), 0);
        for (dst, &old) in progress.read.iter_mut().zip(&self.view.read) {
            *dst = (*dst).max(old);
        }
        for (dst, &old) in progress.history.iter_mut().zip(&self.history) {
            *dst |= old;
        }
        for (dst, &old) in progress.gallery.iter_mut().zip(&self.gallery) {
            *dst |= old;
        }
        self.special.copy_from_slice(&progress.special);
        self.history.copy_from_slice(&progress.history);
        self.gallery.copy_from_slice(&progress.gallery);
        self.view.read = progress.read;
    }
    fn load_system(&mut self) -> io::Result<()> {
        if let Some(image) = self.saves.image()? {
            self.saves.cursor = image.cursor()?;
            self.apply_progress(image.progress());
            return Ok(());
        }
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
    fn save_memory(&mut self, slot: usize, replace: bool) -> io::Result<()> {
        let existing = self.saves.image()?;
        let existed = existing.is_some();
        let mut image = existing.unwrap_or_else(Image::new);
        if !existed {
            // A one-way import never writes back to the original .hxs files.
            for i in 0..SYSTEM {
                match self.saves.read::<LegacySlot>(i) {
                    Ok(old) => image.import(i, self, &old)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) if i == slot && replace => {}
                    Err(e) => return Err(e),
                }
            }
        }
        image.set_progress(self);
        if slot != SYSTEM {
            image.save(slot, self, replace)?;
        }
        let cursor = image.cursor()?;
        let prior = if slot == AUTO {
            Some(image.prior(slot)?)
        } else {
            None
        };
        self.saves.commit(&image, existed)?;
        self.saves.cursor = cursor;
        if let Some(previous) = prior {
            self.view.previous = Some(previous);
        }
        Ok(())
    }
    pub(super) fn refresh_slots(&mut self) {
        let image = self.saves.image();
        self.menu.entries = std::array::from_fn(|row| {
            let slot = self.menu.page * 8 + row;
            let label = || -> io::Result<Option<Vec<u8>>> {
                let font = self.renderer.font();
                if let Some(img) = image.as_ref().map_err(|_| invalid("unreadable memory"))? {
                    let Some(bytes) = img.slot(slot)? else {
                        return Ok(None);
                    };
                    let (machine, _, view) = layout::decode(bytes, self)?;
                    return Ok(Some(view.label(machine.pc, self.game.scene_ids, font)));
                }
                let old: LegacySlot = self.saves.read(slot)?;
                let machine = old.validate(self.game, &self.saves)?;
                Ok(Some(old.view.label(machine.pc, self.game.scene_ids, font)))
            };
            match label() {
                Ok(value) => value,
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => Some(b"Unreadable save".to_vec()),
            }
        });
    }
    fn load_slot(&mut self, row: usize) -> io::Result<()> {
        let slot = self.menu.page * 8 + row;
        let (machine, ordinary, view, progress) = if let Some(image) = self.saves.image()? {
            let bytes = image.slot(slot)?.ok_or_else(|| invalid("empty slot"))?;
            let (m, vars, view) = layout::decode(bytes, self)?;
            (m, vars, view, image.progress())
        } else {
            let data: LegacySlot = self.saves.read(slot)?;
            let m = data.validate(self.game, &self.saves)?;
            (m, data.ordinary, data.view, data.progress)
        };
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
            None,
        )?;
        if let Some(sound) = &mut self.sound {
            sound.resume_audio(&self.game.catalog, machine.bgm, view.effects)?;
        }
        let mut view = view;
        std::mem::swap(&mut view.read, &mut self.view.read);
        self.menu
            .controller
            .restore(row, &mut self.view, |_| Ok::<_, io::Error>(view))?;
        self.machine = machine;
        self.ordinary.copy_from_slice(&ordinary);
        self.apply_progress(progress);
        self.calendar = None;
        Ok(())
    }
    pub(super) fn autosave(&mut self) {
        if self.save_memory(AUTO, true).is_err() {
            self.notice = Some(b"Auto save failed");
        }
    }
    pub(super) fn submit(&mut self, request: Request) {
        let result = match request {
            Request::Save(row) => {
                self.save_memory(self.menu.page * 8 + row, self.menu.entries[row].is_some())
            }
            Request::Load(row) => self.load_slot(row),
            Request::SaveSystem => self.save_memory(SYSTEM, true),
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
            game_id: "TEST12345".into(),
            legacy: None,
            scripts: 123,
            lengths: vec![],
            cursor: (0, 0),
        }
    }
    #[test]
    fn raw_image_reopens_without_header_and_rejects_partial_replacement() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let store = store(temp.path());
        let image = Image::new();
        store.commit(&image, false)?;
        let path = store.path(IMAGE, false)?;
        let bytes = fs::read(&path)?;
        assert_eq!(bytes.len(), 0x46c00);
        assert_eq!(store.image()?.unwrap().bytes(), bytes);
        assert!(store.commit(&image, false).is_err());
        fs::write(&path, &bytes[..1024])?;
        assert!(store.image().is_err());
        assert!(store.commit(&image, true).is_err());
        assert_eq!(fs::read(path)?, &bytes[..1024]);
        Ok(())
    }

    #[test]
    fn legacy_slots_are_read_only_and_ambiguous_profiles_are_not_selected() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let old = store(temp.path());
        old.write(1, &17, false)?;
        assert_eq!(legacy_namespace(temp.path(), 99), None);
        let mut new = store(temp.path());
        new.game_id = "HXPS-0000007B".into();
        new.legacy = legacy_namespace(temp.path(), 123);
        assert_eq!(new.read::<u32>(1)?, 17);
        new.write(1, &23, true)?;
        assert_eq!(new.read::<u32>(1)?, 23);
        assert_eq!(old.read::<u32>(1)?, 17);
        let mut other = store(temp.path());
        other.game_id = "TEST12346".into();
        other.write(0, &7, false)?;
        assert_eq!(legacy_namespace(temp.path(), 123), None);
        Ok(())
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

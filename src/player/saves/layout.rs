//! Game-side RAM, before PSP Savedata. Offsets are little-endian and relative
//! to the buffer returned by 0x1B970, not to a memory-stick DATA.BIN.
use super::*;
use crate::layers::Layer;
use crate::script::scan;
use chrono::{Datelike, Timelike};

// 0x1B83C / 0x3B310 allocate and clear this entire region. 0x3BA64 and
// 0x3BAF4 use larger strides than the actual 0x513E0 / 0x5169C copies.
pub(super) const SIZE: usize = 0x46c00;
const VERSION: u16 = 1001;
const SYSTEM_LEN: usize = 0x14e0;
const BASE: usize = 0x1600;
const STRIDE: usize = 0xdc0;
const SLOT: usize = 0xd54;
const HISTORY: usize = 0x704;
const PREVIOUS: usize = 8 + HISTORY;
const TIMESTAMP: usize = PREVIOUS + 0x600;
const STAGE: usize = 0x280;
const _: () = assert!(BASE + SYSTEM * STRIDE <= SIZE && TIMESTAMP == 0xd0c);

fn word(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}
fn long(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn put(b: &mut [u8], off: usize, value: i16) {
    b[off..off + 2].copy_from_slice(&value.to_le_bytes());
}
fn put32(b: &mut [u8], off: usize, value: u32) {
    b[off..off + 4].copy_from_slice(&value.to_le_bytes());
}
fn string(b: &[u8]) -> Vec<u8> {
    b.split(|&x| x == 0).next().unwrap_or_default().to_vec()
}
fn store_text(dst: &mut [u8], src: &[u8]) -> io::Result<()> {
    if src.len() > dst.len() || src.contains(&0) {
        return Err(invalid("text does not fit original save field"));
    }
    dst.fill(0);
    dst[..src.len()].copy_from_slice(src);
    Ok(())
}

pub(super) struct Image(Vec<u8>);
impl Image {
    pub(super) fn new() -> Self {
        let mut data = vec![0; SIZE];
        put(&mut data, 0, VERSION as i16);
        put(&mut data, 2, 1);
        // Initial options at 0x20CEF0. The original copies 308 bytes at +4.
        let defaults = [
            255, 0, 100, 127, 1, 255, 255, 255, 127, 0, 80, 255, 127, 60, 0, 127, 127, 0, 1, 1, 0,
            1, 127, 1, 1, 1, 1, 0, -1, 16383, 3,
        ];
        for (i, v) in defaults.into_iter().enumerate() {
            put(&mut data, 4 + 2 * i, v);
        }
        for (i, v) in [
            (36, 1),
            (37, 8),
            (38, 1),
            (84, 15488),
            (85, -458),
            (87, 1),
            (89, 1),
            (92, 7),
        ] {
            put(&mut data, 4 + 2 * i, v);
        }
        for i in 53..83 {
            put(&mut data, 4 + 2 * i, 100);
        }
        for slot in 0..SYSTEM {
            put(&mut data, BASE + slot * STRIDE, VERSION as i16);
        }
        Self(data)
    }
    pub(super) fn parse(bytes: Vec<u8>) -> io::Result<Self> {
        if bytes.len() != SIZE || word(&bytes, 0) != VERSION || word(&bytes, 2) != 1 {
            return Err(invalid("invalid HuneX memory image"));
        }
        Ok(Self(bytes))
    }
    pub(super) fn bytes(&self) -> &[u8] {
        &self.0
    }
    pub(super) fn cursor(&self) -> io::Result<(usize, usize)> {
        let page = word(&self.0, 0x1436) as usize;
        let row = word(&self.0, 0x1438) as usize;
        if page >= 10 || row >= 8 {
            return Err(invalid("invalid save cursor"));
        }
        Ok((page, row))
    }
    pub(super) fn progress(&self) -> Progress {
        let b = &self.0[..SYSTEM_LEN];
        Progress {
            special: (0..256).map(|i| word(b, 0x138 + i * 2) as i16).collect(),
            gallery: b[0x338..0x482].to_vec(),
            read: b[0x482..0x1436].to_vec(),
            history: b[0x143e..0x14b6].to_vec(),
        }
    }
    pub(super) fn set_progress(&mut self, player: &Player) {
        let b = &mut self.0[..SYSTEM_LEN];
        for (i, &value) in player.special.iter().enumerate() {
            put(b, 0x138 + i * 2, value);
        }
        b[0x338..0x482].copy_from_slice(&player.gallery);
        b[0x482..0x1436].copy_from_slice(&player.view.read);
        b[0x143e..0x14b6].copy_from_slice(&player.history);
    }
    fn range(slot: usize) -> io::Result<std::ops::Range<usize>> {
        if slot >= SYSTEM {
            return Err(invalid("slot outside memory image"));
        }
        let at = BASE + slot * STRIDE;
        Ok(at..at + SLOT)
    }
    pub(super) fn slot(&self, slot: usize) -> io::Result<Option<&[u8]>> {
        let b = &self.0[Self::range(slot)?];
        match (word(b, 0), word(b, 2)) {
            (0 | VERSION, 0) => Ok(None),
            (VERSION, 1) if long(b, 4) <= 1 => Ok(Some(b)),
            _ => Err(invalid("invalid slot header")),
        }
    }
    // 0x543C8 / 0x544E4 shift seven payloads backwards, newest first.
    fn shift(&mut self, start: usize) -> io::Result<()> {
        for i in start..start + 8 {
            self.slot(i)?;
        }
        for i in (start..start + 7).rev() {
            let src = Self::range(i)?;
            let dst = src.start + STRIDE;
            self.0.copy_within(src, dst);
        }
        Ok(())
    }
    pub(super) fn import(
        &mut self,
        slot: usize,
        player: &Player,
        legacy: &LegacySlot,
    ) -> io::Result<()> {
        let machine = legacy.validate(player.game, &player.saves)?;
        let date = chrono::DateTime::from_timestamp_millis(
            legacy
                .saved_ms
                .try_into()
                .map_err(|_| invalid("invalid legacy time"))?,
        )
        .ok_or_else(|| invalid("invalid legacy time"))?
        .with_timezone(&chrono::Local);
        let mut buf = [0; SLOT];
        put(&mut buf, 0, VERSION as i16);
        put(&mut buf, 2, 1);
        encode_history(
            &mut buf[8..PREVIOUS],
            player,
            &machine,
            &legacy.view,
            &legacy.ordinary,
        )?;
        put(&mut buf, 8 + 0x5a6, word(&self.0, 8) as i16);
        stamp(&mut buf, date);
        self.0[Self::range(slot)?].copy_from_slice(&buf);
        Ok(())
    }
    pub(super) fn save(&mut self, slot: usize, player: &Player, replace: bool) -> io::Result<()> {
        if slot == AUTO || slot == QUICK {
            self.shift(slot)?;
        } else if self.slot(slot)?.is_some() && !replace {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let level = word(&self.0, 8);
        let dst = &mut self.0[Self::range(slot)?];
        put(dst, 0, VERSION as i16);
        put(dst, 2, 1);
        put32(dst, 4, u32::from(player.view.previous.is_some()));
        if let Some(prev) = &player.view.previous {
            dst[PREVIOUS..TIMESTAMP].copy_from_slice(prev.as_ref());
        }
        encode_history(
            &mut dst[8..PREVIOUS],
            player,
            &player.machine,
            &player.view,
            &player.ordinary,
        )?;
        put(dst, 8 + 0x5a6, level as i16);
        if matches!(player.view.screen, Screen::Selecting(_)) && slot != AUTO {
            // SELD reuses the preceding ATSV, not a second copy of it.
            let here = Self::range(slot)?.start;
            let anchor = Self::range(AUTO)?.start;
            if self.0[anchor + 8..anchor + 30] == self.0[here + 8..here + 30]
                && word(&self.0, anchor + 2) == 1
            {
                self.0.copy_within(anchor + 4..anchor + 8, here + 4);
                self.0
                    .copy_within(anchor + PREVIOUS..anchor + TIMESTAMP, here + PREVIOUS);
            }
        }
        let dst = &mut self.0[Self::range(slot)?];
        stamp(dst, chrono::Local::now());
        if slot < QUICK {
            put(&mut self.0, 0x1436, (slot / 8) as i16);
            put(&mut self.0, 0x1438, (slot % 8) as i16);
        }
        Ok(())
    }
    pub(super) fn prior(&self, slot: usize) -> io::Result<Box<[u8; 0x600]>> {
        let b = self.slot(slot)?.ok_or_else(|| invalid("missing history"))?;
        Ok(Box::new(b[8..8 + 0x600].try_into().unwrap()))
    }
}

fn stamp(dst: &mut [u8], now: chrono::DateTime<chrono::Local>) {
    put(dst, TIMESTAMP, (now.year() % 100) as i16);
    dst[TIMESTAMP + 2..TIMESTAMP + 7].copy_from_slice(&[
        now.month() as u8,
        now.day() as u8,
        now.hour() as u8,
        now.minute() as u8,
        now.second() as u8,
    ]);
}

// 0x62584 saves two 640-byte structure-of-arrays display banks. The
// second bank is the state before the last edit group (0x64480).
fn encode_stage(
    dst: &mut [u8],
    images: &Images,
    background: i16,
    scroll: [i16; 2],
    layers: &[Layer; 32],
) -> io::Result<()> {
    put(dst, 0, background);
    put(dst, 0x228, scroll[0]);
    put(dst, 0x22a, scroll[1]);
    for (at, v) in [
        (0x224, -1),
        (0x226, -1),
        (0x22c, 1000),
        (0x22e, 320),
        (0x230, 224),
    ] {
        put(dst, at, v);
    }
    let mut active = 0u32;
    let mut grouped = 0u32;
    for (i, layer) in layers.iter().enumerate() {
        let id = match layer.member {
            Some(m) => {
                active |= 1 << i;
                images.save_id(m)?
            }
            None => -1,
        };
        if layer.grouped {
            grouped |= 1 << i;
        }
        put(dst, 4 + 2 * i, id);
        put(dst, 0x44 + 2 * i, -1);
        put(dst, 0x84 + 2 * i, layer.x);
        put(dst, 0xc4 + 2 * i, layer.y);
        put(dst, 0x104 + 2 * i, i16::from(layer.alpha));
        dst[0x204 + i] = layer.parent.map_or(255, |p| p as u8);
        dst[0x235 + i] = layer.animation;
    }
    put32(dst, 0x278, grouped);
    put32(dst, 0x27c, active);
    Ok(())
}
fn decode_stage(src: &[u8], images: &Images) -> io::Result<Stage> {
    let mut stage = Stage::default();
    stage.scroll = [word(src, 0x228) as i16, word(src, 0x22a) as i16];
    let active = long(src, 0x27c);
    for (i, layer) in stage.layers.iter_mut().enumerate() {
        let id = word(src, 4 + 2 * i) as i16;
        if active & (1 << i) != 0 && id != -1 {
            layer.member = Some(images.save_member(id)?);
        }
        layer.positioned = active & (1 << i) != 0;
        layer.grouped = long(src, 0x278) & (1 << i) != 0;
        layer.x = word(src, 0x84 + 2 * i) as i16;
        layer.y = word(src, 0xc4 + 2 * i) as i16;
        layer.alpha =
            u8::try_from(word(src, 0x104 + 2 * i)).map_err(|_| invalid("invalid layer alpha"))?;
        layer.parent = match src[0x204 + i] {
            255 => None,
            n @ 0..=31 => Some(n as usize),
            _ => return Err(invalid("invalid parent layer")),
        };
        layer.animation = src[0x235 + i];
    }
    Ok(stage)
}

fn preceding(scene: &[u8], end: usize) -> io::Result<usize> {
    let Some((b';', body)) = scene.get(..end).and_then(|s| s.split_last()) else {
        return Err(invalid("not a script boundary"));
    };
    let start = body.iter().rposition(|&b| b == b';').map_or(0, |i| i + 1);
    body[start..]
        .iter()
        .position(|&b| b == b'_')
        .map(|i| start + i)
        .ok_or_else(|| invalid("missing instruction"))
}
fn encode_history(
    b: &mut [u8],
    player: &Player,
    m: &Machine,
    v: &View,
    ordinary: &[i16],
) -> io::Result<()> {
    m.patch_slot(b, &player.saves.lengths, ordinary)?;
    let scene = &player.game.scenes[m.pc.script as usize];
    let mut cmd = preceding(scene, m.pc.offset as usize)?;
    if matches!(v.screen, Screen::Selecting(_)) {
        for _ in 0..=v.rows.len() {
            cmd = preceding(scene, cmd)?;
        }
        if !scene[cmd..].starts_with(b"_ATSV") {
            return Err(invalid("missing choice checkpoint"));
        }
    }
    let record = scan(scene, cmd as u32)?.ok_or_else(|| invalid("invalid checkpoint"))?;
    let kind = match record.media()? {
        Some(Event::AutoSave { parameter: Some(1) }) => 7,
        Some(Event::AutoSave { .. }) => 6,
        Some(Event::Layer(Change::Wait { .. })) => 1,
        _ => 0,
    };
    // The first pointer is one byte before '_'; the second follows ';'.
    put32(
        b,
        8,
        cmd.checked_sub(1)
            .ok_or_else(|| invalid("missing record prefix"))? as u32,
    );
    put32(b, 0, u32::from(v.record_index));
    put32(b, 4, u32::from(v.record_serial));
    put32(b, 12, record.next);
    let pos = v.position.unwrap_or(ReadPosition { group: 0, line: 0 });
    put(b, 0x12, pos.group as i16);
    put(b, 0x14, i16::from(pos.line));
    b[0x16] = v.speaker_id;
    b[0x17] = v.pending_actor;
    put(b, 0x1c, kind);
    for i in 0..3 {
        put(b, 0x20 + 2 * i, v.effects[i]);
    }
    put(b, 0x28, -1);
    let (first, rest) = b[0x2c..0x52c].split_at_mut(STAGE);
    encode_stage(
        first,
        &player.images,
        m.background,
        v.stage.scroll,
        &v.stage.layers,
    )?;
    if let Some(old) = &v.previous_stage {
        rest.copy_from_slice(old.as_ref());
    } else {
        rest.copy_from_slice(first);
    }
    put32(
        b,
        0x598,
        if kind == 0 {
            v.line_voice.unwrap_or(u32::MAX)
        } else {
            u32::MAX
        },
    );
    put(
        b,
        0x59c,
        if kind == 0 {
            i16::from(v.speaker_id)
        } else {
            -1
        },
    );
    store_text(&mut b[0x5a8..0x5cc], &v.save_title)?;
    store_text(&mut b[0x5cc..0x5e0], &v.speaker)?;
    store_text(&mut b[0x5e0..0x6e2], &v.text)?;
    b[0x6e2..0x6e4].fill(0);
    Ok(())
}

pub(super) fn remember_stage(player: &mut Player) -> io::Result<()> {
    let dst = player
        .view
        .previous_stage
        .get_or_insert_with(|| Box::new([0; STAGE]));
    encode_stage(
        dst.as_mut(),
        &player.images,
        player.machine.background,
        player.view.stage.scroll,
        &player.view.stage.layers,
    )
}

pub(super) fn decode(slot: &[u8], player: &Player) -> io::Result<(Machine, Vec<i16>, View)> {
    let b = &slot[8..PREVIOUS];
    let mut ordinary = vec![0; 1200];
    let mut m = Machine::restore_slot(b, &player.saves.lengths, &mut ordinary)?;
    let scene = &player.game.scenes[m.pc.script as usize];
    let start = m.pc.offset as usize + 1;
    let next = long(b, 12);
    if preceding(scene, next as usize)? != start || next as usize >= scene.len() {
        return Err(invalid("inconsistent checkpoint PC"));
    }
    let command = scan(scene, start as u32)?.ok_or_else(|| invalid("missing saved command"))?;
    if command.next != next {
        return Err(invalid("bad continuation"));
    }
    m.pc.offset = next;
    for pc in m.calls.frames() {
        let bytes = &player.game.scenes[pc.script as usize];
        if pc.offset < 5 || &bytes[pc.offset as usize - 5..pc.offset as usize] != b"_FCAL" {
            return Err(invalid("invalid return frame"));
        }
    }
    let group = word(b, 0x12);
    if long(b, 0) >= 800
        || long(b, 4) > 32767
        || (m.background != -1 && m.background as usize >= profile::BACKGROUNDS)
    {
        return Err(invalid("invalid history header"));
    }
    if group as usize >= profile::READ_GROUPS
        || word(b, 0x14) > 255
        || m.bgm.volume > 255
        || (m.bgm.track != -1 && m.bgm.track as usize >= player.game.catalog.music.len())
    {
        return Err(invalid("invalid saved position or music"));
    }
    let voice = long(b, 0x598);
    let mut v = View {
        screen: Screen::Text,
        stage: decode_stage(&b[0x2c..0x2ac], &player.images)?,
        position: Some(ReadPosition {
            group,
            line: b[0x14],
        }),
        speaker_id: b[0x16],
        pending_actor: b[0x17],
        record_index: long(b, 0) as u16,
        record_serial: long(b, 4) as u16,
        line_voice: (voice != u32::MAX).then_some(voice),
        effects: std::array::from_fn(|i| word(b, 0x20 + 2 * i) as i16),
        previous_stage: Some(Box::new(b[0x2ac..0x52c].try_into().unwrap())),
        previous: (long(slot, 4) == 1)
            .then(|| Box::new(slot[PREVIOUS..TIMESTAMP].try_into().unwrap())),
        save_title: string(&b[0x5a8..0x5cc]),
        speaker: string(&b[0x5cc..0x5e0]),
        text: string(&b[0x5e0..0x6e2]),
        ..View::default()
    };
    match (word(b, 0x1c), command.media()?) {
        (0, Some(Event::Message { .. } | Event::Append { .. } | Event::Wait(_))) => {}
        (1, Some(Event::Layer(Change::Wait { slot }))) => {
            let l = &v.stage.layers[slot];
            let member = l.member.ok_or_else(|| invalid("missing saved animation"))?;
            let track = Track::for_name(&player.game.catalog.names[member])
                .ok_or_else(|| invalid("invalid saved animation"))?;
            if l.animation == 0 {
                return Err(invalid("inactive saved animation"));
            }
            v.screen = Screen::Animation {
                duration: track.duration() * usize::from(l.animation),
            };
        }
        (6 | 7, Some(Event::AutoSave { .. })) => {
            // Resume at the normal SELR/SELD or story commands after ATSV.
            v.screen = Screen::Running;
            v.page_finished = true;
        }
        _ => return Err(invalid("unknown saved stop")),
    }
    Ok((m, ordinary, v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_buffer_geometry_and_progress_offsets() {
        let mut image = Image::new();
        assert_eq!(image.bytes().len(), 289792);
        assert_eq!(&image.bytes()[..4], &[0xe9, 3, 1, 0]);
        assert_eq!(Image::range(0).unwrap(), 0x1600..0x2354);
        assert_eq!(Image::range(64).unwrap().start, 0x38600);
        assert_eq!(Image::range(72).unwrap().start, 0x3f400);
        assert_eq!(Image::range(79).unwrap().end, 0x46194);
        assert!(Image::range(80).is_err());
        put(&mut image.0, 0x336, -320);
        image.0[0x481] = 0x55;
        image.0[0x1435] = 0xab;
        image.0[0x14b5] = 0x12;
        let p = image.progress();
        assert_eq!(
            (p.special[255], p.gallery[329], p.read[4019], p.history[119]),
            (-320, 0x55, 0xab, 0x12)
        );
        assert!(Image::parse(image.0[..289791].to_vec()).is_err());
        image.0[0] = 0;
        assert!(Image::parse(image.0).is_err());
    }

    #[test]
    fn quick_and_auto_shift_only_their_own_eight_payloads() {
        for first in [64, 72] {
            let mut image = Image::new();
            for i in 0..80 {
                let off = 0x1600 + i * 0xdc0;
                put(&mut image.0, off + 2, 1);
                image.0[off + 0xd53] = i as u8;
                image.0[off + 0xd54] = i as u8;
            }
            image.shift(first).unwrap();
            for i in 0..80 {
                let expected = if i > first && i < first + 8 { i - 1 } else { i };
                assert_eq!(image.slot(i).unwrap().unwrap()[0xd53], expected as u8);
                assert_eq!(image.0[0x1600 + i * 0xdc0 + 0xd54], i as u8);
            }
        }
    }

    #[test]
    fn saved_command_boundary_is_not_the_continuation() {
        let scene = b"_WCOF();_ZM00102(abc);_MSTP();";
        let next = scene.len() - 8;
        let start = preceding(scene, next).unwrap();
        assert_eq!(start - 1, 7);
        assert_eq!(
            scan(scene, start as u32).unwrap().unwrap().next as usize,
            next
        );
        assert!(preceding(scene, next - 1).is_err());
    }
}

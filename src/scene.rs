use crate::{
    Catalog, Member, invalid,
    music::MusicTiming,
    script::{Branch, Calls, Command, Pc, Variables, number},
};
use knife_core::format::mzx;
use std::{
    fs::File,
    io::{self, Read},
};

pub fn read_scene(member: &Member, file: &mut File) -> io::Result<Vec<u8>> {
    if member.length > 16 << 20 {
        return Err(invalid("oversized scene"));
    }
    let mut data = vec![0; member.length as usize];
    member.reader(file)?.read_exact(&mut data)?;
    decode_scene(&data)
}
pub fn decode_scene(data: &[u8]) -> io::Result<Vec<u8>> {
    let len = mzx::decompressed_len(data)
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "unrecognized scene header"))?;
    if len == 0 || len > 16 << 20 {
        return Err(invalid("invalid MZX length"));
    }
    let bytes = mzx::decompress_inverted(data).map_err(|_| invalid("invalid MZX stream"))?;
    if bytes.len() != len {
        return Err(invalid("short MZX stream"));
    }
    Ok(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReadPosition {
    pub group: u16,
    pub line: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEnd {
    Advance,
    Continue,
    WaitText,
}

fn position_nibble(b: u8) -> io::Result<u16> {
    match b {
        b'0'..=b'9' => Ok(u16::from(b - b'0')),
        b'a'..=b'f' => Ok(u16::from(b - b'a' + 10)),
        _ => Err(invalid("invalid read position")),
    }
}

fn message_end(bytes: &[u8]) -> (&[u8], TextEnd) {
    for (i, pair) in bytes.windows(2).enumerate() {
        match pair {
            b"@n" => return (&bytes[..i], TextEnd::Continue),
            b"@e" => return (&bytes[..i], TextEnd::WaitText),
            _ => {}
        }
    }
    match bytes {
        [text @ .., b'.'] => (text, TextEnd::Continue),
        [text @ .., b'>'] => (text, TextEnd::WaitText),
        _ => (bytes, TextEnd::Advance),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    // A known PSP fallthrough, exposed for trace comparison rather than
    // treating unknown instructions as successful.
    Fallthrough([u8; 4]),
    Layer(crate::layers::Change<'a>),
    ReturnToMenu,
    StopEffect {
        channel: i16,
        fade: i16,
    },
    Append {
        text: &'a [u8],
        end: TextEnd,
    },
    MessageColor([u8; 3]),
    FrameSize(i16, i16),
    Fade {
        mode: i16,
        ticks: u32,
    },
    Shake {
        direction: u8,
        amplitude: i16,
        ticks: u32,
    },
    Snow {
        enabled: bool,
        ticks: u32,
    },
    SpecialImage(bool),
    UnlockImage(&'a [u8]),
    BackgroundWait,
    Speaker {
        index: i16,
        name: &'a [u8],
    },
    Effect {
        channel: i16,
        name: &'a [u8],
        looping: bool,
    },
    Voice {
        immediate: bool,
        speaker: &'a [u8],
        id: Option<u32>,
    },
    MusicFade(i16),
    WindowMode(i16),
    VisualEvent([i16; 4]),
    Motion(i16),
    Movie {
        index: i16,
        skippable: bool,
    },
    SaveTitle(&'a [u8]),
    AutoSave {
        parameter: Option<i16>,
    },
    CloseWindow,
    FadeBarrier {
        variable: usize,
    },
    Position(ReadPosition),
    Label {
        position: ReadPosition,
        name: &'a [u8],
    },
    Message {
        position: ReadPosition,
        text: &'a [u8],
        end: TextEnd,
    },
    Background(&'a [u8]),
    Music {
        track: i16,
        fade: i16,
    },
    Stop,
    Wait(Wait),
    RegisterChoice {
        value: i16,
        text: &'a [u8],
    },
    ShowChoices {
        destination: Option<(u8, u16)>,
        history: i16,
    },
}

/// Eight halfword values fit between the SELR value table and its count.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Choices {
    values: [i16; 8],
    count: usize,
    destination: Option<(u8, u16)>,
    history: Option<usize>,
    showing: bool,
}

impl Choices {
    pub(crate) fn valid_snapshot(&self, rows: usize) -> bool {
        self.count == rows
            && rows <= self.values.len()
            && self.showing == (rows != 0)
            && self.history.is_none_or(|i| i < 120)
            && matches!(self.destination, None | Some((b'F' | b'G', 0..=999)))
    }

    /// Apply only after presentation accepts the row or prompt.
    pub fn register(&mut self, value: i16) -> io::Result<()> {
        if self.showing || self.count == self.values.len() {
            return Err(invalid("choice registration outside list"));
        }
        self.values[self.count] = value;
        self.count += 1;
        Ok(())
    }

    pub fn show(&mut self, destination: Option<(u8, u16)>, history: i16) -> io::Result<()> {
        if self.showing {
            return Err(invalid("choice list already shown"));
        }
        if let Some(target) = destination {
            self.destination = Some(target);
        }
        self.history = usize::try_from(history).ok();
        self.showing = true;
        Ok(())
    }

    /// The result is the registered value, not the cursor index. Check all
    /// destinations before writing either the VM variable or the history bit.
    pub fn confirm(
        &mut self,
        row: usize,
        ordinary: &mut [i16],
        history: &mut [u8],
    ) -> io::Result<i16> {
        if !self.showing || row >= self.count {
            return Err(invalid("choice not available"));
        }
        let value = self.values[row];
        let target = match self.destination {
            Some((b'F', index)) => Some(
                ordinary
                    .get_mut(index as usize)
                    .ok_or_else(|| invalid("choice variable outside bank"))?,
            ),
            // 0x6eac8 and 0x6ead4 test F and Z, not G.
            Some((b'G', _)) | None => None,
            _ => return Err(invalid("unresolved choice bank")),
        };
        if let Some(index) = self.history {
            let bits = history
                .get_mut(index)
                .ok_or_else(|| invalid("choice history outside bank"))?;
            *bits |= 1u32.wrapping_shl(value as u32) as u8;
        }
        if let Some(slot) = target {
            *slot = value;
        }
        self.showing = false;
        self.count = 0;
        Ok(value)
    }
}

#[test]
fn choice_commit_uses_value_and_is_atomic() {
    let mut choices = Choices::default();
    let mut ordinary = [9; 4];
    let mut history = [0x80; 2];
    for value in [5, 2, 0, 7, 4, 6, 1, 3] {
        choices.register(value).unwrap();
    }
    assert!(choices.register(8).is_err());
    choices.show(Some((b'F', 3)), 1).unwrap();
    assert!(choices.confirm(8, &mut ordinary, &mut history).is_err());
    assert!(
        choices
            .confirm(1, &mut ordinary[..3], &mut history)
            .is_err()
    );
    assert!(
        choices
            .confirm(1, &mut ordinary, &mut history[..1])
            .is_err()
    );
    assert_eq!(ordinary, [9; 4]);
    assert_eq!(history, [0x80; 2]);
    assert_eq!(choices.confirm(1, &mut ordinary, &mut history).unwrap(), 2);
    assert_eq!(ordinary, [9, 9, 9, 2]);
    assert_eq!(history, [0x80, 0x84]);
    assert!(choices.confirm(0, &mut ordinary, &mut history).is_err());
    choices.register(5).unwrap();
    choices.show(None, -1).unwrap();
    choices.confirm(0, &mut ordinary, &mut history).unwrap();
    assert_eq!(ordinary[3], 5);
    choices.register(7).unwrap();
    choices.show(Some((b'G', 3)), 0).unwrap();
    choices.confirm(0, &mut ordinary, &mut history).unwrap();
    assert_eq!(ordinary[3], 5);
    assert_eq!(history, [0x80, 0x84]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Key,
    Next,
    Text,
    Voice(i16),
    Timed { ticks: i16, parameter: i16 },
}

impl Wait {
    /// Bits added to the existing wait word, given the live mask at +0x4a70.
    pub fn mask(self, active: u32) -> u32 {
        match self {
            Self::Key => active | 0x500,
            Self::Next => active | 0x400,
            Self::Text => active,
            Self::Voice(_) if active == 1 => 0,
            Self::Voice(_) => 0x40,
            Self::Timed { .. } => 0,
        }
    }
}
impl<'a> Command<'a> {
    pub fn media(&self) -> io::Result<Option<Event<'a>>> {
        match &self.tag {
            b"MSAD" => {
                let bytes = self
                    .operands
                    .strip_prefix(b"(")
                    .ok_or_else(|| invalid("missing MSAD text"))?;
                let (text, end) = message_end(bytes.split(|&b| b == b')').next().unwrap());
                return Ok(Some(Event::Append { text, end }));
            }
            b"SBWT" => return Ok(Some(Event::BackgroundWait)),
            b"EVCL" | b"STMV" | b"STWC" | b"MTLK" | b"VPLY" | b"VPL2" | b"MFAD" | b"SEPL"
            | b"SEPV" | b"SEFD" | b"MCOL" | b"FRMS" | b"FADE" | b"SHAK" | b"SNOW" | b"SPIA"
            | b"STCG" => {
                let args = self
                    .operands
                    .strip_prefix(b"(")
                    .ok_or_else(|| invalid("missing event parameters"))?;
                let mut fields = args
                    .split(|&b| b == b')')
                    .next()
                    .unwrap()
                    .split(|&b| b == b',');
                let first = fields.next().unwrap();
                let second = fields.next().unwrap_or_default();
                let third = fields.next().unwrap_or_default();
                let index = number(first);
                return Ok(Some(match &self.tag {
                    b"EVCL" => Event::VisualEvent([
                        index,
                        number(second),
                        number(third),
                        number(fields.next().ok_or_else(|| invalid("short EVCL"))?),
                    ]),
                    b"STMV" => Event::Motion(index),
                    b"STWC" => Event::WindowMode(index),
                    b"MTLK" => Event::Speaker {
                        index,
                        name: second,
                    },
                    b"SEFD" => Event::StopEffect {
                        channel: index,
                        fade: fields.next().map(number).unwrap_or(0).wrapping_mul(10),
                    },
                    b"MCOL" => Event::MessageColor([
                        index as u8,
                        number(second) as u8,
                        number(third) as u8,
                    ]),
                    b"FRMS" => Event::FrameSize(index, number(second)),
                    b"FADE" => Event::Fade {
                        mode: index,
                        ticks: (i32::from(number(second)) * 60 / 1000).max(1) as u32,
                    },
                    b"SHAK" => Event::Shake {
                        direction: *second
                            .first()
                            .ok_or_else(|| invalid("missing shake direction"))?,
                        amplitude: number(third).wrapping_mul(2),
                        ticks: (i32::from(number(
                            fields.next().ok_or_else(|| invalid("short shake"))?,
                        )) * 60
                            / 100)
                            .max(1) as u32,
                    },
                    b"SNOW" => Event::Snow {
                        enabled: index != 0,
                        ticks: (i32::from(number(second)) * 60 / 1000).max(1) as u32,
                    },
                    b"SPIA" => Event::SpecialImage(index == 1),
                    b"STCG" => Event::UnlockImage(first),
                    b"SEPL" | b"SEPV" => Event::Effect {
                        channel: index,
                        name: second,
                        looping: (if self.tag == *b"SEPL" {
                            third
                        } else {
                            fields.next().unwrap_or_default()
                        })
                        .starts_with(b"t"),
                    },
                    b"MFAD" => Event::MusicFade(number(third).wrapping_mul(10)),
                    _ => {
                        let id = match second.split_first() {
                            Some((b'_', _)) => None,
                            Some((_, digits)) => {
                                Some(digits.iter().try_fold(0u32, |acc, &b| {
                                    Ok::<_, io::Error>((acc << 4) | u32::from(position_nibble(b)?))
                                })?)
                            }
                            None => return Err(invalid("missing voice number")),
                        };
                        Event::Voice {
                            immediate: self.tag == *b"VPL2",
                            speaker: first,
                            id,
                        }
                    }
                }));
            }
            // STAP falls between STAL and STAW at 0x684a8..0x684b8.
            // P goes to the common counter in the main table. The auxiliary
            // preloader handles PLD_ and PLDS separately.
            b"STAP" | b"PLD_" | b"PLDS" => return Ok(Some(Event::Fallthrough(self.tag))),
            b"STCH" | b"STPS" | b"STCC" | b"STAL" | b"STAW" | b"STCL" | b"STPA" | b"STCA"
            | b"STBS" => {
                return Ok(Some(
                    crate::layers::parse(self)?
                        .map(Event::Layer)
                        .unwrap_or(Event::Fallthrough(self.tag)),
                ));
            }
            b"LVSV" | b"ATSV" => {
                let arg = self
                    .operands
                    .strip_prefix(b"(")
                    .ok_or_else(|| invalid("missing save fields"))?
                    .split(|&b| b == b',' || b == b')')
                    .next()
                    .unwrap();
                return Ok(Some(if self.tag == *b"LVSV" {
                    Event::SaveTitle(arg)
                } else {
                    Event::AutoSave {
                        parameter: (!arg.is_empty()).then(|| number(arg)),
                    }
                }));
            }
            b"WCOF" => return Ok(Some(Event::CloseWindow)),
            b"FADB" => return Ok(Some(Event::FadeBarrier { variable: 975 })),
            b"FADG" => return Ok(Some(Event::FadeBarrier { variable: 981 })),
            b"RTM_" | b"RTMN" => return Ok(Some(Event::ReturnToMenu)),
            [b'Z', kind @ (b'Z' | b'Y' | b'M'), hi, mid] => {
                let [lo, a, b, b'(', body @ .., b')'] = self.operands else {
                    return Err(invalid("malformed Z record"));
                };
                let position = ReadPosition {
                    group: position_nibble(*hi)? << 8
                        | position_nibble(*mid)? << 4
                        | position_nibble(*lo)?,
                    line: (position_nibble(*a)? << 4 | position_nibble(*b)?) as u8,
                };
                return Ok(Some(match kind {
                    b'Z' => Event::Position(position),
                    b'Y' => Event::Label {
                        position,
                        name: body,
                    },
                    _ => {
                        let (text, end) = message_end(body);
                        Event::Message {
                            position,
                            text,
                            end,
                        }
                    }
                }));
            }
            b"SELR" | b"SELD" => {
                let args = self
                    .operands
                    .get(1..)
                    .ok_or_else(|| invalid("missing choice fields"))?;
                let mut fields = args
                    .split(|&b| b == b')')
                    .next()
                    .unwrap()
                    .split(|&b| b == b',');
                let first = fields.next().unwrap();
                let second = fields.next().unwrap_or_default();
                if self.tag == *b"SELR" {
                    // 0x67e44: 100-byte stride including the terminator written by 0x6124c.
                    if second.len() >= 100 {
                        return Err(invalid("choice text exceeds row"));
                    }
                    return Ok(Some(Event::RegisterChoice {
                        value: number(first),
                        text: second,
                    }));
                }
                // Without an underscore the original leaves the destination untouched.
                let destination = if first.starts_with(b"_") {
                    let digits = first
                        .get(2..5)
                        .filter(|s| s.iter().all(u8::is_ascii_digit))
                        .ok_or_else(|| invalid("invalid choice destination"))?;
                    let bank = if first[1] == b'D' { b'F' } else { b'G' };
                    Some((bank, number(digits) as u16))
                } else {
                    None
                };
                let history = match second {
                    b"" | b"*" => -1,
                    field => number(field),
                };
                return Ok(Some(Event::ShowChoices {
                    destination,
                    history,
                }));
            }
            b"WTKY" => return Ok(Some(Event::Wait(Wait::Key))),
            b"WTKN" => return Ok(Some(Event::Wait(Wait::Next))),
            b"WTTX" => return Ok(Some(Event::Wait(Wait::Text))),
            b"WTTM" | b"WT__" => {
                let args = self
                    .operands
                    .get(1..)
                    .ok_or_else(|| invalid("missing wait fields"))?;
                let mut fields = args
                    .split(|&b| b == b')')
                    .next()
                    .unwrap()
                    .split(|&b| b == b',');
                let duration = fields.nth(1).map(crate::script::wide_number).unwrap_or(-1);
                // 0x6ab20: scale before narrowing, then take the signed absolute value.
                let ticks = (duration.wrapping_mul(60) / 100) as i16;
                let wait = Wait::Timed {
                    ticks: ticks.wrapping_abs().max(1),
                    parameter: fields.next().map(number).unwrap_or(-1),
                };
                return Ok(Some(Event::Wait(wait)));
            }
            b"WTTV" => {
                let arg = self
                    .operands
                    .get(1..)
                    .ok_or_else(|| invalid("missing WTTV field"))?;
                return Ok(Some(Event::Wait(Wait::Voice(number(arg)))));
            }
            _ => {}
        }
        if self.tag == *b"MSTP" {
            return Ok(Some(Event::Stop));
        }
        if !matches!(&self.tag, b"MPLY" | b"STBG") {
            return Ok(None);
        }
        let mut args = self
            .operands
            .get(1..)
            .ok_or_else(|| invalid("missing media arguments"))?
            .split(|&b| b == b')')
            .next()
            .unwrap()
            .split(|&b| b == b',');
        let second = args
            .nth(1)
            .ok_or_else(|| invalid("missing second argument"))?;
        if self.tag == *b"STBG" {
            return Ok(Some(Event::Background(
                args.next()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("missing background"))?,
            )));
        }
        let track = number(second).wrapping_sub(1);
        if track < 0 {
            return Ok(Some(Event::Stop));
        }
        let fade = args.next().map(number).unwrap_or(0).wrapping_mul(10);
        Ok(Some(Event::Music { track, fade }))
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Bgm {
    pub track: i16,
    pub volume: u16,
}
impl Bgm {
    pub fn restore(record: &[u8]) -> io::Result<Self> {
        if record.len() < 0x5a6 {
            return Err(invalid("short music state"));
        }
        Ok(Self {
            track: i16::from_le_bytes([record[30], record[31]]),
            volume: u16::from_le_bytes([record[0x5a4], record[0x5a5]]),
        })
    }
    pub fn patch(self, record: &mut [u8]) -> io::Result<()> {
        if record.len() < 0x5a6 {
            return Err(invalid("short music state"));
        }
        record[30..32].copy_from_slice(&self.track.to_le_bytes());
        record[0x5a4..0x5a6].copy_from_slice(&self.volume.to_le_bytes());
        Ok(())
    }
    pub fn load(self, c: &Catalog, file: &mut File) -> io::Result<Option<(Vec<u8>, MusicTiming)>> {
        if self.track == -1 {
            return Ok(None);
        }
        let wave = c
            .music
            .get(self.track as usize)
            .ok_or_else(|| invalid("unknown music track"))?
            .read(file, 32 << 20)?;
        let timing = MusicTiming::parse(&wave)?;
        Ok(Some((wave, timing)))
    }
}

pub fn background_id(rows: &[u8], name: &[u8]) -> io::Result<i16> {
    find_background(rows, name)?.ok_or_else(|| invalid("unknown background"))
}

fn find_background(rows: &[u8], name: &[u8]) -> io::Result<Option<i16>> {
    if rows.is_empty() || !rows.len().is_multiple_of(32) {
        return Err(invalid("missing or incomplete background table"));
    }
    let key = name.split(|&b| b == 0 || b == b'.').next().unwrap();
    if key.is_empty() || key.len() >= 32 {
        return Err(invalid("invalid background name"));
    }
    Ok(rows
        .as_chunks::<32>()
        .0
        .iter()
        .take(1700)
        .position(|row| row[..key.len()].eq_ignore_ascii_case(key) && row[key.len()] <= 32)
        .map(|n| n as i16))
}

pub struct Machine {
    pub background: i16,
    pub pc: Pc,
    pub calls: Calls,
    pub bgm: Bgm,
}
impl Machine {
    pub fn restore(record: &[u8], lengths: &[u32]) -> io::Result<Self> {
        let (pc, calls) = Calls::restore(record, lengths)?;
        Ok(Self {
            pc,
            calls,
            bgm: Bgm::restore(record)?,
            background: i16::from_le_bytes([record[44], record[45]]),
        })
    }
    pub fn patch(&self, record: &mut [u8], lengths: &[u32]) -> io::Result<()> {
        if record.len() < 0x5a6 {
            return Err(invalid("short VM music state"));
        }
        self.calls.patch_record(record, self.pc, lengths)?;
        record[44..46].copy_from_slice(&self.background.to_le_bytes());
        self.bgm.patch(record)
    }
    pub fn step(
        &mut self,
        ctx: &Branch<'_>,
        bytes: &[u8],
        vars: &mut Variables<'_>,
        backgrounds: &[u8],
        mut emit: impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        self.dispatch(ctx, bytes, vars, backgrounds, &mut emit)
            .map(|_| ())
    }

    /// One invocation of 0x64828, not one host frame. A taken call or return
    /// hands control back before the caller needs to select another script.
    pub fn run_slice(
        &mut self,
        ctx: &Branch<'_>,
        bytes: &[u8],
        vars: &mut Variables<'_>,
        backgrounds: &[u8],
        mut emit: impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        for _ in 0..1000 {
            if self
                .dispatch(ctx, bytes, vars, backgrounds, &mut emit)?
                .is_break()
            {
                break;
            }
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        ctx: &Branch<'_>,
        bytes: &[u8],
        vars: &mut Variables<'_>,
        backgrounds: &[u8],
        emit: &mut impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<std::ops::ControlFlow<()>> {
        let pc = self.pc;
        let (command, offset) = ctx
            .instruction(pc, bytes)
            .map_err(|e| ctx.error(pc, b"<scan>", e))?;
        let Some(cmd) = command else {
            self.pc.offset = offset;
            return Ok(std::ops::ControlFlow::Continue(()));
        };
        let context = |e| ctx.error(pc, &cmd.tag, e);
        if cmd.tag == *b"FADR" {
            let settings = fade_settings(cmd.operands).map_err(context)?;
            vars.ordinary
                .get_mut(976..979)
                .ok_or_else(|| context(invalid("missing fade variables")))?
                .copy_from_slice(&settings);
            self.pc.offset = cmd.next;
            return Ok(std::ops::ControlFlow::Continue(()));
        }
        if cmd.tag == *b"WKST" {
            vars.assign(cmd.operands).map_err(context)?;
            self.pc.offset = cmd.next;
            return Ok(std::ops::ControlFlow::Continue(()));
        }
        if matches!(&cmd.tag, b"RTM_" | b"RTMN") && ctx.blocked {
            self.pc.offset = cmd.next;
            return Ok(std::ops::ControlFlow::Continue(()));
        }
        if cmd.tag == *b"MVPL" {
            let args = cmd
                .operands
                .strip_prefix(b"(")
                .ok_or_else(|| context(invalid("missing movie fields")))?;
            let mut fields = args
                .split(|&b| b == b')')
                .next()
                .unwrap()
                .split(|&b| b == b',');
            let index = number(fields.next().unwrap());
            // 0x6750c checks the first field's prefix, not the skip flag's.
            // All fifteen observed movie indices are numeric.
            let skippable = match fields.next() {
                None | Some(b"" | b"*") => true,
                Some(flag) => {
                    *vars
                        .special
                        .get(number(flag) as usize)
                        .ok_or_else(|| context(invalid("movie flag outside bank")))?
                        != 0
                }
            };
            emit(Event::Movie { index, skippable }).map_err(context)?;
            self.bgm.track = -1;
            self.pc.offset = cmd.next;
            return Ok(std::ops::ControlFlow::Break(()));
        }
        if let Some(event) = cmd.media().map_err(context)? {
            let mut bgm = self.bgm;
            let mut background = self.background;
            match event {
                Event::ReturnToMenu => {
                    emit(event).map_err(context)?;
                    self.bgm.track = -1;
                    self.pc.offset = cmd.next;
                    return Ok(std::ops::ControlFlow::Break(()));
                }
                Event::FadeBarrier { variable } => {
                    let gate = vars
                        .ordinary
                        .get(variable)
                        .ok_or_else(|| context(invalid("missing fade gate")))?;
                    let flow = if *gate == 0 {
                        std::ops::ControlFlow::Continue(())
                    } else {
                        emit(event).map_err(context)?;
                        std::ops::ControlFlow::Break(())
                    };
                    self.pc.offset = cmd.next;
                    return Ok(flow);
                }
                Event::Layer(change) if change.yields() => {
                    emit(event).map_err(context)?;
                    self.pc.offset = cmd.next;
                    return Ok(std::ops::ControlFlow::Break(()));
                }
                Event::Append {
                    end: TextEnd::Continue,
                    ..
                } => {}
                Event::Append { .. }
                | Event::AutoSave { .. }
                | Event::BackgroundWait
                | Event::Shake { .. }
                | Event::Fade { .. }
                | Event::VisualEvent(_)
                | Event::Motion(_)
                | Event::Movie { .. }
                | Event::Layer(crate::layers::Change::Wait { .. }) => {
                    emit(event).map_err(context)?;
                    self.pc.offset = cmd.next;
                    return Ok(std::ops::ControlFlow::Break(()));
                }
                Event::Layer(_)
                | Event::StopEffect { .. }
                | Event::MessageColor(_)
                | Event::FrameSize(..)
                | Event::UnlockImage(_)
                | Event::Snow { .. }
                | Event::SpecialImage(_)
                | Event::Speaker { .. }
                | Event::Effect { .. }
                | Event::Voice { .. }
                | Event::WindowMode(_)
                | Event::Fallthrough(_)
                | Event::SaveTitle(_)
                | Event::CloseWindow
                | Event::RegisterChoice { .. }
                | Event::Position(_)
                | Event::Label { .. }
                | Event::Message {
                    end: TextEnd::Continue,
                    ..
                } => {}
                Event::Wait(_) | Event::ShowChoices { .. } | Event::Message { .. } => {
                    emit(event).map_err(context)?;
                    self.pc.offset = cmd.next;
                    return Ok(std::ops::ControlFlow::Break(()));
                }
                Event::Music { track, .. } => bgm = Bgm { track, volume: 255 },
                Event::Stop | Event::MusicFade(_) => bgm.track = -1,
                Event::Background(name) => {
                    // 0x613b4 returns -1 on a miss. STBG stores it at 0x68c00;
                    // 0x46d4c releases texture 0x42 instead of loading a member.
                    background = find_background(backgrounds, name)
                        .map_err(context)?
                        .unwrap_or(-1);
                }
            }
            emit(event).map_err(context)?;
            self.bgm = bgm;
            self.background = background;
            self.pc.offset = cmd.next;
            return Ok(std::ops::ControlFlow::Continue(()));
        }
        let (next, flow) = self.calls.execute(ctx, pc, &cmd, vars).map_err(context)?;
        self.pc = next;
        Ok(flow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::Script;
    #[test]
    fn choice_registration_and_display_have_separate_commit_points() {
        let bytes = b"_SELR(5,\x82\xa0);_SELR(2,b);_SELD(_D012,7);_MSTP();";
        let len = bytes.len() as u32;
        let ctx = Branch {
            scripts: &[Script { labels: &[], len }],
            ids: &[110],
            blocked: false,
            condition: 0,
        };
        let mut vars = Variables {
            ordinary: &mut [],
            special: &mut [],
        };
        let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
        let mut options = Vec::new();
        let error = m
            .run_slice(&ctx, bytes, &mut vars, &[], |event| match event {
                Event::RegisterChoice { value, text } => {
                    options.push((value, text.to_vec()));
                    Ok(())
                }
                Event::ShowChoices { .. } => Err(invalid("display unavailable")),
                _ => panic!(),
            })
            .unwrap_err();
        assert!(error.to_string().contains("command=SELD"));
        assert_eq!(options, [(5, vec![0x82, 0xa0]), (2, vec![b'b'])]);
        m.run_slice(&ctx, bytes, &mut vars, &[], |event| {
            assert_eq!(
                event,
                Event::ShowChoices {
                    destination: Some((b'F', 12)),
                    history: 7
                }
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(&bytes[m.pc.offset as usize..], b"_MSTP();");
    }

    #[test]
    fn choice_row_bounds_and_optional_fields() {
        fn parse(bytes: &[u8]) -> io::Result<Option<Event<'_>>> {
            crate::script::scan(bytes, 0).unwrap().unwrap().media()
        }
        assert_eq!(
            parse(b"_SELD(_G600,*);").unwrap(),
            Some(Event::ShowChoices {
                destination: Some((b'G', 600)),
                history: -1,
            })
        );
        assert_eq!(
            parse(b"_SELD();").unwrap(),
            Some(Event::ShowChoices {
                destination: None,
                history: -1,
            })
        );
        assert!(parse(b"_SELD(_D1);").is_err());
        for size in [99, 100] {
            let row = format!("_SELR(1,{});", "x".repeat(size));
            assert_eq!(parse(row.as_bytes()).is_ok(), size == 99);
        }
    }

    #[test]
    fn timed_wait_scales_before_narrowing() {
        for (bytes, ticks, parameter) in [
            (&b"_WTTM(0,-150,7);"[..], 90, 7),
            (b"_WT__(0,1);", 1, -1),
            (b"_WTTM(0,65536+4,-2);", 26212, -2),
            (b"_WTTM(0,0,0);", 1, 0),
        ] {
            let cmd = crate::script::scan(bytes, 0).unwrap().unwrap();
            assert_eq!(
                cmd.media().unwrap(),
                Some(Event::Wait(Wait::Timed { ticks, parameter }))
            );
        }
    }

    #[test]
    fn waits_yield_only_after_commit() {
        let bytes = b"_WTKY();_WTKN();_WTTX();_WTTV(-2);_MSTP();";
        let len = bytes.len() as u32;
        let ctx = Branch {
            scripts: &[Script { labels: &[], len }],
            ids: &[110],
            blocked: false,
            condition: 0,
        };
        let mut vars = Variables {
            ordinary: &mut [],
            special: &mut [],
        };
        let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
        for (wait, mask) in [
            (Wait::Key, 0x502),
            (Wait::Next, 0x402),
            (Wait::Text, 2),
            (Wait::Voice(-2), 0x40),
        ] {
            let pc = m.pc;
            let error = m.run_slice(&ctx, bytes, &mut vars, &[], |_| Err(invalid("busy")));
            assert!(error.is_err());
            assert_eq!(m.pc, pc);
            m.run_slice(&ctx, bytes, &mut vars, &[], |event| {
                assert_eq!(event, Event::Wait(wait));
                Ok(())
            })
            .unwrap();
            assert_eq!(wait.mask(2), mask);
        }
        assert_eq!(Wait::Voice(-2).mask(1), 0);
        assert_eq!(Wait::Text.mask(0), 0);
        assert_eq!(&bytes[m.pc.offset as usize..], b"_MSTP();");
    }

    #[test]
    fn jump_reloads_without_pushing_a_return_address() {
        let mut row = [32; 32];
        row[..3].copy_from_slice(b"hit");
        row[25..30].copy_from_slice(b"00002");
        let mut vars = Variables {
            ordinary: &mut [],
            special: &mut [],
        };
        for (bytes, expected) in [
            (&b"_JUMP(110);"[..], Some(0)),
            (b"_JUMP(110,hit);", Some(2)),
            (b"_JUMP(110,miss);", None),
            (b"_JUMP(112);", None),
        ] {
            let len = bytes.len() as u32;
            let ctx = Branch {
                scripts: &[
                    Script { labels: &[], len },
                    Script {
                        labels: &row,
                        len: 3,
                    },
                ],
                ids: &[1000, 110],
                blocked: false,
                condition: 0,
            };
            let mut m = Machine::restore(&[0; 0x5a6], &[len, 3]).unwrap();
            let result = m.run_slice(&ctx, bytes, &mut vars, &[], |_| panic!());
            if let Some(offset) = expected {
                result.unwrap();
                assert_eq!(m.pc, Pc { script: 1, offset });
            } else {
                assert!(result.unwrap_err().to_string().contains("command=JUMP"));
                assert_eq!(
                    m.pc,
                    Pc {
                        script: 0,
                        offset: 0
                    }
                );
            }
            assert!(m.calls.frames().is_empty());
        }
    }

    #[test]
    fn slice_budget_and_transfer_boundaries() {
        let mut row = [32; 32];
        row[0] = b'a';
        row[25..30].copy_from_slice(b"00000");
        let mut vars = Variables {
            ordinary: &mut [0],
            special: &mut [],
        };
        for (bytes, stops) in [
            (&b"_MSTP();_GOTS(_v000,a);"[..], 500),
            (b"_MSTP();_GOTO(a);", 1),
        ] {
            let len = bytes.len() as u32;
            let ctx = Branch {
                scripts: &[Script { labels: &row, len }],
                ids: &[110],
                blocked: false,
                condition: 0,
            };
            let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
            let mut seen = 0;
            m.run_slice(&ctx, bytes, &mut vars, &[], |event| {
                assert_eq!(event, Event::Stop);
                seen += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(seen, stops);
            assert_eq!(m.pc.offset, 0);
        }
    }

    #[test]
    fn dispatch_errors_preserve_state() {
        for (bytes, tag) in [
            (&b";_ZZZZ();"[..], "ZZZZ"),
            (b";_GOTO(absent);", "GOTO"),
            (b";_STBG(0,0,absent);", "STBG"),
            (b";_MSTP()", "<scan>"),
        ] {
            let len = bytes.len() as u32;
            let ctx = Branch {
                scripts: &[Script { labels: &[], len }],
                ids: &[110],
                blocked: false,
                condition: 0,
            };
            let mut vars = Variables {
                ordinary: &mut [],
                special: &mut [],
            };
            let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
            m.step(&ctx, bytes, &mut vars, &[], |_| panic!()).unwrap();
            let error = m
                .step(&ctx, bytes, &mut vars, &[], |_| panic!())
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("script=110 index=0 offset=0x1 command={tag}:"))
            );
            assert_eq!(
                m.pc,
                Pc {
                    script: 0,
                    offset: 1
                }
            );
            assert_eq!(m.calls, Calls::default());
            assert_eq!(m.background, 0);
        }
    }

    #[test]
    fn scene_to_events() {
        let bytes = b"_MPLY(0,2,3);_STBG(0,0,room);_MSTP();;";
        let mut compressed = b"MZX0".to_vec();
        compressed.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        compressed.push(((bytes.len().div_ceil(2) - 1) * 4 + 3) as u8);
        compressed.extend(bytes.iter().map(|b| !b));
        compressed.push(0);
        let decoded = decode_scene(&compressed).unwrap();
        assert_eq!(decoded, bytes);
        let len = bytes.len() as u32;
        let ctx = Branch {
            scripts: &[Script { labels: &[], len }],
            ids: &[110],
            blocked: false,
            condition: 0,
        };
        let mut vars = Variables {
            ordinary: &mut [],
            special: &mut [],
        };
        let mut record = [0; 0x5a6];
        let mut rows = [0; 64];
        rows[32..36].copy_from_slice(b"ROOM");
        assert_eq!(background_id(&rows, b"room.mzp").unwrap(), 1);
        let mut m = Machine::restore(&record, &[len]).unwrap();
        assert!(
            m.step(&ctx, &decoded, &mut vars, &rows, |_| Err(invalid(
                "sink failed"
            )))
            .is_err()
        );
        assert_eq!(m.pc.offset, 0);
        for expected in [
            Event::Music { track: 1, fade: 30 },
            Event::Background(b"room"),
            Event::Stop,
        ] {
            m.step(&ctx, &decoded, &mut vars, &rows, |e| {
                assert_eq!(e, expected);
                Ok(())
            })
            .unwrap();
            m.patch(&mut record, &[len]).unwrap();
            let n = Machine::restore(&record, &[len]).unwrap();
            assert_eq!(n.bgm, m.bgm);
            assert_eq!(n.background, m.background);
            assert_eq!(n.pc, m.pc);
            m = n;
        }
        assert_eq!(m.background, 1);
        assert_eq!(
            m.bgm,
            Bgm {
                track: -1,
                volume: 255
            }
        );
    }
}

use crate::profile::{BYTES, FLAGS, WORDS};

impl Machine {
    /// Leave variables outside the slot's three tables intact.
    pub fn restore_slot(record: &[u8], lengths: &[u32], ordinary: &mut [i16]) -> io::Result<Self> {
        let state = Self::restore(record, lengths)?;
        if ordinary.len() <= 1100 {
            return Err(invalid("short ordinary variable bank"));
        }
        for (i, j) in WORDS.into_iter().enumerate() {
            let p = 0x54e + 2 * i;
            ordinary[j] = i16::from_le_bytes([record[p], record[p + 1]]);
        }
        for (i, j) in BYTES.into_iter().enumerate() {
            ordinary[j] = i16::from(record[0x582 + i] as i8)
        }
        for (i, j) in FLAGS.into_iter().enumerate() {
            ordinary[j] = i16::from((record[0x576 + i / 8] >> (i % 8)) & 1)
        }
        Ok(state)
    }
    pub fn patch_slot(
        &self,
        record: &mut [u8],
        lengths: &[u32],
        ordinary: &[i16],
    ) -> io::Result<()> {
        if ordinary.len() <= 1100 {
            return Err(invalid("short ordinary variable bank"));
        }
        self.patch(record, lengths)?;
        for (i, j) in WORDS.into_iter().enumerate() {
            let p = 0x54e + 2 * i;
            record[p..p + 2].copy_from_slice(&ordinary[j].to_le_bytes());
        }
        for (i, j) in BYTES.into_iter().enumerate() {
            record[0x582 + i] = ordinary[j] as u8
        }
        for (i, j) in FLAGS.into_iter().enumerate() {
            let b = &mut record[0x576 + i / 8];
            let mask = 1 << (i % 8);
            if ordinary[j] != 0 {
                *b |= mask
            } else {
                *b &= !mask
            }
        }
        Ok(())
    }
}

#[test]
fn slot_variable_widths() {
    let mut data = [0; 0x5a6];
    let m = Machine::restore(&data, &[32]).unwrap();
    let mut values = [0; 1101];
    values[0] = -1234;
    values[1100] = 255;
    values[998] = -8;
    values[973] = 7;
    data[0x577] = 0xf0;
    m.patch_slot(&mut data, &[32], &values).unwrap();
    assert_eq!(&data[0x576..0x578], &[1, 0xf8]);
    let mut out = [42; 1101];
    Machine::restore_slot(&data, &[32], &mut out).unwrap();
    assert_eq!(
        [out[0], out[1100], out[998], out[973], out[42]],
        [-1234, -1, 1, 1, 42]
    );
    let before = data;
    assert!(m.patch_slot(&mut data, &[32], &values[..10]).is_err());
    assert_eq!(before, data);
}

#[test]
fn invalid_slot_keeps_live_variables_and_destination() {
    let mut record = [0; 0x5a6];
    record[0x54c] = 1;
    record[0x530] = 31;
    let machine = Machine::restore(&record, &[32]).unwrap();
    let mut live = [123; 1101];
    for end in [0, 0x54d, 0x54e, 0x582, 0x5a5] {
        assert!(Machine::restore_slot(&record[..end], &[32], &mut live).is_err());
        assert_eq!(live, [123; 1101]);
        let mut destination = [0x5a; 0x5a6];
        assert!(
            machine
                .patch_slot(&mut destination[..end], &[32], &live)
                .is_err()
        );
        assert_eq!(destination, [0x5a; 0x5a6]);
    }
    // The caller PC is out of bounds even though the current PC is valid.
    assert!(Machine::restore_slot(&record, &[31], &mut live).is_err());
    assert_eq!(live, [123; 1101]);
    let mut destination = [0x5a; 0x5a6];
    assert!(machine.patch_slot(&mut destination, &[31], &live).is_err());
    assert_eq!(destination, [0x5a; 0x5a6]);
}

#[test]
fn z_records_keep_bytes_and_distinguish_waits() {
    fn parse(bytes: &[u8]) -> io::Result<Event<'_>> {
        crate::script::scan(bytes, 0)?
            .unwrap()
            .media()?
            .ok_or_else(|| invalid("not an event"))
    }
    let position = ReadPosition {
        group: 0x5fe,
        line: 255,
    };
    assert_eq!(parse(b"_ZZ5feff();").unwrap(), Event::Position(position));
    assert_eq!(
        parse(b"_ZY5feff(L);").unwrap(),
        Event::Label {
            position,
            name: b"L"
        }
    );
    for (tail, end) in [
        ("", TextEnd::Advance),
        ("@n", TextEnd::Continue),
        (".", TextEnd::Continue),
        ("@e", TextEnd::WaitText),
        (">", TextEnd::WaitText),
    ] {
        let mut bytes = b"_ZM5feff(\x82\xa0".to_vec();
        bytes.extend_from_slice(tail.as_bytes());
        bytes.extend_from_slice(b");");
        assert_eq!(
            parse(&bytes).unwrap(),
            Event::Message {
                position,
                text: b"\x82\xa0",
                end
            }
        );
    }
    assert!(parse(b"_ZM5fg00();").is_err());
    assert!(parse(b"_ZM5f();").is_err());
}

#[test]
fn writes_feed_the_next_condition_in_the_same_slice() {
    let bytes = b"_WKST(F1,-2);_WKST(_D600,F1);_WKST(_D700,G0);_IF__(G100,eq,-2,missing);_WTKN();_WKST(F1,G101);";
    let len = bytes.len() as u32;
    let ctx = Branch {
        scripts: &[crate::script::Script { labels: &[], len }],
        ids: &[110],
        blocked: false,
        condition: 0,
    };
    let mut vars = Variables {
        ordinary: &mut [0; 2],
        special: &mut [0; 101],
    };
    let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
    m.run_slice(&ctx, bytes, &mut vars, &[], |e| {
        assert_eq!(e, Event::Wait(Wait::Next));
        Ok(())
    })
    .unwrap();
    let pc = m.pc;
    assert_eq!(&bytes[pc.offset as usize..], b"_WKST(F1,G101);");
    assert!(m.step(&ctx, bytes, &mut vars, &[], |_| panic!()).is_err());
    assert_eq!(m.pc, pc);
    assert_eq!(
        [vars.ordinary[1], vars.special[0], vars.special[100]],
        [-2; 3]
    );
}

#[test]
fn menu_return_is_gated_and_transactional() {
    let bytes = b"_RTM_();_RTMN();";
    let len = bytes.len() as u32;
    let mut ctx = Branch {
        scripts: &[crate::script::Script { labels: &[], len }],
        ids: &[110],
        blocked: true,
        condition: 0,
    };
    let mut vars = Variables {
        ordinary: &mut [],
        special: &mut [],
    };
    let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
    m.step(&ctx, bytes, &mut vars, &[], |_| panic!()).unwrap();
    assert_eq!(m.pc.offset, 8);
    ctx.blocked = false;
    assert!(
        m.run_slice(&ctx, bytes, &mut vars, &[], |_| Err(invalid("busy")))
            .is_err()
    );
    assert_eq!((m.pc.offset, m.bgm.track), (8, 0));
    m.run_slice(&ctx, bytes, &mut vars, &[], |e| {
        assert_eq!(e, Event::ReturnToMenu);
        Ok(())
    })
    .unwrap();
    assert_eq!((m.pc.offset, m.bgm.track), (len, -1));
}

#[test]
fn save_and_fade_requests_respect_branch_and_commit_order() {
    let bytes = b"_LVSV(title));_ATSV());_WCOF();_FADB();_FADG();_MSTP();";
    let len = bytes.len() as u32;
    let ctx = Branch {
        scripts: &[crate::script::Script { labels: &[], len }],
        ids: &[110],
        blocked: false,
        condition: 0,
    };
    let mut vars = Variables {
        ordinary: &mut [0; 982],
        special: &mut [],
    };
    vars.ordinary[981] = 1;
    let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
    let mut expected = [
        Event::SaveTitle(b"title"),
        Event::AutoSave { parameter: None },
        Event::CloseWindow,
        Event::FadeBarrier { variable: 981 },
    ]
    .into_iter();
    m.run_slice(&ctx, bytes, &mut vars, &[], |event| {
        assert_eq!(Some(event), expected.next());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        &bytes[m.pc.offset as usize..],
        b"_WCOF();_FADB();_FADG();_MSTP();"
    );
    m.run_slice(&ctx, bytes, &mut vars, &[], |event| {
        assert_eq!(Some(event), expected.next());
        Ok(())
    })
    .unwrap();
    assert!(expected.next().is_none());
    assert_eq!(&bytes[m.pc.offset as usize..], b"_MSTP();");
}

// 0x65a4c: FADR configures three ordinary halfwords, not the display itself.
fn fade_settings(operands: &[u8]) -> io::Result<[i16; 3]> {
    let args = operands
        .strip_prefix(b"(")
        .ok_or_else(|| invalid("missing FADR fields"))?;
    let mut fields = args
        .split(|&b| b == b')')
        .next()
        .unwrap()
        .split(|&b| b == b',');
    let mode = fields.nth(1).map(number).unwrap_or(-1);
    let parameter = fields.next().map(number).unwrap_or(-1);
    let duration = fields.next().map(number).filter(|&d| d > 0).unwrap_or(256);
    let (factor, parameter, mode) = match mode {
        1 => (2, parameter, 2),
        18 => (2, parameter, 47),
        other => (1, -1, other),
    };
    let rate = if duration == 1000 {
        125 * factor
    } else {
        25600 * factor / i32::from(duration)
    };
    Ok([rate as i16, parameter, mode])
}

#[test]
fn fade_modes_and_duration_limits() {
    assert_eq!(fade_settings(b"(,0,*,30)").unwrap(), [853, -1, 0]);
    assert_eq!(fade_settings(b"(,1,7,0)").unwrap(), [200, 7, 2]);
    assert_eq!(fade_settings(b"(,18,9,1000)").unwrap(), [250, 9, 47]);
    assert_eq!(fade_settings(b"(,3,8,1000)").unwrap(), [125, -1, 3]);
    assert_eq!(fade_settings(b"(,1,2,1)").unwrap(), [-14336, 2, 2]);
}

#[test]
fn layer_gates_are_distinct_from_unknown_opcodes() {
    for bytes in [
        b"_STAP(10);".as_slice(),
        b"_STPS(,118,-335,0);",
        b"_STCH(x);",
    ] {
        let cmd = crate::script::scan(bytes, 0).unwrap().unwrap();
        assert_eq!(cmd.media().unwrap(), Some(Event::Fallthrough(cmd.tag)));
    }
    assert_eq!(
        crate::script::scan(b"_STAX(10);", 0)
            .unwrap()
            .unwrap()
            .media()
            .unwrap(),
        None
    );
}

#[test]
fn movie_gate_uses_the_current_special_bank() {
    let bytes = b"_MVPL(0));_MVPL(2,G035);_WKST(G035,1);_MVPL(2,G035);";
    let len = bytes.len() as u32;
    let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
    let ctx = Branch {
        scripts: &[crate::script::Script { labels: &[], len }],
        ids: &[110],
        blocked: false,
        condition: 0,
    };
    let mut vars = Variables {
        ordinary: &mut [],
        special: &mut [0; 36],
    };
    for (index, skippable) in [(0, true), (2, false), (2, true)] {
        m.run_slice(&ctx, bytes, &mut vars, &[], |event| {
            assert_eq!(event, Event::Movie { index, skippable });
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(m.pc.offset, len);
}

#[test]
fn absent_background_is_unbound_only_after_event_commit() {
    let bytes = b"_STBG(,*,unknown,0,0);";
    let len = bytes.len() as u32;
    let ctx = Branch {
        scripts: &[crate::script::Script { labels: &[], len }],
        ids: &[110],
        blocked: false,
        condition: 0,
    };
    let mut vars = Variables {
        ordinary: &mut [],
        special: &mut [],
    };
    let mut rows = [0; 32];
    rows[..5].copy_from_slice(b"WHITE");
    let mut m = Machine::restore(&[0; 0x5a6], &[len]).unwrap();
    assert!(background_id(&rows, b"unknown").is_err());
    assert!(
        m.step(&ctx, bytes, &mut vars, &rows, |_| Err(invalid(
            "display failed"
        )))
        .is_err()
    );
    assert_eq!((m.pc.offset, m.background), (0, 0));
    m.step(&ctx, bytes, &mut vars, &rows, |event| {
        assert_eq!(event, Event::Background(b"unknown"));
        Ok(())
    })
    .unwrap();
    assert_eq!((m.pc.offset, m.background), (len, -1));
}

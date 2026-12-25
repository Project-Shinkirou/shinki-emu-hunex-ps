use crate::{
    invalid,
    script::{Command, number, wide_number},
};
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change<'a> {
    Move {
        slot: usize,
        x: Option<i16>,
        y: Option<i16>,
        mode: i16,
        frames: u16,
        wait: bool,
        alpha: Option<u8>,
    },
    Alpha {
        slot: usize,
        alpha: u8,
    },
    Parent {
        slot: usize,
        parent: usize,
    },
    Scroll {
        x: Option<i16>,
        y: Option<i16>,
        to_x: i16,
        to_y: i16,
        frames: u16,
        mode: i16,
    },
    Character {
        slot: usize,
        grouped: bool,
        name: &'a [u8],
    },
    Position {
        slot: usize,
        x: Option<i16>,
        y: Option<i16>,
    },
    Clear {
        slot: Option<usize>,
        grouped: bool,
    },
    Animation {
        slot: usize,
        mode: u8,
    },
    Wait {
        slot: usize,
    },
}

impl Change<'_> {
    pub fn yields(&self) -> bool {
        matches!(
            self,
            Self::Move { wait: true, .. } | Self::Scroll { .. } | Self::Wait { .. }
        )
    }
}

// 0x686f0 and 0x6963c use a one-based 1..100 scale, not raw opacity.
fn opacity(field: &[u8]) -> u8 {
    (((i32::from(number(field)) - 1) * 255 / 99) as i16).clamp(0, 255) as u8
}

fn frames(ms: i32) -> u16 {
    ((ms.wrapping_mul(60) / 1000) as i16).max(0) as u16
}

// ULJM05889, 51 signed halfwords with a stride of four at VA 0x2473bc.
fn layer(field: &[u8]) -> io::Result<usize> {
    match number(field) {
        0..=3 => Ok(0),
        n @ 4..=30 => Ok((n - 3) as usize),
        31..=34 => Ok(28),
        35..=39 => Ok(29),
        40 => Ok(30),
        41..=50 => Ok(31),
        _ => Err(invalid("layer outside table")),
    }
}

fn coordinate(field: &[u8], scale: i32, base: i32) -> Option<i16> {
    (!matches!(field, b"" | b"*")).then(|| (i32::from(number(field)) * scale / base) as i16)
}

pub(crate) fn parse<'a>(cmd: &Command<'a>) -> io::Result<Option<Change<'a>>> {
    let args = cmd
        .operands
        .strip_prefix(b"(")
        .ok_or_else(|| invalid("missing layer fields"))?;
    let mut fields = args
        .split(|&b| b == b')')
        .next()
        .unwrap()
        .split(|&b| b == b',');
    let first = fields.next().unwrap();
    let second = fields.next();
    // Missing field 1 is -1 in 0x60cb4. Both handlers reject unmapped
    // slots at 0x68fb0/0x69f40 before touching the layer array.
    if matches!(&cmd.tag, b"STCH" | b"STPS" | b"STCL" | b"STCA" | b"STPA")
        && !second.is_some_and(|v| (0..=50).contains(&number(v)))
    {
        return Ok(None);
    }
    let second = second.unwrap_or_default();
    let grouped = number(first) == 1;
    Ok(Some(match &cmd.tag {
        b"STCL" => {
            let x = coordinate(fields.next().unwrap_or_default(), 640, 800);
            let y = coordinate(fields.next().unwrap_or_default(), 480, 600);
            let mode = number(fields.next().unwrap_or_default());
            let duration = fields.nth(1).unwrap_or_default();
            // 0x695c4 checks exactly the second byte (ON, but not On).
            let wait = fields.next().and_then(|s| s.get(1)) == Some(&b'N');
            let alpha = fields
                .next()
                .filter(|s| !matches!(*s, b"" | b"*"))
                .map(opacity);
            Change::Move {
                slot: layer(second)?,
                x,
                y,
                mode,
                frames: frames(wide_number(duration)),
                wait,
                alpha,
            }
        }
        b"STCA" => Change::Alpha {
            slot: layer(second)?,
            alpha: opacity(fields.next().unwrap_or_default()),
        },
        b"STPA" => {
            let Some(parent) = fields.next().and_then(|s| layer(s).ok()) else {
                return Ok(None);
            };
            Change::Parent {
                slot: layer(second)?,
                parent,
            }
        }
        b"STBS" => Change::Scroll {
            x: coordinate(second, 640, 800),
            y: coordinate(fields.next().unwrap_or_default(), 480, 600),
            to_x: coordinate(fields.next().unwrap_or_default(), 640, 800).unwrap_or(0),
            to_y: coordinate(fields.next().unwrap_or_default(), 480, 600).unwrap_or(0),
            frames: frames(i32::from(number(fields.next().unwrap_or_default()))),
            mode: number(fields.next().unwrap_or_default()),
        },
        b"STCH" => Change::Character {
            slot: layer(second)?,
            grouped,
            name: fields.next().unwrap_or_default(),
        },
        b"STPS" => Change::Position {
            slot: layer(second)?,
            x: coordinate(fields.next().unwrap_or_default(), 640, 800),
            y: coordinate(fields.next().unwrap_or_default(), 480, 600),
        },
        b"STCC" => Change::Clear {
            slot: if matches!(second, b"" | b"*") {
                None
            } else {
                Some(layer(second)?)
            },
            grouped,
        },
        b"STAL" => Change::Animation {
            slot: layer(first)?,
            mode: number(second) as u8,
        },
        b"STAW" => Change::Wait {
            slot: layer(first)?,
        },
        _ => return Err(invalid("unknown layer change")),
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Layer {
    pub member: Option<usize>,
    pub x: i16,
    pub y: i16,
    pub grouped: bool,
    pub positioned: bool,
    pub animation: u8,
    pub alpha: u8,
    pub parent: Option<usize>,
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            member: None,
            x: 0,
            y: 0,
            grouped: false,
            positioned: false,
            animation: 0,
            alpha: 255,
            parent: None,
        }
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Motion {
    start: [i16; 2],
    end: [i16; 2],
    fade: Option<(u8, u8)>,
    mode: i16,
    frames: u16,
    left: u16,
    wait: bool,
}

impl Motion {
    fn advance(&mut self, x: &mut i16, y: &mut i16, alpha: Option<&mut u8>) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        let remaining = f32::from(self.left) / f32::from(self.frames);
        // 0x46884 dispatches mode 3 to 0x469ac. Angles use a 16-bit turn.
        let weight = if self.mode == 3 {
            let angle = (remaining * 16384.0).trunc() * (std::f32::consts::PI / 16384.0);
            (1.0 - angle.cos()) * 0.5
        } else {
            remaining
        };
        let axis = |i: usize| {
            let end = f32::from(self.end[i]);
            (end + (f32::from(self.start[i]) - end) * weight) as i16
        };
        let next = (axis(0), axis(1));
        let mut changed = (*x, *y) != next;
        (*x, *y) = next;
        if let (Some((from, to)), Some(alpha)) = (self.fade, alpha) {
            let value = (f32::from(to) + (f32::from(from) - f32::from(to)) * remaining) as u8;
            changed |= value != *alpha;
            *alpha = value;
        }
        changed
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Stage {
    pub layers: [Layer; 32],
    pub scroll: [i16; 2],
    motions: [Motion; 32],
    pan: Motion,
}
impl Stage {
    pub fn reset_scroll(&mut self) {
        self.scroll = [0, 0];
        self.pan = Motion::default();
    }

    pub fn busy(&self) -> bool {
        self.pan.left != 0 || self.motions.iter().any(|m| m.wait && m.left != 0)
    }

    pub fn tick(&mut self) -> bool {
        let [x, y] = &mut self.scroll;
        let mut changed = self.pan.advance(x, y, None);
        for (layer, motion) in self.layers.iter_mut().zip(&mut self.motions) {
            if motion.advance(&mut layer.x, &mut layer.y, Some(&mut layer.alpha)) {
                changed |= layer.member.is_some();
            }
        }
        changed
    }

    pub fn apply(
        &mut self,
        change: Change<'_>,
        lookup: impl FnOnce(&[u8]) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        match change {
            Change::Alpha { slot, alpha } => {
                self.layers
                    .get_mut(slot)
                    .ok_or_else(|| invalid("bad alpha slot"))?
                    .alpha = alpha;
                self.motions[slot].fade = None;
            }
            Change::Parent { slot, parent } => {
                if parent >= self.layers.len() {
                    return Err(invalid("bad parent slot"));
                }
                self.layers
                    .get_mut(slot)
                    .ok_or_else(|| invalid("bad child slot"))?
                    .parent = Some(parent);
            }
            Change::Scroll {
                x,
                y,
                to_x,
                to_y,
                frames,
                mode,
            } => {
                let start = [x.unwrap_or(self.scroll[0]), y.unwrap_or(self.scroll[1])];
                let end = [to_x, to_y];
                self.pan = Motion {
                    start,
                    end,
                    frames,
                    left: frames,
                    mode,
                    ..Motion::default()
                };
                self.scroll = if frames == 0 { end } else { start };
            }
            Change::Move {
                slot,
                x,
                y,
                mode,
                frames,
                wait,
                alpha,
            } => {
                let layer = self
                    .layers
                    .get(slot)
                    .ok_or_else(|| invalid("bad move slot"))?;
                let motion = self.motions[slot];
                // Script state holds the destination immediately; the display
                // interpolates separately (0x69490, 0x69728).
                let [px, py] = if motion.left == 0 {
                    [layer.x, layer.y]
                } else {
                    motion.end
                };
                let dx = x.unwrap_or(px).wrapping_sub(px);
                let dy = y.unwrap_or(py).wrapping_sub(py);
                let from = motion.fade.map_or(layer.alpha, |(_, to)| to);
                for (i, (child, m)) in self.layers.iter_mut().zip(&mut self.motions).enumerate() {
                    if i != slot && (child.parent != Some(slot) || child.member.is_none()) {
                        continue;
                    }
                    let start = if m.left == 0 {
                        [child.x, child.y]
                    } else {
                        m.end
                    };
                    let end = [start[0].wrapping_add(dx), start[1].wrapping_add(dy)];
                    *m = Motion {
                        start,
                        end,
                        fade: alpha.map(|to| (from, to)),
                        mode,
                        frames,
                        left: frames,
                        wait: i == slot && wait,
                    };
                    [child.x, child.y] = if frames == 0 { end } else { start };
                    child.positioned = true;
                    if let Some(to) = alpha {
                        child.alpha = if frames == 0 { to } else { from };
                    }
                }
            }
            Change::Character {
                slot,
                grouped,
                name,
            } => {
                let layer = self
                    .layers
                    .get_mut(slot)
                    .ok_or_else(|| invalid("bad character slot"))?;
                let member = if name.is_empty() { None } else { lookup(name)? };
                layer.member = member;
                if grouped {
                    layer.grouped = member.is_some();
                }
            }
            Change::Position { slot, x, y } => {
                let layer = self
                    .layers
                    .get_mut(slot)
                    .ok_or_else(|| invalid("bad position slot"))?;
                if let Some(x) = x {
                    layer.x = x;
                }
                if let Some(y) = y {
                    layer.y = y;
                }
                self.motions[slot] = Motion::default();
                layer.positioned = true;
            }
            Change::Clear {
                slot: Some(index),
                grouped,
            } => {
                let layer = self
                    .layers
                    .get_mut(index)
                    .ok_or_else(|| invalid("bad clear slot"))?;
                layer.member = None;
                self.motions[index] = Motion::default();
                layer.positioned = false;
                if grouped {
                    layer.grouped = false;
                }
            }
            Change::Clear {
                slot: None,
                grouped,
            } => {
                for (layer, motion) in self.layers.iter_mut().zip(&mut self.motions) {
                    if !grouped || layer.grouped {
                        *motion = Motion::default();
                        layer.member = None;
                        layer.grouped = false;
                        layer.positioned = false;
                    }
                }
            }
            Change::Animation { slot, mode } => {
                self.layers
                    .get_mut(slot)
                    .ok_or_else(|| invalid("bad animation slot"))?
                    .animation = mode
            }
            Change::Wait { .. } => return Err(invalid("wait requires scheduler")),
        }
        Ok(())
    }
}

#[test]
fn grouped_clear_and_layer_aliases() {
    let mut stage = Stage::default();
    for row in [
        b"_STCH(1,10,x);".as_slice(),
        b"_STCH(,41,y);",
        b"_STPS(,10,-100,200);",
        b"_STPS(,10,*,50);",
        b"_STAL(50,3);",
    ] {
        let change = parse(&crate::script::scan(row, 0).unwrap().unwrap())
            .unwrap()
            .unwrap();
        stage
            .apply(change, |name| Ok(Some(name[0] as usize)))
            .unwrap();
    }
    assert_eq!((stage.layers[7].x, stage.layers[7].y), (-80, 40));
    assert_eq!(stage.layers[31].animation, 3);
    let before = stage.layers;
    assert!(
        stage
            .apply(
                Change::Character {
                    slot: 7,
                    grouped: false,
                    name: b"missing"
                },
                |_| Err(invalid("missing"))
            )
            .is_err()
    );
    assert_eq!(stage.layers, before);
    stage
        .apply(
            Change::Clear {
                slot: None,
                grouped: true,
            },
            |_| panic!(),
        )
        .unwrap();
    assert_eq!(stage.layers[7].member, None);
    assert_eq!(stage.layers[31].member, Some(121));
}

#[test]
fn motion_wait_and_direct_child_fade() {
    let mut stage = Stage::default();
    for row in [
        b"_STCH(,10,a);".as_slice(),
        b"_STCH(,15,b);",
        b"_STPS(,15,50,10);",
        b"_STPA(,15,10);",
        b"_STCA(,10,1);",
        b"_STCL(0,10,-100,*,0,0,100,ON,256);",
    ] {
        let change = parse(&crate::script::scan(row, 0).unwrap().unwrap())
            .unwrap()
            .unwrap();
        stage.apply(change, |_| Ok(Some(1))).unwrap();
    }
    for _ in 0..3 {
        assert!(stage.busy());
        assert!(stage.tick());
    }
    assert_eq!(stage.layers[7].x, -40);
    assert_eq!(stage.layers[12].x, 0);
    assert_eq!(stage.layers[12].alpha, 127);
    for _ in 0..3 {
        assert!(stage.tick());
    }
    assert!(!stage.busy());
    assert!(!stage.tick());
    assert_eq!((stage.layers[12].x, stage.layers[12].y), (-40, 8));
    assert_eq!(stage.layers[12].alpha, 255);
}

#[test]
fn background_wait_does_not_block_on_async_character() {
    let mut stage = Stage::default();
    for (row, wait) in [
        (b"_STCL(0,10,100,0,0,0,500,On,*);".as_slice(), false),
        (b"_STBS(0,,,-100,50,100,3);", true),
    ] {
        let change = parse(&crate::script::scan(row, 0).unwrap().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(change.yields(), wait);
        stage.apply(change, |_| panic!()).unwrap();
        assert_eq!(stage.busy(), wait);
    }
    for _ in 0..6 {
        assert!(stage.tick());
    }
    assert_eq!(stage.scroll, [-80, 40]);
    assert!(!stage.busy());
    assert!(stage.layers[7].x < 80);
}

#[test]
fn unbound_character_releases_previous_image() {
    let mut stage = Stage::default();
    let change = Change::Character {
        slot: 7,
        grouped: true,
        name: b"actor",
    };
    stage.apply(change, |_| Ok(Some(3))).unwrap();
    assert_eq!(stage.layers[7].member, Some(3));
    stage.apply(change, |_| Ok(None)).unwrap();
    assert_eq!(stage.layers[7].member, None);
    assert!(!stage.layers[7].grouped);
}

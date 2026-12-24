use crate::{Catalog, invalid};
use std::io;

pub fn script_ids(data: &[u8]) -> io::Result<Vec<i16>> {
    let mut ids = Vec::new();
    for pair in data.as_chunks::<2>().0.iter().take(320) {
        let id = i16::from_le_bytes([pair[0], pair[1]]);
        if id == -1 {
            return Ok(ids);
        }
        if id < 0 {
            return Err(invalid("negative script ID"));
        }
        ids.push(id);
    }
    Err(invalid("unterminated script IDs"))
}

impl Catalog {
    pub fn script_member(&self, ids: &[i16], id: i16) -> Option<usize> {
        let index = ids.iter().position(|&x| x == id)?;
        let n = self.lookup_05889(b"scr_top.mzp")? + 1 + index;
        self.names.get(n)?.ends_with(b".MZX").then_some(n)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pc {
    pub script: u16,
    pub offset: u32,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Calls(Vec<Pc>);
impl Calls {
    pub fn frames(&self) -> &[Pc] {
        &self.0
    }
    // In-memory restore structure at sub_62E68, not a PSP container.
    pub fn restore(record: &[u8], lengths: &[u32]) -> io::Result<(Pc, Self)> {
        let r = record
            .get(..0x54e)
            .ok_or_else(|| invalid("short VM record"))?;
        let half = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
        let word = |i: usize| u32::from_le_bytes(r[i..i + 4].try_into().unwrap());
        let count = half(0x54c) as usize;
        if count > 4 {
            return Err(invalid("invalid VM depth"));
        }
        let mut frames = Vec::new();
        for i in 0..count {
            let p = 0x52c + i * 8;
            let pc = Pc {
                script: half(p),
                offset: word(p + 4),
            };
            pc.validate(lengths)?;
            frames.push(pc);
        }
        let current = Pc {
            script: half(0x10),
            offset: word(8),
        };
        current.validate(lengths)?;
        Ok((current, Self(frames)))
    }
}

impl Pc {
    fn validate(self, lengths: &[u32]) -> io::Result<()> {
        if lengths
            .get(self.script as usize)
            .is_some_and(|&n| self.offset < n)
        {
            Ok(())
        } else {
            Err(invalid("PC outside script"))
        }
    }
}

impl Calls {
    /// Patch only known execution fields of an existing in-memory record.
    pub fn patch_record(&self, record: &mut [u8], pc: Pc, lengths: &[u32]) -> io::Result<()> {
        let r = record
            .get_mut(..0x54e)
            .ok_or_else(|| invalid("short VM record"))?;
        pc.validate(lengths)?;
        for frame in &self.0 {
            frame.validate(lengths)?
        }
        r[8..12].copy_from_slice(&pc.offset.to_le_bytes());
        r[16..18].copy_from_slice(&pc.script.to_le_bytes());
        for (i, frame) in self.0.iter().enumerate() {
            let p = 0x52c + 8 * i;
            r[p..p + 2].copy_from_slice(&frame.script.to_le_bytes());
            r[p + 4..p + 8].copy_from_slice(&frame.offset.to_le_bytes());
        }
        r[0x54c..].copy_from_slice(&(self.0.len() as u16).to_le_bytes());
        Ok(())
    }
}

pub fn label(rows: &[u8], name: &[u8], len: u32) -> io::Result<u32> {
    let key = name
        .split(|b| matches!(b, 0 | 9 | 10 | 13 | 46))
        .next()
        .unwrap();
    let key = &key[..key.len().min(20)];
    if key.is_empty() {
        return Err(invalid("empty label"));
    }
    let row = rows
        .as_chunks::<32>()
        .0
        .iter()
        .take(1000)
        .take_while(|r| !matches!(r[0], 0 | 0xff))
        .find(|r| r.starts_with(key) && r[key.len()] <= 32)
        .ok_or_else(|| invalid("label not found"))?;
    let mut offset = 0;
    for &b in &row[25..30] {
        let d = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            _ => return Err(invalid("invalid label offset")),
        };
        offset = offset * 16 + u32::from(d);
    }
    if offset >= len {
        return Err(invalid("label outside script"));
    }
    Ok(offset)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Command<'a> {
    pub tag: [u8; 4],
    pub operands: &'a [u8],
    pub operand_pc: u32,
    pub next: u32,
}
pub fn scan(script: &[u8], offset: u32) -> io::Result<Option<Command<'_>>> {
    Ok(scan_record(script, offset)?.0)
}

fn scan_record(script: &[u8], offset: u32) -> io::Result<(Option<Command<'_>>, u32)> {
    let start = offset as usize;
    let bytes = script
        .get(start..)
        .ok_or_else(|| invalid("PC outside script"))?;
    let end = bytes
        .iter()
        .take(400)
        .position(|&b| b == b';')
        .ok_or_else(|| invalid("unterminated command"))?;
    let pc = |n| u32::try_from(start + n).map_err(|_| invalid("PC overflow"));
    let next = pc(end + 1)?;
    let Some(mark) = bytes[..end].iter().position(|&b| b == b'_') else {
        return Ok((None, next));
    };
    let head = mark + 1;
    let tag = bytes[head..end]
        .get(..4)
        .ok_or_else(|| invalid("short opcode"))?
        .try_into()
        .unwrap();
    let command = Command {
        tag,
        operands: &bytes[head + 4..end],
        operand_pc: pc(head + 4)?,
        next,
    };
    Ok((Some(command), next))
}

/// Static inventory of a decoded scene. Record offsets are not execution hits.
#[derive(Debug, Default)]
pub struct Inventory {
    pub records: u32,
    pub first: Option<(u32, [u8; 4])>,
    pub last: Option<(u32, [u8; 4])>,
    pub counts: std::collections::BTreeMap<[u8; 4], u32>,
}

/// Scan every record, including those without an opcode. Do not guess where
/// padding begins: the caller must supply the exact scene payload.
pub fn inventory(bytes: &[u8]) -> io::Result<Inventory> {
    let mut report = Inventory::default();
    let mut offset = 0;
    while (offset as usize) < bytes.len() {
        let (command, next) = scan_record(bytes, offset)
            .map_err(|e| io::Error::new(e.kind(), format!("record at {offset:#x}: {e}")))?;
        report.records += 1;
        if let Some(command) = command {
            let entry = (offset, command.tag);
            report.first.get_or_insert(entry);
            report.last = Some(entry);
            *report.counts.entry(command.tag).or_default() += 1;
        }
        offset = next;
    }
    if report.first.is_none() {
        return Err(invalid("scene has no commands"));
    }
    Ok(report)
}

#[test]
fn inventory_includes_unknown_tags_and_rejects_bad_tails() {
    let report = inventory(b";_MSTP;abc;_ABCD;_MSTP;;").unwrap();
    assert_eq!(report.records, 6);
    assert_eq!(report.first, Some((1, *b"MSTP")));
    assert_eq!(report.last, Some((17, *b"MSTP")));
    assert_eq!(report.counts[b"MSTP"], 2);
    assert_eq!(report.counts[b"ABCD"], 1);
    assert!(inventory(b";text;").is_err());
    let err = inventory(b"_MSTP;_GOTO(").unwrap_err();
    assert!(err.to_string().contains("record at 0x6"));
    let mut boundary = [b'x'; 401];
    boundary[..5].copy_from_slice(b"_ABCD");
    boundary[400] = b';';
    assert!(inventory(&boundary).is_err());
    boundary[399] = b';';
    assert_eq!(inventory(&boundary).unwrap().records, 2);
}

pub struct Script<'a> {
    pub labels: &'a [u8],
    pub len: u32,
}
/// Operands are supplied after expression evaluation by the caller.
pub struct Branch<'a> {
    pub scripts: &'a [Script<'a>],
    pub ids: &'a [i16],
    pub blocked: bool,
    pub condition: i16,
}

impl Branch<'_> {
    pub(crate) fn instruction<'a>(
        &self,
        pc: Pc,
        bytes: &'a [u8],
    ) -> io::Result<(Option<Command<'a>>, u32)> {
        let script = self
            .scripts
            .get(pc.script as usize)
            .ok_or_else(|| invalid("invalid script index"))?;
        if bytes.len() != script.len as usize {
            return Err(invalid("script length mismatch"));
        }
        scan_record(bytes, pc.offset)
    }

    pub(crate) fn error(&self, pc: Pc, tag: &[u8], error: io::Error) -> io::Error {
        let id = self.ids.get(pc.script as usize).copied().unwrap_or(-1);
        io::Error::new(
            error.kind(),
            format!(
                "script={id} index={} offset={:#x} command={}: {error}",
                pc.script,
                pc.offset,
                String::from_utf8_lossy(tag)
            ),
        )
    }
}
impl Calls {
    pub fn transfer(
        &mut self,
        ctx: &Branch<'_>,
        current: u16,
        cmd: &Command<'_>,
        id: i16,
        target: Option<&[u8]>,
    ) -> io::Result<Pc> {
        let next = Pc {
            script: current,
            offset: cmd.next,
        };
        if ctx.blocked {
            return Ok(next);
        }
        let resolve = |index: u16, delta: u32| -> io::Result<Pc> {
            let s = ctx
                .scripts
                .get(index as usize)
                .ok_or_else(|| invalid("unknown script"))?;
            let offset = match target {
                Some(key) => label(s.labels, key, s.len)?,
                None if cmd.tag == *b"FCAL" || cmd.tag[0] == b'J' => 0,
                None => return Err(invalid("missing target")),
            };
            let offset = offset
                .checked_add(delta)
                .filter(|&n| n < s.len)
                .ok_or_else(|| invalid("invalid branch PC"))?;
            Ok(Pc {
                script: index,
                offset,
            })
        };
        match &cmd.tag {
            b"GOTO" | b"GOTS" | b"IF__" | b"IFF_" => resolve(current, 0),
            b"IFJP" if ctx.condition <= 0 => resolve(current, 2),
            b"IFJP" => Ok(next),
            b"FCAL" if !(400..9000).contains(&id) || self.0.len() == 4 => Ok(next),
            // 0x6683c is the entire J dispatch entry, without a suffix test.
            [b'J', ..] | b"FCAL" => {
                let index =
                    ctx.ids
                        .iter()
                        .take(320)
                        .position(|&x| x == id)
                        .ok_or_else(|| invalid("unknown script ID"))? as u16;
                let dest = resolve(index, 0)?;
                if cmd.tag == *b"FCAL" {
                    self.0.push(Pc {
                        script: current,
                        offset: cmd.operand_pc,
                    });
                }
                Ok(dest)
            }
            b"FRET" => Ok(self.0.pop().unwrap_or(next)),
            _ => Err(invalid("unsupported transfer")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dispatch() {
        let mut row = [32; 32];
        row[..3].copy_from_slice(b"abc");
        row[25..30].copy_from_slice(b"0001f");
        let scripts = [
            Script {
                labels: &row,
                len: 40,
            },
            Script {
                labels: &row,
                len: 40,
            },
        ];
        let mut ctx = Branch {
            scripts: &scripts,
            ids: &[110, 1000],
            blocked: false,
            condition: 0,
        };
        let mut stack = Calls::default();
        let call = scan(b"xx_FCAL1000;", 0).unwrap().unwrap();
        assert_eq!(call.operands, b"1000");
        assert!(stack.transfer(&ctx, 0, &call, 1000, Some(b"ab")).is_err());
        assert!(stack.frames().is_empty());
        for _ in 0..4 {
            assert_eq!(
                stack
                    .transfer(&ctx, 0, &call, 1000, Some(b"abc.ext"))
                    .unwrap(),
                Pc {
                    script: 1,
                    offset: 31
                }
            );
        }
        assert_eq!(
            stack.transfer(&ctx, 0, &call, 1000, None).unwrap().offset,
            call.next
        );
        let ret = scan(b"_FRET;", 0).unwrap().unwrap();
        assert_eq!(
            stack.transfer(&ctx, 1, &ret, 0, None).unwrap(),
            Pc {
                script: 0,
                offset: 7
            }
        );
        let jump = scan(b"_IFJP;", 0).unwrap().unwrap();
        assert_eq!(
            stack
                .transfer(&ctx, 0, &jump, 0, Some(b"abc"))
                .unwrap()
                .offset,
            33
        );
        ctx.condition = 1;
        assert_eq!(
            stack.transfer(&ctx, 0, &jump, 0, None).unwrap().offset,
            jump.next
        );
        let go = scan(b"_GOTO;", 0).unwrap().unwrap();
        assert_eq!(
            stack
                .transfer(&ctx, 0, &go, 0, Some(b"abc"))
                .unwrap()
                .offset,
            31
        );
        ctx.blocked = true;
        assert_eq!(
            stack.transfer(&ctx, 1, &ret, 0, None).unwrap().offset,
            ret.next
        );
        assert_eq!(stack.frames().len(), 3);
        ctx.blocked = false;
        for _ in 0..3 {
            assert_eq!(stack.transfer(&ctx, 1, &ret, 0, None).unwrap().offset, 7);
        }
        assert_eq!(
            stack.transfer(&ctx, 1, &ret, 0, None).unwrap(),
            Pc {
                script: 1,
                offset: ret.next
            }
        );
        assert!(stack.frames().is_empty());
    }
    #[test]
    fn restore_frames() {
        let mut r = [0; 0x54e];
        r[8] = 17;
        r[0x52c] = 1;
        r[0x530] = 31;
        r[0x54c] = 1;
        let (pc, s) = Calls::restore(&r, &[40, 32]).unwrap();
        assert_eq!(
            pc,
            Pc {
                script: 0,
                offset: 17
            }
        );
        assert_eq!(
            s.frames(),
            [Pc {
                script: 1,
                offset: 31
            }]
        );
        assert!(Calls::restore(&r, &[40, 31]).is_err());
        let mut out = [0xa5; 0x550];
        assert!(s.patch_record(&mut out, pc, &[40, 31]).is_err());
        assert_eq!(out, [0xa5; 0x550]);
        s.patch_record(&mut out, pc, &[40, 32]).unwrap();
        assert_eq!(Calls::restore(&out, &[40, 32]).unwrap(), (pc, s));
        for i in [12, 0x52e, 0x534, 0x54e] {
            assert_eq!(out[i], 0xa5);
        }
        r[0x54c] = 5;
        assert!(Calls::restore(&r, &[40, 32]).is_err());
        assert!(Calls::restore(&r[..0x54d], &[]).is_err());
    }
    #[test]
    fn label_rejects_padding_and_rows_after_terminator() {
        let mut rows = [b' '; 96];
        rows[25..30].copy_from_slice(b"00001");
        rows[64..68].copy_from_slice(b"late");
        rows[89..94].copy_from_slice(b"00002");
        for empty in [b"".as_slice(), b".ext", b"\tignored"] {
            assert!(label(&rows, empty, 3).is_err());
        }
        for end in [0, 0xff] {
            rows[32] = end;
            assert!(label(&rows, b"late", 3).is_err());
        }
        assert_eq!(label(&rows[64..], b"late.ext", 3).unwrap(), 2);
        assert!(label(&rows[64..], b"late", 2).is_err());
    }

    #[test]
    fn bounded_inputs() {
        assert_eq!(script_ids(&[110, 0, 255, 255]).unwrap(), [110]);
        assert!(script_ids(&[1, 0]).is_err());
        assert!(scan(b"_a;", 0).is_err());
        assert!(scan(b"text;", 0).unwrap().is_none());
        assert!(scan(&[0; 401], 0).is_err());
        assert!(label(&[0; 32], b"", 10).is_err());
    }
}

pub struct Variables<'a> {
    pub ordinary: &'a mut [i16],
    pub special: &'a mut [i16],
}

impl Calls {
    /// Execute one supported transfer with the ULJM-05889 argument rules.
    pub fn step(
        &mut self,
        ctx: &Branch<'_>,
        pc: Pc,
        bytes: &[u8],
        vars: &Variables<'_>,
    ) -> io::Result<Pc> {
        let (command, offset) = ctx
            .instruction(pc, bytes)
            .map_err(|e| ctx.error(pc, b"<scan>", e))?;
        let Some(cmd) = command else {
            return Ok(Pc { offset, ..pc });
        };
        self.execute(ctx, pc, &cmd, vars)
            .map(|(next, _)| next)
            .map_err(|e| ctx.error(pc, &cmd.tag, e))
    }

    // The original dispatcher can return even when the target equals fallthrough.
    pub(crate) fn execute(
        &mut self,
        ctx: &Branch<'_>,
        pc: Pc,
        cmd: &Command<'_>,
        vars: &Variables<'_>,
    ) -> io::Result<(Pc, std::ops::ControlFlow<()>)> {
        use std::ops::ControlFlow::{Break, Continue};
        let next = Pc {
            script: pc.script,
            offset: cmd.next,
        };
        if !matches!(
            &cmd.tag,
            [b'J', ..] | b"FCAL" | b"FRET" | b"GOTO" | b"GOTS" | b"IFJP" | b"IF__" | b"IFF_"
        ) {
            return Err(invalid("unsupported opcode"));
        }
        if ctx.blocked || (cmd.tag == *b"IFJP" && ctx.condition > 0) {
            return Ok((next, Continue(())));
        }
        if cmd.tag == *b"FRET" {
            let flow = if self.0.is_empty() {
                Continue(())
            } else {
                Break(())
            };
            return Ok((self.transfer(ctx, pc.script, cmd, 0, None)?, flow));
        }
        let skip = if cmd.tag == *b"IFJP" { 2 } else { 1 };
        let args = cmd
            .operands
            .get(skip..)
            .ok_or_else(|| invalid("missing operands"))?;
        let mut fields = args
            .split(|&b| b == b')')
            .next()
            .unwrap()
            .split(|&b| b == b',');
        let first = fields.next().unwrap();
        let decimal = |v: &[u8]| {
            std::str::from_utf8(v)
                .ok()
                .and_then(|s| s.parse::<i16>().ok())
                .ok_or_else(|| invalid("expected decimal operand"))
        };
        let (id, key) = match &cmd.tag {
            [b'J', ..] | b"FCAL" => (number(first), fields.next()),
            b"IF__" | b"IFF_" => {
                let op = fields.next().ok_or_else(|| invalid("missing comparison"))?;
                let rhs = fields.next().ok_or_else(|| invalid("missing rhs"))?;
                let pass = vars.compare(first, op, rhs)?;
                if pass == (cmd.tag == *b"IF__") {
                    return Ok((next, Continue(())));
                }
                (0, fields.next())
            }
            b"GOTS" => {
                if !first.starts_with(b"_") {
                    return Ok((next, Continue(())));
                }
                let digits = first
                    .get(2..5)
                    .filter(|v| v.iter().all(u8::is_ascii_digit))
                    .ok_or_else(|| invalid("invalid selector"))?;
                let index = decimal(digits)? as usize;
                let value = if (600..=700).contains(&index) {
                    vars.special.get(index - 600)
                } else {
                    vars.ordinary.get(index)
                };
                let slot = value
                    .and_then(|&n| usize::try_from(n).ok())
                    .ok_or_else(|| invalid("invalid branch index"))?;
                (0, fields.nth(slot))
            }
            _ => (0, Some(first)),
        };
        let depth = self.0.len();
        let target = self.transfer(ctx, pc.script, cmd, id, key)?;
        let flow = match &cmd.tag {
            b"GOTS" => Continue(()), // 0x662f8 returns to the loop counter
            b"FCAL" if self.0.len() == depth => Continue(()),
            _ => Break(()),
        };
        Ok((target, flow))
    }
}

#[test]
fn cross_script_steps() {
    let a = b"_FCAL(1000);_GOTS(_v600,miss,hit);";
    let b = b"_FRET;";
    let mut row = [32; 32];
    row[..3].copy_from_slice(b"hit");
    row[25..30].copy_from_slice(b"00002");
    let scripts = [
        Script {
            labels: &row,
            len: a.len() as u32,
        },
        Script {
            labels: &[],
            len: b.len() as u32,
        },
    ];
    let ctx = Branch {
        scripts: &scripts,
        ids: &[110, 1000],
        blocked: false,
        condition: 0,
    };
    let vars = Variables {
        ordinary: &mut [],
        special: &mut [1],
    };
    let mut calls = Calls::default();
    let pc = calls
        .step(
            &ctx,
            Pc {
                script: 0,
                offset: 0,
            },
            a,
            &vars,
        )
        .unwrap();
    assert_eq!(
        pc,
        Pc {
            script: 1,
            offset: 0
        }
    );
    let pc = calls.step(&ctx, pc, b, &vars).unwrap();
    assert_eq!(
        pc,
        Pc {
            script: 0,
            offset: 5
        }
    );
    let pc = calls.step(&ctx, pc, a, &vars).unwrap();
    assert_eq!(pc.offset, 12);
    assert_eq!(calls.step(&ctx, pc, a, &vars).unwrap().offset, 2);
    assert!(calls.frames().is_empty());
}

// sub_60CB4 accumulates each term and the running sum as signed halfwords.
pub fn number(field: &[u8]) -> i16 {
    // Addition and multiplication preserve the low halfword at every step.
    wide_number(field) as i16
}

// 0x60dd4 keeps all 32 bits until the consumer scales the result.
pub(crate) fn wide_number(field: &[u8]) -> i32 {
    let (mut sum, mut term, mut sign) = (0i32, 0i32, 1i32);
    for &b in field.iter().take(16) {
        match b {
            b')' | b',' | b';' => break,
            b'+' | b'-' => {
                sum = sum.wrapping_add(sign.wrapping_mul(term));
                term = 0;
                sign = if b == b'-' { -1 } else { 1 };
            }
            b'0'..=b'9' => term = term.wrapping_mul(10).wrapping_add(i32::from(b - b'0')),
            _ => {}
        }
    }
    sum.wrapping_add(sign.wrapping_mul(term))
}

impl Variables<'_> {
    pub(crate) fn assign(&mut self, operands: &[u8]) -> io::Result<()> {
        let args = operands
            .strip_prefix(b"(")
            .ok_or_else(|| invalid("missing WKST operands"))?;
        let mut fields = args
            .split(|&b| b == b')')
            .next()
            .unwrap()
            .split(|&b| b == b',');
        let dst = fields.next().unwrap();
        let src = fields
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("missing WKST value"))?;
        let value = self.value(src)?;
        let index = number(dst);
        let slot = match dst.first() {
            Some(b'G') => self.special.get_mut(index as usize),
            Some(b'_') if (600..=700).contains(&index) => {
                self.special.get_mut((index - 600) as usize)
            }
            Some(b'F' | b'_') => self.ordinary.get_mut(index as usize),
            _ => return Err(invalid("invalid WKST destination")),
        }
        .ok_or_else(|| invalid("WKST destination outside bank"))?;
        *slot = value;
        Ok(())
    }

    fn value(&self, field: &[u8]) -> io::Result<i16> {
        let n = number(field);
        let (bank, index) = match field.first() {
            Some(b'G') => (&*self.special, n),
            Some(b'_') if (600..=700).contains(&n) => (&*self.special, n - 600),
            Some(b'F' | b'_') => (&*self.ordinary, n),
            _ => return Ok(n),
        };
        bank.get(index as usize)
            .copied()
            .ok_or_else(|| invalid("variable outside bank"))
    }
    pub fn compare(&self, left: &[u8], op: &[u8], right: &[u8]) -> io::Result<bool> {
        let (a, b) = (self.value(left)?, self.value(right)?);
        Ok(match op {
            [b'e', ..] => a == b,
            [b'n', ..] => a != b,
            [b'g', b'e', ..] => a >= b,
            [b'g', ..] => a > b,
            [b'l', b'e', ..] => a <= b,
            [b'l', ..] => a < b,
            _ => false,
        })
    }
}

#[test]
fn halfword_arguments() {
    assert_eq!(number(b"32767+1"), i16::MIN);
    assert_eq!(number(b"-2+10-3;99"), 5);
    assert_eq!(number(b"F01x2+4"), 16);
    assert_eq!(number(b"00000000000000012"), 1);
    let v = Variables {
        ordinary: &mut [-1, 3],
        special: &mut [7],
    };
    for (op, expected) in [
        (b"eq", false),
        (b"ne", true),
        (b"gt", false),
        (b"ge", false),
        (b"lt", true),
        (b"le", true),
    ] {
        assert_eq!(v.compare(b"F0", op, b"G0").unwrap(), expected);
    }
    assert!(v.compare(b"_v600", b"eq", b"3+4").unwrap());
    assert!(v.compare(b"_v001", b"ge", b"3").unwrap());
    assert!(v.compare(b"G-1", b"lt", b"0").is_err());
}
#[test]
fn comparison_branch_direction() {
    let mut row = [32; 32];
    row[0] = b'L';
    row[25..30].copy_from_slice(b"00003");
    for (bytes, taken) in [
        (b"_IF__(F0,eq,G0,L);", false),
        (b"_IFF_(F0,eq,G0,L);", true),
        (b"_IF__(F0,ne,G0,L);", true),
        (b"_IFF_(F0,ne,G0,L);", false),
    ] {
        let ctx = Branch {
            scripts: &[Script {
                labels: &row,
                len: bytes.len() as u32,
            }],
            ids: &[110],
            blocked: false,
            condition: 0,
        };
        let vars = Variables {
            ordinary: &mut [7],
            special: &mut [7],
        };
        let pc = Calls::default()
            .step(
                &ctx,
                Pc {
                    script: 0,
                    offset: 0,
                },
                bytes,
                &vars,
            )
            .unwrap();
        assert_eq!(pc.offset, if taken { 3 } else { bytes.len() as u32 });
    }
}

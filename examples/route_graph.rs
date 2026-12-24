//! Static branch audit for ULJM-05889. No VM, save data or media execution.
use shinki_emu_hunex_ps::{Catalog, scene, script};
use knife_core::format::mzp::Mzp;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::PathBuf,
};

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn main() -> io::Result<()> {
    let [root, archive, elf]: [PathBuf; 3] = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| invalid("expected USRDIR, plaintext ALLPAC.MRG and matching ELF"))?;
    let catalog = Catalog::open(&root)?;
    let mut file = File::open(archive)?;
    let mut exe = File::open(elf)?;
    let mut table = [0; 640];
    exe.seek(SeekFrom::Start(0x247f98))?;
    exe.read_exact(&mut table)?;
    let ids = script::script_ids(&table)?;
    let read = |index, file: &mut File| {
        let member = catalog
            .all
            .get(index)
            .ok_or_else(|| invalid("missing member"))?;
        scene::read_scene(member, file)
    };
    let adr = catalog
        .lookup_05889(b"scr_adr.mrg")
        .ok_or_else(|| invalid("missing label table"))?;
    let member = catalog
        .all
        .get(adr)
        .ok_or_else(|| invalid("missing label member"))?;
    let mut data =
        vec![0; usize::try_from(member.length).map_err(|_| invalid("oversized label table"))?];
    member.reader(&mut file)?.read_exact(&mut data)?;
    let labels = Mzp::new(&data).map_err(|_| invalid("invalid label archive"))?;
    let mut scenes = BTreeMap::new();
    for (i, &id) in ids.iter().enumerate() {
        let index = catalog
            .script_member(&ids, id)
            .filter(|&n| n == 22 + i)
            .ok_or_else(|| invalid("inconsistent scene mapping"))?;
        scenes.insert(
            id,
            (read(index, &mut file)?, labels.get(i).unwrap_or_default()),
        );
    }
    let mut graph = BTreeMap::new();
    for (&id, (bytes, _)) in &scenes {
        let section = match id {
            8000 => "test",
            9500.. => "9500+",
            _ => "story",
        };
        let target = |dest, key: Option<&[u8]>| -> io::Result<At> {
            let (body, rows) = scenes.get(&dest).ok_or_else(|| invalid("unknown scene"))?;
            let off = match key {
                Some(name) => script::label(rows, name, body.len() as u32)? as usize,
                None => 0,
            };
            if off >= body.len() || (off != 0 && body[off - 1] != b';') {
                return Err(invalid("branch outside record boundary"));
            }
            Ok((dest, off))
        };
        let mut next = 0;
        for record in bytes.split_inclusive(|&b| b == b';') {
            let pc = next;
            next += record.len();
            let Some(cmd) = script::scan(record, 0)? else {
                continue;
            };
            let fields = || -> io::Result<_> {
                let args = cmd
                    .operands
                    .strip_prefix(b"(")
                    .ok_or_else(|| invalid("missing fields"))?;
                Ok(args
                    .split(|&b| b == b')')
                    .next()
                    .unwrap()
                    .split(|&b| b == b','))
            };
            let op = match &cmd.tag {
                b"JUMP" => {
                    let mut args = fields()?;
                    Op::Goto(target(script::number(args.next().unwrap()), args.next())?)
                }
                b"GOTO" => Op::Goto(target(id, fields()?.next())?),
                b"GOTS" => {
                    let mut args = fields()?;
                    let selector = variable(args.next().unwrap())?;
                    let edges = args
                        .map(|key| target(id, Some(key)))
                        .collect::<io::Result<_>>()?;
                    Op::Switch(selector, edges)
                }
                b"IF__" | b"IFF_" => {
                    let mut args = fields()?;
                    let var = variable(args.next().unwrap())?;
                    let equal = match args.next() {
                        Some(b"eq") => true,
                        Some(b"ne") => false,
                        _ => return Err(invalid("unsupported comparison")),
                    };
                    let rhs = constant(args.next())?;
                    let key = args
                        .next()
                        .ok_or_else(|| invalid("missing conditional target"))?;
                    // IF__ falls through on true; IFF_ jumps on true.
                    let jump_on_equal = equal == (cmd.tag == *b"IFF_");
                    Op::Branch(var, rhs, jump_on_equal, target(id, Some(key))?)
                }
                b"WKST" => {
                    let mut args = fields()?;
                    Op::Set(variable(args.next().unwrap())?, constant(args.next())?)
                }
                b"SELR" | b"SELD" => match cmd.media()? {
                    Some(scene::Event::RegisterChoice { value, .. }) => Op::Row(value),
                    Some(scene::Event::ShowChoices {
                        destination: Some((b'F', n)),
                        history,
                    }) => Op::Choose(format!("F{n:03}"), history),
                    _ => return Err(invalid("unsupported choice destination")),
                },
                b"RTM_" => Op::Return,
                b"FCAL" | b"FRET" | b"IFJP" | b"RTMN" | [b'J', ..] => {
                    return Err(invalid("unsupported transfer"));
                }
                _ => continue,
            };
            println!("{section} {id}:{pc} {op:?}");
            graph.insert((id, pc), op);
        }
    }
    println!(
        "static entry=110:0 unblocked; Branch(var,rhs,jump_on_equal,target); inputs=SELD scene:pc/one-based-row; not playthroughs"
    );
    let mut report = Report::default();
    report.walk(&graph, (110, 0), Path::default(), &mut BTreeSet::new())?;
    for (&at, op) in &graph {
        if at.0 == 8000 || at.0 >= 9500 {
            continue;
        }
        match op {
            Op::Branch(..) => {
                let sides = report.sides.get(&at);
                for side in ["jump", "fallthrough"] {
                    let feasible = sides.is_some_and(|seen| seen.contains(side));
                    println!("branch {at:?} {side} feasible={feasible}");
                }
            }
            Op::Return => {
                let inputs = report.clean.get(&at);
                println!(
                    "RTM_ {at:?} zero-entry candidates={}",
                    inputs.map_or(0, BTreeSet::len)
                );
                for input in inputs.into_iter().flatten() {
                    println!("  {input}");
                }
            }
            _ => {}
        }
    }
    // Different flag checks often leave the candidate inputs identical.
    let mut groups = BTreeMap::new();
    for ((at, requires, writes), inputs) in report.paths {
        let id = groups.len() + 1;
        let group = groups.entry(inputs).or_insert(id);
        println!("RTM_ {at:?} entry=[{requires}] WKST-G=[{writes}] input-group={group}");
    }
    for (inputs, group) in groups {
        println!("input-group={group} candidates={}", inputs.len());
        for input in inputs {
            println!("  {input}");
        }
    }
    Ok(())
}

type At = (i16, usize);

#[derive(Debug)]
enum Op {
    Goto(At),
    Switch(String, Vec<At>),
    Branch(String, i16, bool, At),
    Set(String, i16),
    Row(i16),
    Choose(String, i16),
    Return,
}

fn constant(field: Option<&[u8]>) -> io::Result<i16> {
    let bytes = field
        .filter(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit))
        .ok_or_else(|| invalid("expected numeric literal"))?;
    Ok(script::number(bytes))
}

fn variable(field: &[u8]) -> io::Result<String> {
    match field {
        [bank @ (b'F' | b'G'), digits @ ..] => Ok(format!(
            "{}{:03}",
            char::from(*bank),
            constant(Some(digits))?
        )),
        [b'_', b'D', digits @ ..] if digits.len() == 3 => {
            let n = constant(Some(digits))?;
            Ok(if (600..=700).contains(&n) {
                format!("G{:03}", n - 600)
            } else {
                format!("F{n:03}")
            })
        }
        _ => Err(invalid("unsupported variable")),
    }
}

#[derive(Clone, Default)]
struct Path<'a> {
    values: BTreeMap<&'a str, i16>,
    entry: BTreeMap<&'a str, (i16, bool)>,
    rows: Vec<i16>,
    inputs: Vec<String>,
}

#[derive(Default)]
struct Report {
    paths: BTreeMap<(At, String, String), BTreeSet<String>>,
    clean: BTreeMap<At, BTreeSet<String>>,
    sides: BTreeMap<At, BTreeSet<&'static str>>,
}

impl Report {
    fn walk<'a>(
        &mut self,
        graph: &'a BTreeMap<At, Op>,
        start: At,
        mut path: Path<'a>,
        stack: &mut BTreeSet<At>,
    ) -> io::Result<()> {
        let (&at, op) = graph
            .range(start..=(start.0, usize::MAX))
            .next()
            .ok_or_else(|| invalid(&format!("no transfer after {start:?}")))?;
        if at.0 == 8000 || at.0 >= 9500 {
            println!(
                "excluded destination={start:?} entry(var: (rhs, equal))={:?}",
                path.entry
            );
            return Ok(());
        }
        if !stack.insert(at) {
            return Err(invalid(&format!("story cycle at {at:?}")));
        }
        let next = (at.0, at.1 + 1);
        match op {
            Op::Goto(dest) => self.walk(graph, *dest, path, stack)?,
            Op::Switch(var, targets) => {
                let dest = path
                    .values
                    .get(var.as_str())
                    .and_then(|&n| targets.get(n as usize))
                    .ok_or_else(|| invalid("unknown selector or missing switch target"))?;
                self.walk(graph, *dest, path, stack)?;
            }
            Op::Set(var, n) => {
                path.values.insert(var, *n);
                self.walk(graph, next, path, stack)?;
            }
            Op::Row(value) => {
                path.rows.push(*value);
                self.walk(graph, next, path, stack)?;
            }
            Op::Choose(var, history) => {
                if !(1..=8).contains(&path.rows.len()) {
                    return Err(invalid("invalid choice count"));
                }
                let rows = std::mem::take(&mut path.rows);
                for (i, value) in rows.into_iter().enumerate() {
                    let mut child = path.clone();
                    child
                        .inputs
                        .push(format!("{}:{}/{}(h{history})", at.0, at.1, i + 1));
                    child.values.insert(var, value);
                    self.walk(graph, next, child, stack)?;
                }
            }
            Op::Branch(var, rhs, jump_on_equal, dest) => {
                let var = var.as_str();
                let known = if let Some(value) = path.values.get(var) {
                    Some(value == rhs)
                } else if let Some((prior, equal)) = path.entry.get(var) {
                    if prior != rhs {
                        return Err(invalid("multiple thresholds for entry variable"));
                    }
                    Some(*equal)
                } else {
                    None
                };
                for equal in [false, true] {
                    if known.is_some_and(|v| v != equal) {
                        continue;
                    }
                    let mut child = path.clone();
                    if known.is_none() {
                        child.entry.insert(var, (*rhs, equal));
                    }
                    let jump = equal == *jump_on_equal;
                    self.sides.entry(at).or_default().insert(if jump {
                        "jump"
                    } else {
                        "fallthrough"
                    });
                    self.walk(graph, if jump { *dest } else { next }, child, stack)?;
                }
            }
            Op::Return => {
                let inputs = path.inputs.join(" ");
                if path.entry.values().all(|&(n, eq)| (n == 0) == eq) {
                    self.clean.entry(at).or_default().insert(inputs.clone());
                }
                let requires = path
                    .entry
                    .iter()
                    .map(|(v, (n, eq))| format!("{v}{}{n}", if *eq { "=" } else { "!=" }))
                    .collect::<Vec<_>>()
                    .join(",");
                let writes = path
                    .values
                    .iter()
                    .filter(|(v, _)| v.starts_with('G'))
                    .map(|(v, n)| format!("{v}={n}"))
                    .collect::<Vec<_>>()
                    .join(",");
                self.paths
                    .entry((at, requires, writes))
                    .or_default()
                    .insert(inputs);
            }
        }
        stack.remove(&at);
        Ok(())
    }
}

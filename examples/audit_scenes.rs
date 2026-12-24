//! Static ULJM-05889 audit. Supports plaintext or encrypted ALLPAC.MRG; no VM execution.
use shinki_emu_hunex_ps::{
    Catalog,
    allpac::{AllpacArchive, AllpacCipher},
    scene, script,
};
use knife_core::format::mzp::Mzp;
use std::{
    collections::BTreeMap,
    fs,
    io,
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
        .map_err(|_| invalid("expected USRDIR, ALLPAC.MRG and matching ELF"))?;
    let catalog = Catalog::open(&root)?;
    let elf_bytes = fs::read(&elf)?;
    let table = elf_bytes
        .get(0x247f98..0x247f98 + 640)
        .ok_or_else(|| invalid("short ELF script table"))?;
    let ids = script::script_ids(table)?;
    if ids.len() != 55 {
        return Err(invalid("unexpected scene count"));
    }
    let cipher = AllpacCipher::from_uljm05889_elf(&elf_bytes)?;
    let mut file = AllpacArchive::open_with_cipher(&root, &archive, &catalog, cipher)?;
    let adr = catalog
        .lookup_05889(b"scr_adr.mrg")
        .ok_or_else(|| invalid("missing label table"))?;
    let data = file.read_member(&catalog, adr, 16 << 20)?;
    let labels = Mzp::new(&data).map_err(|_| invalid("invalid label archive"))?;
    let mut totals = BTreeMap::<[u8; 4], u32>::new();
    let (mut records, mut bytes, mut edges, mut failures) = (0u64, 0usize, 0usize, 0usize);
    let mut scenes = Vec::with_capacity(ids.len());
    for (i, &id) in ids.iter().enumerate() {
        let ordinal = catalog
            .script_member(&ids, id)
            .filter(|&n| n == 22 + i)
            .ok_or_else(|| invalid("inconsistent scene mapping"))?;
        let raw = file.read_member(&catalog, ordinal, 16 << 20)?;
        scenes.push(scene::decode_scene(&raw)?);
    }
    for (i, (&id, s)) in ids.iter().zip(&scenes).enumerate() {
        let report = script::inventory(s).map_err(|e| invalid(&format!("script={id}: {e}")))?;
        records += u64::from(report.records);
        bytes += s.len();
        for (mut tag, count) in report.counts {
            if tag[0] == b'Z' {
                tag[2..].fill(b'_');
            }
            *totals.entry(tag).or_default() += count;
        }
        let (first_pc, first) = report.first.unwrap();
        let (last_pc, last) = report.last.unwrap();
        println!(
            "scene={id} records={} first={}:{} last={}:{}",
            report.records,
            first_pc,
            String::from_utf8_lossy(&first),
            last_pc,
            String::from_utf8_lossy(&last)
        );
        let mut pc = 0;
        for record in s.split_inclusive(|&b| b == b';') {
            let at = pc;
            pc += record.len();
            let Some(cmd) = script::scan(record, 0)? else {
                continue;
            };
            if cmd.tag[0] == b'Z' {
                cmd.media()
                    .map_err(|e| invalid(&format!("script={id} pc={at}: {e}")))?
                    .ok_or_else(|| invalid("unknown Z command"))?;
            }
            if !matches!(&cmd.tag, b"GOTO" | b"GOTS" | b"IF__" | b"IFF_" | b"JUMP") {
                continue;
            }
            let args = cmd
                .operands
                .strip_prefix(b"(")
                .ok_or_else(|| invalid("missing branch fields"))?;
            let mut fields = args
                .split(|&b| b == b')')
                .next()
                .unwrap()
                .split(|&b| b == b',');
            let mut check = |index: usize, target: Option<&[u8]>| {
                edges += 1;
                let scene = &scenes[index];
                let rows = labels.get(index).unwrap_or_default();
                let resolved =
                    target.and_then(|key| script::label(rows, key, scene.len() as u32).ok());
                if !resolved.is_some_and(|off| off == 0 || scene[off as usize - 1] == b';') {
                    failures += 1;
                    eprintln!(
                        "script={id} pc={at} command={} target={resolved:?} not at record boundary",
                        String::from_utf8_lossy(&cmd.tag)
                    );
                }
            };
            match &cmd.tag {
                b"GOTO" => check(i, fields.next()),
                b"GOTS" => {
                    fields.next();
                    let mut choices = 0;
                    for key in fields {
                        check(i, Some(key));
                        choices += 1;
                    }
                    if choices == 0 {
                        check(i, None);
                    }
                    println!("selection script={id} pc={at} targets={choices}");
                }
                b"IF__" | b"IFF_" => check(i, fields.nth(3)),
                b"JUMP" => {
                    let dest = script::number(fields.next().unwrap());
                    if let Some(index) = ids.iter().position(|&entry| entry == dest) {
                        if let Some(key) = fields.next() {
                            check(index, Some(key));
                        } else {
                            edges += 1;
                        }
                    } else {
                        edges += 1;
                        failures += 1;
                        eprintln!("unverified jump script={id} pc={at} dest={dest}");
                    }
                    println!("jump script={id} pc={at} dest={dest}");
                }
                _ => unreachable!(),
            }
        }
    }
    println!(
        "bytes={bytes} records={records} families={} edges={edges} unresolved={failures}",
        totals.len()
    );
    for (tag, n) in totals {
        println!("{} {n}", String::from_utf8_lossy(&tag));
    }
    if failures > 0 {
        return Err(invalid("unresolved static branch targets"));
    }
    Ok(())
}

use shinki_emu_hunex_ps::{Catalog, names::NameIndex};
use std::{collections::BTreeMap, io, path::PathBuf};
fn main() -> io::Result<()> {
    let u = PathBuf::from(std::env::args_os().nth(1).expect("expected USRDIR"));
    let c = Catalog::open(&u)?;
    let idx = c.name_index();
    println!(
        "allpac records={} distinct={}",
        c.names.len(),
        idx.distinct()
    );
    let mut groups = BTreeMap::new();
    for name in &c.names {
        let Some(stem) = name.strip_suffix(b".MZX") else {
            continue;
        };
        let group: &[u8] = if let Some((family, _)) = stem
            .windows(6)
            .position(|x| x == b"_ROUTE")
            .map(|p| stem.split_at(p))
        {
            family
        } else if stem.starts_with(b"REP") {
            b"REP"
        } else if stem.starts_with(b"SC") {
            b"SC"
        } else {
            b"other"
        };
        *groups.entry(group).or_insert(0usize) += 1;
    }
    for (group, n) in groups {
        println!("MZX {} {n}", String::from_utf8_lossy(group))
    }
    for (bank, v) in c.voice_labels(&u)?.iter().enumerate() {
        let labels = NameIndex::build(v.iter().map(|x| x.as_slice()));
        println!(
            "voice bank {bank} records={} distinct={}",
            v.len(),
            labels.distinct()
        );
    }
    Ok(())
}

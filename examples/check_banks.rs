use shinki_emu_hunex_ps::{Catalog, banks, parts};
use roukaku_legacy_media::cri;
use std::{fs, io, path::PathBuf, sync::atomic::AtomicBool};
fn main() -> io::Result<()> {
    let u = PathBuf::from(std::env::args_os().nth(1).expect("expected USRDIR"));
    let c = Catalog::open(&u)?;
    for (name, v) in [("allpac", c.all), ("parts", c.parts)] {
        println!(
            "{}: {} entries, {} bytes, {} padding",
            name,
            v.len(),
            v.iter().map(|m| m.length).sum::<u64>(),
            v.iter().map(|m| m.allocated - m.length).sum::<u64>()
        );
    }
    let d = fs::read(u.join("se.acx"))?;
    let labels = fs::read(u.join("se_nam.mrg"))?;
    let cancel = AtomicBool::new(false);
    let mut frames = 0;
    let bank = banks::acx(&d)?;
    for m in &bank {
        let range = m.offset as usize..(m.offset + m.length) as usize;
        let cri::Audio::Pcm { frames: f, .. } = cri::decode(&d[range], &cancel)? else {
            return Err(io::Error::other("expected PCM"));
        };
        frames += f.len();
    }
    println!("SE: {} clips, {} frames", bank.len(), frames);
    for i in 0..4 {
        let names = banks::labels(&labels, i)?;
        println!(
            "labels {i}: {} slots, last empty={}",
            names.len(),
            names.last().is_some_and(|n| n.is_empty())
        );
    }
    for entry in fs::read_dir(&u)? {
        let p = entry?.path();
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mrg"))
            && p.file_stem().unwrap_or_default().len() == 4
        {
            let images = parts::parts(&fs::read(&p)?)?;
            println!("{:?}: {} pages", p.file_name(), images.len());
        }
    }
    Ok(())
}

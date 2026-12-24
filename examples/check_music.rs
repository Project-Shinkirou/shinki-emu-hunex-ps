use shinki_emu_hunex_ps::{Catalog, music::MusicTiming};
use std::{fs::File, io, path::PathBuf};
fn main() -> io::Result<()> {
    let u = PathBuf::from(std::env::args_os().nth(1).expect("expected USRDIR"));
    let c = Catalog::open(&u)?;
    let mut f = File::open(u.join("bgm.afs"))?;
    let mut full = 0;
    for (id, m) in c.music.iter().enumerate() {
        let timing = MusicTiming::parse(&m.read(&mut f, 32 << 20)?)?;
        if timing.loop_region == (0..timing.samples) {
            full += 1
        } else {
            println!("{id}: {timing:?}")
        }
    }
    println!("{} tracks, {full} full loops", c.music.len());
    Ok(())
}

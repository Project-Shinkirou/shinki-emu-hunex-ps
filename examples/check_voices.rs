use shinki_emu_hunex_ps::{Catalog, voice_wave};
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
};
fn main() -> io::Result<()> {
    let u = PathBuf::from(std::env::args_os().nth(1).expect("expected USRDIR"));
    let c = Catalog::open(&u)?;
    let mut errors = 0;
    for (name, entries) in ["voice.mrg", "voice2.mrg"].iter().zip(&c.voices) {
        let mut f = File::open(u.join(name))?;
        let mut data = Vec::new();
        for (i, m) in entries.iter().enumerate() {
            data.clear();
            m.reader(&mut f)?.read_to_end(&mut data)?;
            if let Err(e) = voice_wave(&data) {
                if errors < 5 {
                    eprintln!("{name} {i}: {e}")
                }
                errors += 1;
            }
        }
        println!("{name}: {} checked", entries.len());
    }
    if errors != 0 {
        return Err(io::Error::other(format!("{errors} invalid entries")));
    }
    Ok(())
}

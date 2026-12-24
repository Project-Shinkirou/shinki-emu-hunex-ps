use shinki_emu_hunex_ps::{Catalog, parts};
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
};
fn main() -> io::Result<()> {
    let u = PathBuf::from(std::env::args_os().nth(1).expect("expected USRDIR"));
    let c = Catalog::open(&u)?;
    let mut f = File::open(u.join("parts.mrg"))?;
    for (i, m) in c.parts.iter().enumerate() {
        let mut data = Vec::new();
        m.reader(&mut f)?.read_to_end(&mut data)?;
        for s in parts::parts(&data)? {
            println!("{i}: {}x{} {} bytes", s.width, s.height, s.pixels.len());
        }
    }
    Ok(())
}

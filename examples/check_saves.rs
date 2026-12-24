fn main() -> std::io::Result<()> {
    for root in std::env::args_os().skip(1) {
        for entry in std::fs::read_dir(root)? {
            let e = entry?;
            if !e.file_type()?.is_dir() {
                continue;
            }
            let d = std::fs::read(e.path().join("PARAM.SFO"))?;
            let name = shinki_emu_hunex_ps::save_meta::save_directory(&d)?;
            if e.file_name() != name {
                return Err(std::io::Error::other("directory label mismatch"));
            }
            println!("{name}: directory verified");
        }
    }
    Ok(())
}

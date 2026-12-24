use shinki_emu_hunex_ps::{
    Catalog,
    allpac::{AllpacArchive, AllpacSpec},
};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

fn usage() -> io::Error {
    io::Error::new(
        ErrorKind::InvalidInput,
        "usage:\n  hunex-ps <PSP root> [key.toml]\n  hunex-ps extract-key <ULJM05889 ELF> <output key.toml> [--force]",
    )
}

fn extract_key(elf_path: &Path, out_path: &Path, force: bool) -> io::Result<()> {
    if out_path.exists() && !force {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "refusing to overwrite existing key.toml (pass --force to replace)",
        ));
    }
    let elf = fs::read(elf_path)?;
    let spec = AllpacSpec::from_uljm05889_elf(&elf)?;
    let toml = spec.to_key_toml();
    // Verify canonical round-trip before writing.
    if AllpacSpec::from_key_toml(&toml)? != spec {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "extracted key.toml failed round-trip check",
        ));
    }
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut file = if force {
        fs::File::create(out_path)?
    } else {
        fs::File::create_new(out_path)?
    };
    file.write_all(toml.as_bytes())?;
    file.flush()?;
    println!("wrote {}", out_path.display());
    Ok(())
}

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().ok_or_else(usage)?;
    if first == "extract-key" {
        let elf = args.next().map(PathBuf::from).ok_or_else(usage)?;
        let out = args.next().map(PathBuf::from).ok_or_else(usage)?;
        let force = match args.next() {
            None => false,
            Some(flag) if flag == "--force" => true,
            Some(_) => return Err(usage()),
        };
        if args.next().is_some() {
            return Err(usage());
        }
        return extract_key(&elf, &out, force);
    }

    let root = PathBuf::from(first);
    let key_file = args.next().map(PathBuf::from);
    if args.next().is_some() {
        return Err(usage());
    }
    let c = Catalog::open(&root)?;
    let usrdir = shinki_emu_formats::psp::usrdir(&root, |p| {
        p.join("allpac.hed").is_file() && p.join("parts.hed").is_file()
    })
    .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing PSP resource tables"))?;
    let mut install = usrdir.join("INSDIR");
    if !install.exists() && usrdir.ends_with("USRDIR") {
        install = usrdir
            .parent()
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing game root"))?
            .join("INSDIR");
    }
    let mode = match AllpacArchive::open(
        &root,
        &usrdir,
        &install.join("ALLPAC.MRG"),
        &c,
        key_file.as_deref(),
    ) {
        Ok(archive) if archive.is_encrypted() => "encrypted (key.toml verified)",
        Ok(_) => "plaintext",
        Err(_) => "encrypted (missing or invalid key.toml)",
    };
    println!(
        "all={} parts={} voice={} voice2={} bgm={} vse={} allpac={mode}",
        c.all.len(),
        c.parts.len(),
        c.voices[0].len(),
        c.voices[1].len(),
        c.music.len(),
        c.effects.len()
    );
    Ok(())
}

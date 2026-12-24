fn main() -> std::io::Result<()> {
    let root = std::env::args_os()
        .nth(1)
        .expect("expected extracted PSP root");
    let c = shinki_emu_hunex_ps::Catalog::open(root.as_ref())?;
    println!(
        "all={} parts={} voice={} voice2={} bgm={} vse={}",
        c.all.len(),
        c.parts.len(),
        c.voices[0].len(),
        c.voices[1].len(),
        c.music.len(),
        c.effects.len()
    );
    Ok(())
}

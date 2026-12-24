use shinki_emu_hunex_ps::Catalog;
use roukaku_legacy_media::{cri, psmf};
use shinki_emu_playback::ffmpeg::{Input, Output, decode};
use std::{
    fs::{self, File},
    io,
    path::PathBuf,
    sync::atomic::AtomicBool,
};
fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let u = PathBuf::from(args.next().expect("expected USRDIR"));
    let exe = PathBuf::from(args.next().expect("absolute FFmpeg path"));
    let c = Catalog::open(&u)?;
    let cancel = AtomicBool::new(false);
    let mut effects = File::open(u.join("vse.afs"))?;
    let mut total = 0;
    for m in &c.effects {
        let data = m.read(&mut effects, 16 << 20)?;
        let cri::Audio::Pcm { frames, .. } = cri::decode(&data, &cancel)? else {
            return Err(io::Error::other("non-PCM result"));
        };
        if frames.is_empty() {
            return Err(io::Error::other("empty effect"));
        }
        total += frames.len();
    }
    println!("{} effects, {total} PCM frames", c.effects.len());
    let mut music = File::open(u.join("bgm.afs"))?;
    for m in &c.music {
        let data = m.read(&mut music, 32 << 20)?;
        if !data.starts_with(b"RIFF") || data.get(8..12) != Some(b"WAVE") {
            return Err(io::Error::other("unexpected music type"));
        }
    }
    println!("{} WAVE headers", c.music.len());
    for entry in fs::read_dir(u.join("MOVIE"))? {
        let p = entry?.path();
        if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("pmf")) {
            continue;
        }
        let s = psmf::split(&fs::read(&p)?, &cancel)?;
        let count = |kind, bytes: &[u8], output| {
            decode(&exe, kind, bytes, output, &cancel, |r| {
                io::copy(r, &mut io::sink())
            })
        };
        let (w, h) = shinki_emu_formats::psp::SCREEN_SIZE;
        let video = count(
            Input::H264,
            &s.avc,
            Output::Rgba {
                width: w,
                height: h,
            },
        )?;
        let audio = if s.oma.is_empty() {
            0
        } else {
            count(Input::Oma, &s.oma, Output::Stereo16 { rate: 44100 })?
        };
        if video == 0 || video % (w * h * 4) as u64 != 0 || audio % 4 != 0 {
            return Err(io::Error::other("incomplete media output"));
        }
        println!(
            "{:?}: {} frames, {} audio frames",
            p.file_name(),
            video / (w * h * 4) as u64,
            audio / 4
        );
    }
    Ok(())
}

use crate::{Catalog, allpac::AllpacArchive, images::Images, invalid, scene, script};
use knife_core::format::mzp::Mzp;
use shinki_emu_formats::psp;
use std::{
    io,
    path::{Path, PathBuf},
};

// ULJM05889 script index table at 0x247e98. Do not derive dispatch IDs from names.
pub const IDS: [i16; 55] = [
    110, 1000, 1010, 2000, 2010, 2020, 2030, 2040, 3000, 3010, 3020, 3030, 3040, 4000, 4010, 4020,
    4030, 4050, 4060, 4070, 5000, 5010, 5020, 5030, 5040, 5050, 6000, 6010, 6020, 6030, 6040, 6050,
    6060, 6070, 7000, 7010, 7020, 7030, 7040, 7050, 7060, 7070, 8000, 9500, 9501, 9502, 9503, 9504,
    9505, 9506, 9507, 9508, 9509, 9510, 9511,
];

pub struct Game {
    pub root: PathBuf,
    pub(crate) game_dir: PathBuf,
    pub catalog: Catalog,
    pub archive: AllpacArchive,
    pub scenes: Vec<Vec<u8>>,
    pub labels: Vec<u8>,
    pub backgrounds: Vec<u8>,
}
impl Game {
    pub fn load(path: &Path, cancelled: impl Fn() -> bool) -> io::Result<Self> {
        Self::load_with_key(path, None, cancelled)
    }

    pub fn load_with_key(
        path: &Path,
        key_file: Option<&Path>,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<Self> {
        let root = psp::usrdir(path, |p| {
            p.join("allpac.hed").is_file() && p.join("parts.hed").is_file()
        })
        .ok_or_else(|| invalid("missing PSP resource tables"))?;
        let catalog = Catalog::open(&root)?;
        let mut install = root.join("INSDIR");
        if !install.exists() && root.ends_with("USRDIR") {
            install = root
                .parent()
                .ok_or_else(|| invalid("missing game root"))?
                .join("INSDIR");
        }
        let mut archive = AllpacArchive::open(
            path,
            &root,
            &install.join("ALLPAC.MRG"),
            &catalog,
            key_file,
        )?;
        let get = |name: &[u8]| {
            catalog
                .lookup_05889(name)
                .ok_or_else(|| invalid("missing script marker"))
        };
        let top = get(b"SCR_TOP.MZP")?;
        let adr = get(b"SCR_ADR.MRG")?;
        let nam = get(b"SCR.NAM")?;
        if nam + 1 != adr || adr + 1 != top || catalog.all[adr].length > 1 << 20 {
            return Err(invalid("unexpected SCR layout"));
        }
        let labels = archive.read_member(&catalog, adr, 1 << 20)?;
        let table = Mzp::new(&labels).map_err(|_| invalid("invalid SCR_ADR.MRG"))?;
        if table.len() != 43 {
            return Err(invalid("unsupported label directory"));
        }
        let mut scenes = Vec::with_capacity(IDS.len());
        let mut total = 0;
        for (index, &id) in IDS.iter().enumerate() {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let ordinal = top + 1 + index;
            if catalog.script_member(&IDS, id) != Some(ordinal) {
                return Err(invalid("inconsistent scene index"));
            }
            let raw = archive.read_member(&catalog, ordinal, 16 << 20)?;
            let bytes = scene::decode_scene(&raw)?;
            total += bytes.len();
            if total > 64 << 20 {
                return Err(invalid("oversized scene set"));
            }
            let first = script::scan(&bytes, 0)?.ok_or_else(|| invalid("missing first record"))?;
            if !first.tag.starts_with(b"ZZ") || !bytes.ends_with(b";") {
                return Err(invalid("invalid scene envelope"));
            }
            first.media()?;
            if let Some(rows) = table.get(index) {
                for row in rows
                    .chunks_exact(32)
                    .take_while(|row| !matches!(row[0], 0 | 0xff))
                {
                    let key = row[..20].split(|&b| b <= 32).next().unwrap();
                    let pc = script::label(rows, key, bytes.len() as u32)?;
                    if (pc != 0 && bytes[pc as usize - 1] != b';')
                        || script::scan(&bytes, pc)?.is_none()
                    {
                        return Err(invalid("label outside command boundary"));
                    }
                }
            }
            scenes.push(bytes);
        }
        let images = Images::new(&catalog)?;
        let mut backgrounds = vec![0; 909 * 32];
        for (i, row) in backgrounds.chunks_exact_mut(32).enumerate() {
            let name = &catalog.names[images.background_member(i as i16)?];
            let stem = name.split(|&b| b == b'.').next().unwrap();
            if stem.is_empty() || stem.len() >= row.len() {
                return Err(invalid("invalid BG table"));
            }
            row[..stem.len()].copy_from_slice(stem);
        }
        Ok(Self {
            root,
            game_dir: path.to_owned(),
            catalog,
            archive,
            scenes,
            labels,
            backgrounds,
        })
    }
    pub fn scripts(&self) -> io::Result<Vec<script::Script<'_>>> {
        let table = Mzp::new(&self.labels).map_err(|_| invalid("invalid labels"))?;
        Ok(self
            .scenes
            .iter()
            .enumerate()
            .map(|(i, s)| script::Script {
                labels: table.get(i).unwrap_or_default(),
                len: s.len() as u32,
            })
            .collect())
    }
}

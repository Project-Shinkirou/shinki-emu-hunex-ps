use crate::{Catalog, Member, invalid, table};
use knife_core::format::{mzp, mzx};
use shinki_emu_formats::psp;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

pub const KEY_SCHEMA: &str = "shinki.emu.hunex-ps.keys.v1";
pub const DEFAULT_KEY_FILES: [&str; 2] = ["key.toml", "hunex-ps.key.toml"];

const SECTOR_BYTES: usize = 2048;
const AES_HEADER_BYTES: usize = 0x200;
const MAX_MEMBER_BYTES: u64 = 64 << 20;
const MAX_KEY_FILE_BYTES: u64 = 16 * 1024;

/// Transformation parameters for ULJM-05889 `ALLPAC.MRG` members
/// (`sub_1BE80`, `sub_3E150`, `sub_3E38C`, `sub_3E92C`, `sub_3F0E4`, `sub_3F6A0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllpacSpec {
    pub spcode_sector_start: u16,
    pub spcode_sector_count: u16,
    pub add_const: u32,
    pub mul_const: u32,
    pub aes_key: [u8; 16],
    pub hmac_key: [u8; 20],
    pub sbox: [u8; 256],
    pub inv_sbox: [u8; 256],
}

impl AllpacSpec {
    /// Extract and validate the ULJM-05889 transformation spec directly from a user-supplied
    /// decrypted `EBOOT.BIN` ELF image without embedding proprietary key material in source.
    pub fn from_uljm05889_elf(elf: &[u8]) -> io::Result<Self> {
        let layout = ElfSegments::parse(elf)?;

        let read_u32 = |va: u32| -> io::Result<u32> {
            let off = layout.vaddr_to_offset(va, 4)?;
            Ok(u32::from_le_bytes(elf[off..off + 4].try_into().unwrap()))
        };

        // 0x1beb0: addiu $a2, $zero, <spcode_sector_start>
        // 0x1beb4: addiu $a3, $zero, <spcode_sector_count>
        let ins_start = read_u32(0x1beb0)?;
        let ins_count = read_u32(0x1beb4)?;
        if (ins_start >> 16) != 0x2406 || (ins_count >> 16) != 0x2407 {
            return Err(invalid("unexpected ULJM-05889 spcode load instructions"));
        }
        let spcode_sector_start = (ins_start & 0xffff) as u16;
        let spcode_sector_count = (ins_count & 0xffff) as u16;
        if spcode_sector_count == 0 {
            return Err(invalid("empty spcode sector range"));
        }

        // 0x1bed4: lui $a3, <add_hi>
        // 0x1bed8: addiu $t0, $zero, <mul_const>
        // 0x1bee0: ori $a3, $a3, <add_lo>
        let ins_add_hi = read_u32(0x1bed4)?;
        let ins_mul = read_u32(0x1bed8)?;
        let ins_add_lo = read_u32(0x1bee0)?;
        if (ins_add_hi >> 16) != 0x3c07
            || (ins_mul >> 16) != 0x2408
            || (ins_add_lo >> 16) != 0x34e7
        {
            return Err(invalid("unexpected ULJM-05889 LCG constant instructions"));
        }
        let add_const = ((ins_add_hi & 0xffff) << 16) | (ins_add_lo & 0xffff);
        let mul_const = ins_mul & 0xffff;

        // 0x3ea24 -> 0x3e92c(src = data_base + 0x43a58, len = 16)
        // 0x3ea7c -> 0x3e92c(src = data_base + 0x43a88, len = 20)
        let aes_off = layout.vaddr_to_offset(layout.data_vaddr + 0x43a58, 32)?;
        let hmac_off = layout.vaddr_to_offset(layout.data_vaddr + 0x43a88, 40)?;
        let aes_key: [u8; 16] = decode_obfuscated_hex(&elf[aes_off..aes_off + 32])?
            .try_into()
            .unwrap();
        let hmac_key: [u8; 20] = decode_obfuscated_hex(&elf[hmac_off..hmac_off + 40])?
            .try_into()
            .unwrap();

        // 0x3f6a0: 6 table pointers at VA 0x156de8, decoded sequentially with LCG (0x7d, *0xab + 0x1b).
        let ptrs_off = layout.vaddr_to_offset(0x156de8, 24)?;
        let mut tables = [[0u8; 256]; 6];
        let mut state: u8 = 0x7d;
        for (i, table_out) in tables.iter_mut().enumerate() {
            let rel = u32::from_le_bytes(
                elf[ptrs_off + i * 4..ptrs_off + i * 4 + 4]
                    .try_into()
                    .unwrap(),
            );
            let va = layout
                .data_vaddr
                .checked_add(rel)
                .ok_or_else(|| invalid("AES table pointer overflow"))?;
            let off = layout.vaddr_to_offset(va, 256)?;
            for (dst, &src) in table_out.iter_mut().zip(&elf[off..off + 256]) {
                *dst = src ^ state;
                state = state.wrapping_mul(0xab).wrapping_add(0x1b);
            }
        }

        // Cross-check tables[2..6] against mathematical GF(2^8) InvMixColumns tables.
        let expected_gf = [gf_table(9), gf_table(11), gf_table(13), gf_table(14)];
        if tables[2..6] != expected_gf {
            return Err(invalid("unexpected AES GF(2^8) tables in ELF"));
        }

        let spec = Self {
            spcode_sector_start,
            spcode_sector_count,
            add_const,
            mul_const,
            aes_key,
            hmac_key,
            sbox: tables[0],
            inv_sbox: tables[1],
        };
        validate_bijective_sbox(&spec.sbox, &spec.inv_sbox)?;
        Ok(spec)
    }

    /// Serializes this spec into the canonical private `key.toml` format.
    pub fn to_key_toml(&self) -> String {
        format!(
            "schema = \"{KEY_SCHEMA}\"\n\
             spcode_sector_start = {}\n\
             spcode_sector_count = {}\n\
             add_const = \"{:08x}\"\n\
             mul_const = \"{:08x}\"\n\
             aes_key = \"{}\"\n\
             hmac_key = \"{}\"\n\
             sbox = \"{}\"\n",
            self.spcode_sector_start,
            self.spcode_sector_count,
            self.add_const,
            self.mul_const,
            encode_hex(&self.aes_key),
            encode_hex(&self.hmac_key),
            encode_hex(&self.sbox),
        )
    }

    /// Parses and validates a private `key.toml` document.
    pub fn from_key_toml(text: &str) -> io::Result<Self> {
        let mut schema = None;
        let mut spcode_sector_start = None;
        let mut spcode_sector_count = None;
        let mut add_const = None;
        let mut mul_const = None;
        let mut aes_key = None;
        let mut hmac_key = None;
        let mut sbox = None;

        for raw_line in text.lines() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            let (key, val) = line
                .split_once('=')
                .ok_or_else(|| invalid("malformed key.toml assignment"))?;
            let key = key.trim();
            let val = val.trim();
            match key {
                "schema" => set_once(&mut schema, parse_toml_string(val)?.to_owned())?,
                "spcode_sector_start" => set_once(&mut spcode_sector_start, parse_toml_u16(val)?)?,
                "spcode_sector_count" => set_once(&mut spcode_sector_count, parse_toml_u16(val)?)?,
                "add_const" => set_once(&mut add_const, parse_hex_u32(parse_toml_string(val)?)?)?,
                "mul_const" => set_once(&mut mul_const, parse_hex_u32(parse_toml_string(val)?)?)?,
                "aes_key" => set_once(&mut aes_key, parse_hex_array::<16>(parse_toml_string(val)?)?)?,
                "hmac_key" => set_once(&mut hmac_key, parse_hex_array::<20>(parse_toml_string(val)?)?)?,
                "sbox" => set_once(&mut sbox, parse_hex_array::<256>(parse_toml_string(val)?)?)?,
                _ => return Err(invalid("unknown field in key.toml")),
            }
        }

        if schema.as_deref() != Some(KEY_SCHEMA) {
            return Err(invalid("unsupported key.toml schema"));
        }
        let spcode_sector_start =
            spcode_sector_start.ok_or_else(|| invalid("missing spcode_sector_start in key.toml"))?;
        let spcode_sector_count = spcode_sector_count
            .filter(|&n| n > 0)
            .ok_or_else(|| invalid("missing or zero spcode_sector_count in key.toml"))?;
        let add_const = add_const.ok_or_else(|| invalid("missing add_const in key.toml"))?;
        let mul_const = mul_const.ok_or_else(|| invalid("missing mul_const in key.toml"))?;
        let aes_key = aes_key.ok_or_else(|| invalid("missing aes_key in key.toml"))?;
        let hmac_key = hmac_key.ok_or_else(|| invalid("missing hmac_key in key.toml"))?;
        let sbox = sbox.ok_or_else(|| invalid("missing sbox in key.toml"))?;
        let inv_sbox = derive_inv_sbox(&sbox)?;

        Ok(Self {
            spcode_sector_start,
            spcode_sector_count,
            add_const,
            mul_const,
            aes_key,
            hmac_key,
            sbox,
            inv_sbox,
        })
    }

    /// Reads and validates a bounded `key.toml` file from disk.
    pub fn from_key_file(path: &Path) -> io::Result<Self> {
        let mut buf = Vec::new();
        File::open(path)?
            .take(MAX_KEY_FILE_BYTES + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_KEY_FILE_BYTES {
            return Err(invalid("oversized key.toml"));
        }
        let text = std::str::from_utf8(&buf).map_err(|_| invalid("non-UTF-8 key.toml"))?;
        Self::from_key_toml(text)
    }
}

/// Decryption and HMAC-SHA1 verifier for `ALLPAC.MRG` members.
#[derive(Clone)]
pub struct AllpacCipher {
    spec: AllpacSpec,
    round_keys: [[u8; 16]; 11],
    m9: [u8; 256],
    m11: [u8; 256],
    m13: [u8; 256],
    m14: [u8; 256],
}

impl AllpacCipher {
    pub fn new(spec: AllpacSpec) -> io::Result<Self> {
        validate_bijective_sbox(&spec.sbox, &spec.inv_sbox)?;
        let round_keys = expand_aes128_key(&spec.aes_key, &spec.sbox);
        Ok(Self {
            spec,
            round_keys,
            m9: gf_table(9),
            m11: gf_table(11),
            m13: gf_table(13),
            m14: gf_table(14),
        })
    }

    pub fn from_uljm05889_elf(elf: &[u8]) -> io::Result<Self> {
        Self::new(AllpacSpec::from_uljm05889_elf(elf)?)
    }

    pub fn from_key_file(path: &Path) -> io::Result<Self> {
        Self::new(AllpacSpec::from_key_file(path)?)
    }

    pub fn spec(&self) -> &AllpacSpec {
        &self.spec
    }

    /// Reverses the two-stage `sub_3E38C` (bank mode 1) disk-to-memory transform in place:
    /// 1. Per-sector 32-bit LCG-XOR across all allocated 2048-byte sectors.
    /// 2. Custom-S-box AES-128-ECB decryption of the leading 512 bytes (`0x200`).
    pub fn decrypt_member_in_place(&self, seed: u32, buf: &mut [u8]) -> io::Result<()> {
        if buf.len() < SECTOR_BYTES || !buf.len().is_multiple_of(SECTOR_BYTES) {
            return Err(invalid("ALLPAC buffer must be a positive multiple of 2048 bytes"));
        }
        let mut key = seed;
        for sector in buf.chunks_exact_mut(SECTOR_BYTES) {
            for word in sector.chunks_exact_mut(4) {
                let v = u32::from_le_bytes(word.try_into().unwrap()) ^ key;
                word.copy_from_slice(&v.to_le_bytes());
                key = key.wrapping_add(self.spec.add_const);
            }
            key = key
                .wrapping_mul(self.spec.mul_const)
                .wrapping_add(self.spec.add_const);
        }
        for block in buf[..AES_HEADER_BYTES].chunks_exact_mut(16) {
            let dec = self.decrypt_aes_block(block.try_into().unwrap());
            block.copy_from_slice(&dec);
        }
        Ok(())
    }

    /// Computes HMAC-SHA1 matching `sub_3E71C` (`allpac.cpk` digest verification).
    pub fn hmac_sha1(&self, data: &[u8]) -> [u8; 20] {
        hmac_sha1(&self.spec.hmac_key, data)
    }

    /// Decrypts a sector-aligned member buffer in place and verifies its `allpac.cpk` HMAC-SHA1.
    pub fn decrypt_and_verify(
        &self,
        seed: u32,
        expected_hmac: &[u8; 20],
        buf: &mut [u8],
    ) -> io::Result<()> {
        self.decrypt_member_in_place(seed, buf)?;
        if &self.hmac_sha1(buf) != expected_hmac {
            return Err(invalid("ALLPAC member HMAC mismatch"));
        }
        Ok(())
    }

    fn decrypt_aes_block(&self, block: [u8; 16]) -> [u8; 16] {
        let mut s = [0u8; 16];
        for i in 0..16 {
            s[i] = block[i] ^ self.round_keys[10][i];
        }
        for round in (1..=9).rev() {
            s = inv_shift_sub(&s, &self.spec.inv_sbox);
            for i in 0..16 {
                s[i] ^= self.round_keys[round][i];
            }
            let mut mixed = [0u8; 16];
            for col in 0..4 {
                let i = col * 4;
                let (a0, a1, a2, a3) = (
                    usize::from(s[i]),
                    usize::from(s[i + 1]),
                    usize::from(s[i + 2]),
                    usize::from(s[i + 3]),
                );
                mixed[i] = self.m14[a0] ^ self.m11[a1] ^ self.m13[a2] ^ self.m9[a3];
                mixed[i + 1] = self.m9[a0] ^ self.m14[a1] ^ self.m11[a2] ^ self.m13[a3];
                mixed[i + 2] = self.m13[a0] ^ self.m9[a1] ^ self.m14[a2] ^ self.m11[a3];
                mixed[i + 3] = self.m11[a0] ^ self.m13[a1] ^ self.m9[a2] ^ self.m14[a3];
            }
            s = mixed;
        }
        s = inv_shift_sub(&s, &self.spec.inv_sbox);
        for i in 0..16 {
            s[i] ^= self.round_keys[0][i];
        }
        s
    }
}

/// Per-member `spcode.dat` seed table and `allpac.cpk` HMAC-SHA1 verification table.
pub struct AllpacTables {
    seeds: Vec<u32>,
    digests: Vec<[u8; 20]>,
}

impl AllpacTables {
    pub fn open(root: &Path, spec: &AllpacSpec, member_count: usize) -> io::Result<Self> {
        let u = psp::usrdir(root, |p| {
            p.join("spcode.dat").is_file() && p.join("allpac.cpk").is_file()
        })
        .ok_or_else(|| invalid("missing spcode.dat or allpac.cpk"))?;

        let start = u64::from(spec.spcode_sector_start) * SECTOR_BYTES as u64;
        let byte_len = usize::from(spec.spcode_sector_count) * SECTOR_BYTES;
        let mut spcode = vec![0u8; byte_len];
        let mut f = File::open(u.join("spcode.dat"))?;
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut spcode)?;

        let cpk = table(&u.join("allpac.cpk"))?;
        Self::from_slices(&spcode, &cpk, member_count)
    }

    pub fn from_slices(spcode_slice: &[u8], cpk: &[u8], member_count: usize) -> io::Result<Self> {
        if member_count == 0
            || spcode_slice.len() < member_count * 4
            || cpk.len() != member_count * 20
        {
            return Err(invalid("ALLPAC seed or digest table size mismatch"));
        }
        let seeds = spcode_slice[..member_count * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| u32::from_le_bytes(b))
            .collect();
        let digests = cpk.as_chunks::<20>().0.to_vec();
        Ok(Self { seeds, digests })
    }

    pub fn seed(&self, ordinal: usize) -> Option<u32> {
        self.seeds.get(ordinal).copied()
    }

    pub fn digest(&self, ordinal: usize) -> Option<&[u8; 20]> {
        self.digests.get(ordinal)
    }

    /// Reads an `ALLPAC.MRG` member's allocated sectors, decrypts it, verifies its HMAC-SHA1
    /// against `allpac.cpk`, and returns the logical payload slice (`member.length` bytes).
    pub fn read_member(
        &self,
        cipher: &AllpacCipher,
        ordinal: usize,
        member: &Member,
        archive: &mut File,
    ) -> io::Result<Vec<u8>> {
        let seed = self
            .seed(ordinal)
            .ok_or_else(|| invalid("ALLPAC ordinal out of range"))?;
        let digest = self
            .digest(ordinal)
            .ok_or_else(|| invalid("ALLPAC digest out of range"))?;
        if member.allocated < SECTOR_BYTES as u64
            || !member.allocated.is_multiple_of(SECTOR_BYTES as u64)
            || member.length > member.allocated
            || member.allocated > MAX_MEMBER_BYTES
        {
            return Err(invalid("invalid ALLPAC member bounds"));
        }
        let mut buf = vec![0u8; member.allocated as usize];
        archive.seek(SeekFrom::Start(member.offset))?;
        archive.read_exact(&mut buf)?;
        cipher.decrypt_and_verify(seed, digest, &mut buf)?;
        buf.truncate(member.length as usize);
        Ok(buf)
    }
}

/// Unified `ALLPAC.MRG` reader supporting both plaintext archives and encrypted retail archives
/// decrypted on demand using a user-provided `key.toml` plus `spcode.dat` / `allpac.cpk`.
pub struct AllpacArchive {
    file: File,
    crypto: Option<(Arc<AllpacCipher>, Arc<AllpacTables>)>,
}

impl AllpacArchive {
    /// Opens `ALLPAC.MRG`. If the archive already contains plaintext headers (`SCR_ADR.MRG`
    /// `mrgd00` or leading scene `MZX0`), reads directly without requiring a key file.
    /// Otherwise locates `key.toml` (explicit `key_file` if provided, or default names inside
    /// the game directory) and enables authenticated on-demand decryption.
    pub fn open(
        game_path: &Path,
        usrdir: &Path,
        archive_path: &Path,
        catalog: &Catalog,
        key_file: Option<&Path>,
    ) -> io::Result<Self> {
        let mut file = File::open(archive_path)?;
        if is_plaintext_archive(catalog, &mut file) {
            return Ok(Self { file, crypto: None });
        }
        let resolved_key = resolve_key_file(game_path, usrdir, archive_path, key_file)?;
        let cipher = AllpacCipher::from_key_file(&resolved_key)?;
        Self::from_file_and_cipher(file, usrdir, catalog, cipher)
    }

    /// Opens an encrypted `ALLPAC.MRG` using an already constructed `AllpacCipher`
    /// (for example, derived from a user-supplied ELF in offline audit tools).
    pub fn open_with_cipher(
        usrdir: &Path,
        archive_path: &Path,
        catalog: &Catalog,
        cipher: AllpacCipher,
    ) -> io::Result<Self> {
        let mut file = File::open(archive_path)?;
        if is_plaintext_archive(catalog, &mut file) {
            return Ok(Self { file, crypto: None });
        }
        Self::from_file_and_cipher(file, usrdir, catalog, cipher)
    }

    fn from_file_and_cipher(
        file: File,
        usrdir: &Path,
        catalog: &Catalog,
        cipher: AllpacCipher,
    ) -> io::Result<Self> {
        let tables = AllpacTables::open(usrdir, cipher.spec(), catalog.all.len())?;
        Ok(Self {
            file,
            crypto: Some((Arc::new(cipher), Arc::new(tables))),
        })
    }

    pub fn is_encrypted(&self) -> bool {
        self.crypto.is_some()
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
            crypto: self
                .crypto
                .as_ref()
                .map(|(cipher, tables)| (Arc::clone(cipher), Arc::clone(tables))),
        })
    }

    /// Reads an `ALLPAC.MRG` member payload (`member.length` bytes), transparently decrypting
    /// and verifying its `allpac.cpk` HMAC-SHA1 when the archive is encrypted.
    pub fn read_member(
        &mut self,
        catalog: &Catalog,
        ordinal: usize,
        max_bytes: u64,
    ) -> io::Result<Vec<u8>> {
        let member = catalog
            .all
            .get(ordinal)
            .ok_or_else(|| invalid("ALLPAC ordinal out of range"))?;
        if member.length > max_bytes {
            return Err(invalid("oversized ALLPAC member"));
        }
        if let Some((cipher, tables)) = &self.crypto {
            tables.read_member(cipher, ordinal, member, &mut self.file)
        } else {
            let mut data = vec![0u8; member.length as usize];
            member.reader(&mut self.file)?.read_exact(&mut data)?;
            Ok(data)
        }
    }
}

fn is_plaintext_archive(catalog: &Catalog, file: &mut File) -> bool {
    let adr_ok = catalog
        .lookup_05889(b"SCR_ADR.MRG")
        .and_then(|i| catalog.all.get(i))
        .is_some_and(|m| {
            let mut head = [0u8; 8];
            m.reader(file)
                .and_then(|mut r| r.read_exact(&mut head))
                .is_ok()
                && mzp::is_mzp(&head)
        });
    if !adr_ok {
        return false;
    }
    catalog
        .lookup_05889(b"SCR_TOP.MZP")
        .and_then(|top| catalog.all.get(top + 1))
        .is_some_and(|m| {
            let mut head = [0u8; 8];
            m.reader(file)
                .and_then(|mut r| r.read_exact(&mut head))
                .is_ok()
                && mzx::is_mzx(&head)
        })
}

fn resolve_key_file(
    game_path: &Path,
    usrdir: &Path,
    archive_path: &Path,
    configured: Option<&Path>,
) -> io::Result<PathBuf> {
    let mut bases = Vec::new();
    let mut push_dir = |dir: &Path| {
        if dir.is_dir() && !bases.iter().any(|existing| existing == dir) {
            bases.push(dir.to_path_buf());
        }
    };
    push_dir(game_path);
    push_dir(usrdir);
    if let Some(parent) = usrdir.parent() {
        push_dir(parent);
        if parent
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("PSP_GAME"))
            && let Some(grand) = parent.parent()
        {
            push_dir(grand);
        }
    }
    if let Some(parent) = archive_path.parent() {
        push_dir(parent);
    }

    if let Some(path) = configured.filter(|p| !p.as_os_str().is_empty()) {
        if path.is_absolute() {
            return if path.is_file() {
                Ok(path.to_path_buf())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "configured key.toml was not found",
                ))
            };
        }
        if !is_safe_relative(path) {
            return Err(invalid("relative key_file escapes game directory"));
        }
        for base in &bases {
            let candidate = base.join(path);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "configured key.toml was not found in game directory",
        ));
    }

    for base in &bases {
        for name in DEFAULT_KEY_FILES {
            let candidate = base.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "encrypted ALLPAC.MRG requires key.toml",
    ))
}

fn is_safe_relative(path: &Path) -> bool {
    let mut saw_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => saw_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    saw_normal
}

fn validate_bijective_sbox(sbox: &[u8; 256], inv_sbox: &[u8; 256]) -> io::Result<()> {
    for i in 0..256usize {
        if usize::from(inv_sbox[usize::from(sbox[i])]) != i
            || usize::from(sbox[usize::from(inv_sbox[i])]) != i
        {
            return Err(invalid("AES S-box and inverse S-box are not bijective inverses"));
        }
    }
    Ok(())
}

fn derive_inv_sbox(sbox: &[u8; 256]) -> io::Result<[u8; 256]> {
    let mut seen = [false; 256];
    let mut inv = [0u8; 256];
    for (i, &v) in sbox.iter().enumerate() {
        let slot = usize::from(v);
        if seen[slot] {
            return Err(invalid("AES S-box is not bijective"));
        }
        seen[slot] = true;
        inv[slot] = i as u8;
    }
    Ok(inv)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (i, b) in line.bytes().enumerate() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if b == b'#' && !in_quotes {
            return &line[..i];
        }
    }
    line
}

fn set_once<T>(slot: &mut Option<T>, value: T) -> io::Result<()> {
    if slot.is_some() {
        return Err(invalid("duplicate key in key.toml"));
    }
    *slot = Some(value);
    Ok(())
}

fn parse_toml_string(raw: &str) -> io::Result<&str> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| invalid("expected quoted string in key.toml"))?;
    if inner.contains('"') || inner.contains('\\') {
        return Err(invalid("unexpected escape in key.toml string"));
    }
    Ok(inner)
}

fn parse_toml_u16(raw: &str) -> io::Result<u16> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).map_err(|_| invalid("invalid hex u16 in key.toml"))
    } else {
        raw.parse::<u16>()
            .map_err(|_| invalid("invalid integer in key.toml"))
    }
}

fn parse_hex_u32(s: &str) -> io::Result<u32> {
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if s.is_empty() || s.len() > 8 {
        return Err(invalid("invalid hex u32 in key.toml"));
    }
    u32::from_str_radix(s, 16).map_err(|_| invalid("invalid hex u32 in key.toml"))
}

fn parse_hex_array<const N: usize>(s: &str) -> io::Result<[u8; N]> {
    if s.len() != N * 2 {
        return Err(invalid("unexpected hex length in key.toml"));
    }
    let mut out = [0u8; N];
    let bytes = s.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> io::Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(invalid("invalid hex digit")),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0xf)] as char);
    }
    out
}

struct ElfSegments {
    code_offset: usize,
    code_vaddr: u32,
    code_filesz: u32,
    data_offset: usize,
    data_vaddr: u32,
    data_filesz: u32,
}

impl ElfSegments {
    fn parse(elf: &[u8]) -> io::Result<Self> {
        if elf.len() < 52 || &elf[..4] != b"\x7fELF" || elf[4] != 1 || elf[5] != 1 {
            return Err(invalid("not a little-endian ELF32 file"));
        }
        let u16_at = |o: usize| u16::from_le_bytes([elf[o], elf[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(elf[o..o + 4].try_into().unwrap());
        if u16_at(16) != 0xffa0 || u16_at(18) != 8 {
            return Err(invalid("not a PSP MIPS PRX ELF"));
        }
        let phoff = u32_at(28) as usize;
        let phentsize = usize::from(u16_at(42));
        let phnum = usize::from(u16_at(44));
        if phentsize < 32 || phnum < 2 || phoff + phnum * phentsize > elf.len() {
            return Err(invalid("invalid ELF program header table"));
        }
        let mut loads = Vec::new();
        for i in 0..phnum {
            let p = phoff + i * phentsize;
            if u32_at(p) == 1 {
                loads.push((u32_at(p + 4) as usize, u32_at(p + 8), u32_at(p + 16)));
            }
        }
        if loads.len() < 2 {
            return Err(invalid("expected two PT_LOAD segments in PSP ELF"));
        }
        Ok(Self {
            code_offset: loads[0].0,
            code_vaddr: loads[0].1,
            code_filesz: loads[0].2,
            data_offset: loads[1].0,
            data_vaddr: loads[1].1,
            data_filesz: loads[1].2,
        })
    }

    fn vaddr_to_offset(&self, va: u32, len: usize) -> io::Result<usize> {
        let len_u32 = u32::try_from(len).map_err(|_| invalid("range overflow"))?;
        for (off, base, filesz) in [
            (self.code_offset, self.code_vaddr, self.code_filesz),
            (self.data_offset, self.data_vaddr, self.data_filesz),
        ] {
            if let Some(rel) = va.checked_sub(base)
                && rel.checked_add(len_u32).is_some_and(|end| end <= filesz)
            {
                return Ok(off + rel as usize);
            }
        }
        Err(invalid("ELF virtual address outside loaded segments"))
    }
}

/// Decodes the LCG-obfuscated ASCII hex key strings used by `sub_3E92C`.
fn decode_obfuscated_hex(encoded: &[u8]) -> io::Result<Vec<u8>> {
    if !encoded.len().is_multiple_of(2) {
        return Err(invalid("odd obfuscated hex key length"));
    }
    let mut state: u32 = 0xc5;
    let mut next_nibble = |raw: u8| -> io::Result<u8> {
        let ch = raw ^ (state as u8);
        state = state.wrapping_mul(0x55f).wrapping_add(0x48);
        hex_nibble(ch)
    };
    let mut out = Vec::with_capacity(encoded.len() / 2);
    for pair in encoded.chunks_exact(2) {
        let hi = next_nibble(pair[0])?;
        let lo = next_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn expand_aes128_key(key: &[u8; 16], sbox: &[u8; 256]) -> [[u8; 16]; 11] {
    const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];
    let mut rk = [0u8; 176];
    rk[..16].copy_from_slice(key);
    for r in 0..10 {
        let prev = r * 16 + 12;
        let t = [
            sbox[usize::from(rk[prev + 1])] ^ RCON[r],
            sbox[usize::from(rk[prev + 2])],
            sbox[usize::from(rk[prev + 3])],
            sbox[usize::from(rk[prev])],
        ];
        let base = (r + 1) * 16;
        for i in 0..4 {
            rk[base + i] = rk[base - 16 + i] ^ t[i];
        }
        for w in 1..4 {
            for i in 0..4 {
                rk[base + w * 4 + i] = rk[base + w * 4 - 16 + i] ^ rk[base + w * 4 - 4 + i];
            }
        }
    }
    let mut rounds = [[0u8; 16]; 11];
    for (i, chunk) in rk.chunks_exact(16).enumerate() {
        rounds[i].copy_from_slice(chunk);
    }
    rounds
}

fn inv_shift_sub(s: &[u8; 16], inv_sbox: &[u8; 256]) -> [u8; 16] {
    const ORDER: [usize; 16] = [0, 13, 10, 7, 4, 1, 14, 11, 8, 5, 2, 15, 12, 9, 6, 3];
    let mut out = [0u8; 16];
    for (dst, &src_idx) in out.iter_mut().zip(&ORDER) {
        *dst = inv_sbox[usize::from(s[src_idx])];
    }
    out
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut acc = 0u8;
    for _ in 0..8 {
        if b & 1 != 0 {
            acc ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    acc
}

fn gf_table(factor: u8) -> [u8; 256] {
    let mut t = [0u8; 256];
    for (i, slot) in t.iter_mut().enumerate() {
        *slot = gf_mul(i as u8, factor);
    }
    t
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let bit_len = (data.len() as u64) * 8;

    let mut process_block = |block: &[u8; 64]| {
        let mut w = [0u32; 80];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(chunk.try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    };

    let mut chunks = data.chunks_exact(64);
    for chunk in chunks.by_ref() {
        process_block(chunk.try_into().unwrap());
    }
    let rem = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total = if rem.len() + 9 <= 64 { 64 } else { 128 };
    tail[total - 8..total].copy_from_slice(&bit_len.to_be_bytes());
    for block in tail[..total].chunks_exact(64) {
        process_block(block.try_into().unwrap());
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut block_key = [0u8; 64];
    if key.len() > 64 {
        block_key[..20].copy_from_slice(&sha1(key));
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    for &b in &block_key {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_hash = sha1(&inner);

    let mut outer = [0u8; 64 + 20];
    for (i, &b) in block_key.iter().enumerate() {
        outer[i] = b ^ 0x5c;
    }
    outer[64..].copy_from_slice(&inner_hash);
    sha1(&outer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STD_SBOX: [u8; 256] = [
        0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab,
        0x76, 0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4,
        0x72, 0xc0, 0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71,
        0xd8, 0x31, 0x15, 0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2,
        0xeb, 0x27, 0xb2, 0x75, 0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6,
        0xb3, 0x29, 0xe3, 0x2f, 0x84, 0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb,
        0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf, 0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45,
        0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8, 0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5,
        0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2, 0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44,
        0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73, 0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a,
        0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb, 0xe0, 0x32, 0x3a, 0x0a, 0x49,
        0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79, 0xe7, 0xc8, 0x37, 0x6d,
        0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08, 0xba, 0x78, 0x25,
        0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a, 0x70, 0x3e,
        0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e, 0xe1,
        0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
        0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb,
        0x16,
    ];

    fn encrypt_aes_block(cipher: &AllpacCipher, block: [u8; 16]) -> [u8; 16] {
        const SHIFT: [usize; 16] = [0, 5, 10, 15, 4, 9, 14, 3, 8, 13, 2, 7, 12, 1, 6, 11];
        let mut s = [0u8; 16];
        for i in 0..16 {
            s[i] = block[i] ^ cipher.round_keys[0][i];
        }
        for round in 1..=9 {
            let mut sub = [0u8; 16];
            for (dst, &idx) in sub.iter_mut().zip(&SHIFT) {
                *dst = cipher.spec.sbox[usize::from(s[idx])];
            }
            let mut mixed = [0u8; 16];
            for col in 0..4 {
                let i = col * 4;
                let (a0, a1, a2, a3) = (sub[i], sub[i + 1], sub[i + 2], sub[i + 3]);
                mixed[i] = gf_mul(a0, 2) ^ gf_mul(a1, 3) ^ a2 ^ a3;
                mixed[i + 1] = a0 ^ gf_mul(a1, 2) ^ gf_mul(a2, 3) ^ a3;
                mixed[i + 2] = a0 ^ a1 ^ gf_mul(a2, 2) ^ gf_mul(a3, 3);
                mixed[i + 3] = gf_mul(a0, 3) ^ a1 ^ a2 ^ gf_mul(a3, 2);
            }
            for i in 0..16 {
                s[i] = mixed[i] ^ cipher.round_keys[round][i];
            }
        }
        let mut out = [0u8; 16];
        for (dst, &idx) in out.iter_mut().zip(&SHIFT) {
            *dst = cipher.spec.sbox[usize::from(s[idx])];
        }
        for i in 0..16 {
            out[i] ^= cipher.round_keys[10][i];
        }
        out
    }

    #[test]
    fn fips197_aes128_and_rfc2202_hmac_vectors() {
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let pt = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37,
            0x07, 0x34,
        ];
        let ct = [
            0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb, 0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a,
            0x0b, 0x32,
        ];
        let spec = AllpacSpec {
            spcode_sector_start: 0,
            spcode_sector_count: 1,
            add_const: 1,
            mul_const: 1,
            aes_key: key,
            hmac_key: [0x0b; 20],
            sbox: STD_SBOX,
            inv_sbox: derive_inv_sbox(&STD_SBOX).unwrap(),
        };
        let cipher = AllpacCipher::new(spec).unwrap();
        assert_eq!(cipher.decrypt_aes_block(ct), pt);
        assert_eq!(encrypt_aes_block(&cipher, pt), ct);

        assert_eq!(
            cipher.hmac_sha1(b"Hi There"),
            [
                0xb6, 0x17, 0x31, 0x86, 0x55, 0x05, 0x72, 0x64, 0xe2, 0x8b, 0xc0, 0xb6, 0xfb, 0x37,
                0x8c, 0x8e, 0xf1, 0x46, 0xbe, 0x00,
            ]
        );
    }

    #[test]
    fn key_toml_roundtrip_and_rejection() {
        let mut custom = STD_SBOX;
        for b in &mut custom {
            *b ^= 0x5a;
        }
        let spec = AllpacSpec {
            spcode_sector_start: 28,
            spcode_sector_count: 22,
            add_const: 0x1234_5678,
            mul_const: 0x529,
            aes_key: [0xab; 16],
            hmac_key: [0xcd; 20],
            sbox: custom,
            inv_sbox: derive_inv_sbox(&custom).unwrap(),
        };
        let toml = spec.to_key_toml();
        let parsed = AllpacSpec::from_key_toml(&format!("# comment\n{toml}\n")).unwrap();
        assert_eq!(parsed, spec);

        assert!(AllpacSpec::from_key_toml(&toml.replace(KEY_SCHEMA, "other")).is_err());
        assert!(AllpacSpec::from_key_toml(&format!("{toml}extra = \"1\"\n")).is_err());
        assert!(AllpacSpec::from_key_toml(&format!("{toml}add_const = \"00000001\"\n")).is_err());
        assert!(!is_safe_relative(Path::new("../key.toml")));
        assert!(is_safe_relative(Path::new("key.toml")));
    }

    #[test]
    fn obfuscated_hex_and_two_stage_member_roundtrip() {
        let hex = b"0123456789abcdefABCDEF0011223344";
        let mut state: u32 = 0xc5;
        let encoded: Vec<u8> = hex
            .iter()
            .map(|&ch| {
                let out = ch ^ (state as u8);
                state = state.wrapping_mul(0x55f).wrapping_add(0x48);
                out
            })
            .collect();
        assert_eq!(
            decode_obfuscated_hex(&encoded).unwrap(),
            [
                0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0x00, 0x11, 0x22,
                0x33, 0x44
            ]
        );

        let mut custom_sbox = STD_SBOX;
        for b in &mut custom_sbox {
            *b ^= 0x5a;
        }
        let spec = AllpacSpec {
            spcode_sector_start: 1,
            spcode_sector_count: 1,
            add_const: 0x1234_5679,
            mul_const: 0x1337,
            aes_key: [0x42; 16],
            hmac_key: [0x77; 20],
            sbox: custom_sbox,
            inv_sbox: derive_inv_sbox(&custom_sbox).unwrap(),
        };
        let cipher = AllpacCipher::new(spec.clone()).unwrap();

        let mut plain = vec![0u8; 4096];
        plain[..8].copy_from_slice(b"MZX0\x10\x00\x00\x00");
        for (i, b) in plain[8..].iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37);
        }
        let digest = cipher.hmac_sha1(&plain);

        let mut disk = plain.clone();
        for block in disk[..AES_HEADER_BYTES].chunks_exact_mut(16) {
            let enc = encrypt_aes_block(&cipher, block.try_into().unwrap());
            block.copy_from_slice(&enc);
        }
        let seed = 0xdead_beef;
        let mut key = seed;
        for sector in disk.chunks_exact_mut(SECTOR_BYTES) {
            for word in sector.chunks_exact_mut(4) {
                let v = u32::from_le_bytes(word.try_into().unwrap()) ^ key;
                word.copy_from_slice(&v.to_le_bytes());
                key = key.wrapping_add(spec.add_const);
            }
            key = key
                .wrapping_mul(spec.mul_const)
                .wrapping_add(spec.add_const);
        }

        let mut recovered = disk.clone();
        cipher
            .decrypt_and_verify(seed, &digest, &mut recovered)
            .unwrap();
        assert_eq!(recovered, plain);

        let mut tampered = disk;
        tampered[2050] ^= 1;
        assert!(
            cipher
                .decrypt_and_verify(seed, &digest, &mut tampered)
                .is_err()
        );
        assert!(cipher.decrypt_member_in_place(seed, &mut [0; 512]).is_err());
    }

    #[test]
    fn rejects_non_bijective_sbox() {
        let mut bad = STD_SBOX;
        bad[1] = bad[0];
        let spec = AllpacSpec {
            spcode_sector_start: 0,
            spcode_sector_count: 1,
            add_const: 1,
            mul_const: 1,
            aes_key: [0; 16],
            hmac_key: [0; 20],
            sbox: bad,
            inv_sbox: derive_inv_sbox(&STD_SBOX).unwrap(),
        };
        assert!(AllpacCipher::new(spec).is_err());
    }
}

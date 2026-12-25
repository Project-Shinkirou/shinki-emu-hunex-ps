//! Mashiro Iro Symphony *mutsu-no-hana resource layout. Match the archive,
//! not the disc label: a label is a save namespace, not an engine signature.
use crate::invalid;
use std::io;

pub(crate) mod animation;
pub(crate) mod calendar;
pub(crate) mod story_menu;
pub(crate) mod title;

// VA 0x247e98. Dispatch IDs are not derivable from the filenames.
const SCENES: &[i16] = &[
    110, 1000, 1010, 2000, 2010, 2020, 2030, 2040, 3000, 3010, 3020, 3030, 3040, 4000, 4010, 4020,
    4030, 4050, 4060, 4070, 5000, 5010, 5020, 5030, 5040, 5050, 6000, 6010, 6020, 6030, 6040, 6050,
    6060, 6070, 7000, 7010, 7020, 7030, 7040, 7050, 7060, 7070, 8000, 9500, 9501, 9502, 9503, 9504,
    9505, 9506, 9507, 9508, 9509, 9510, 9511,
];

pub(crate) fn scene_ids(names: &[Vec<u8>], labels: usize) -> io::Result<&'static [i16]> {
    let marker = |index: usize| names.get(index).map(Vec::as_slice);
    if labels != 43
        || marker(0) != Some(b"SC.MZX")
        || marker(42) != Some(b"TEST_SCRIPT.MZX")
        || marker(SCENES.len() - 1) != Some(b"REP10.MZX")
        || marker(SCENES.len()) != Some(b"REP11.MZX")
    {
        return Err(invalid("unsupported HuneX PS script layout"));
    }
    Ok(SCENES)
}

pub(crate) const BACKGROUNDS: usize = 909;
pub(crate) const GALLERY_BYTES: usize = BACKGROUNDS.div_ceil(8);
pub(crate) const READ_GROUPS: usize = 0xfb4;
pub(crate) const MOVIES: [&str; 4] = ["demo.pmf", "opening.pmf", "ending.pmf", "logo.pmf"];
pub(crate) const MOTIONS: [&str; 3] = ["scene01.pmf", "scene02.pmf", "mu20.pmf"];

// Three-byte VPLY/VPL2 keys at 0x2472D4. MTLK is a display label, not this ID.
pub(crate) fn voice_actor(key: &[u8]) -> u8 {
    match key {
        b"AR_" | b"_AR" => 1,
        b"SK_" | b"_SK" => 2,
        b"AG_" | b"_AG" => 3,
        b"MU_" | b"_MU" => 4,
        b"SN_" | b"_SN" => 5,
        b"_YT" => 6,
        b"PN_" | b"_PN" => 7,
        b"MC_" | b"_MC" => 8,
        b"RK_" | b"_RK" => 9,
        b"_RI" => 10,
        b"HT_" | b"_HT" => 11,
        b"YK_" | b"_YK" => 12,
        _ => 0,
    }
}

// Original slot variable mappings, VA 0x247BFC, 0x247C24 and 0x247CE4.
pub(crate) const WORDS: [usize; 15] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 991, 985, 978, 977, 976];
pub(crate) const FLAGS: [usize; 12] = [998, 997, 996, 994, 981, 992, 988, 987, 986, 984, 975, 973];
pub(crate) const BYTES: [usize; 12] = [1100, 989, 982, 10, 11, 12, 13, 14, 15, 16, 17, 18];

// VA 0x2473bc, 51 signed halfwords with stride four.
pub(crate) fn layer(n: i16) -> io::Result<usize> {
    match n {
        0..=3 => Ok(0),
        4..=30 => Ok((n - 3) as usize),
        31..=34 => Ok(28),
        35..=39 => Ok(29),
        40 => Ok(30),
        41..=50 => Ok(31),
        _ => Err(invalid("layer outside table")),
    }
}

pub(crate) fn is_stand_background(index: usize) -> bool {
    matches!(index, 0..=823 | 851..=866)
}

// Character descriptors at 0x1c5e00 reference four non-literal stems.
pub(crate) fn stand_file(key: &[u8]) -> &[u8] {
    match key {
        b"ANIM_BG_IMG156_01.MZP" => b"ANIM_BG_IMG156_1.MZP",
        b"ANIM_BG_IMG156_02.MZP" => b"ANIM_BG_IMG156_2.MZP",
        b"ANIM_CHAR_SN1_5_2.MZP" => b"ANIM_CHAR_SN1_5.MZP",
        b"ANIM_CHAR_SN1_5UP_2.MZP" => b"ANIM_CHAR_SN1_5UP.MZP",
        _ => key,
    }
}

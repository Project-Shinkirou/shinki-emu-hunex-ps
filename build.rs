use shinki_emu_build::{CoreBuildManifest, write_core_build_manifest};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=.shinki/runtime.json");
    println!("cargo:rerun-if-env-changed=SHINKI_EMU_PRODUCT_VERSION");
    let manifest = CoreBuildManifest::new("shinki.emu.hunex-ps", "rust-cdylib")?;
    write_core_build_manifest(&manifest)?;
    Ok(())
}

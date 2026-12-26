use shinki_emu_build::{CoreBuildManifest, write_core_build_manifest};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=.shinki/runtime.json");
    println!("cargo:rerun-if-env-changed=SHINKI_EMU_PRODUCT_VERSION");
    let target = std::env::var("TARGET")?;
    println!("cargo:rustc-check-cfg=cfg(portable_media)");
    if target.ends_with("-android")
        || target == "wasm32-unknown-emscripten"
        || target.ends_with("-ios")
        || target.ends_with("-ohos")
        || cfg!(feature = "portable-media")
    {
        println!("cargo:rustc-cfg=portable_media");
    }
    if target == "aarch64-apple-ios" {
        println!(
            "cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/shinki.emu.hunex-ps.framework/shinki.emu.hunex-ps"
        );
    }
    let manifest = CoreBuildManifest::new("shinki.emu.hunex-ps", "rust-cdylib")?;
    write_core_build_manifest(&manifest)?;
    Ok(())
}

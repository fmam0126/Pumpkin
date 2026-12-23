#[cfg(feature = "terrain")]
#[path = "src/terrain/blocks_kernel.rs"]
mod blocks_kernel;
#[cfg(feature = "density")]
#[path = "src/density/kernel.rs"]
mod kernel;
#[cfg(feature = "density")]
#[path = "src/density/layout.rs"]
mod layout;
#[cfg(feature = "terrain")]
#[path = "src/terrain/noise_kernel.rs"]
mod noise_kernel;
#[cfg(feature = "terrain")]
#[path = "src/terrain/layout.rs"]
mod terrain_layout;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "density")]
    {
        println!("cargo:rerun-if-changed=src/density/kernel.rs");
        println!("cargo:rerun-if-changed=src/density/layout.rs");
        let output =
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
        let code = kernel::assemble().map_err(|e| e.to_string())?;
        std::fs::write(output.join("density.spu"), code)?;
        #[cfg(feature = "terrain")]
        {
            println!("cargo:rerun-if-changed=src/terrain/layout.rs");
            println!("cargo:rerun-if-changed=src/terrain/noise_kernel.rs");
            let noise = noise_kernel::assemble(false).map_err(|e| e.to_string())?;
            std::fs::write(output.join("noise.spu"), noise)?;
            let cave = noise_kernel::assemble(true).map_err(|e| e.to_string())?;
            std::fs::write(output.join("cave.spu"), cave)?;
            println!("cargo:rerun-if-changed=src/terrain/blocks_kernel.rs");
            let blocks = blocks_kernel::assemble().map_err(|e| e.to_string())?;
            std::fs::write(output.join("blocks.spu"), blocks)?;
        }
    }
    Ok(())
}

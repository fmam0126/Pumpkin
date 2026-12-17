#[cfg(feature = "density")]
#[path = "src/density/kernel.rs"]
mod kernel;
#[cfg(feature = "density")]
#[path = "src/density/layout.rs"]
mod layout;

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
    }
    Ok(())
}

use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
    // Relative input paths can look fresh after switching worktrees that
    // share a Cargo target directory, even when their contents differ.
    println!("cargo:rerun-if-env-changed=WATT_NATIVE_WORKTREE");
    // Both trusted bootstrap tools use plain WAT. Embed the seed
    // assembler's exact bytes so a new CLI process can use them immediately.
    for name in ["compiler", "source"] {
        let path = format!("bootstrap/{name}.watt");
        println!("cargo:rerun-if-changed={path}");
        let text = fs::read_to_string(&path)?;
        let bytes = wat::parse_str(text).map_err(|error| format!("{path}: {error}"))?;
        fs::write(output.join(format!("{name}.wasm")), bytes)?;
    }
    Ok(())
}

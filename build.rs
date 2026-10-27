// Craft Hub – build script that optionally embeds fonts from a craft-fonts checkout.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo::rerun-if-env-changed=CRAFT_FONTS_DIR");
    println!("cargo::rerun-if-env-changed=CRAFT_FONTS_REQUIRED");
    let mut source = String::from("pub static CRAFT_FONTS: &[(&str, &[u8])] = &[\n");
    if let Some(dir) = env::var_os("CRAFT_FONTS_DIR") {
        let dir = PathBuf::from(dir);
        let manifest = dir.join("fonts/manifest.txt");
        println!("cargo::rerun-if-changed={}", manifest.display());
        let result = (|| -> Result<(), String> {
            let text = fs::read_to_string(&manifest).map_err(|e| e.to_string())?;
            for line in text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                let parts: Vec<_> = line.split('|').map(str::trim).collect();
                if parts.len() < 4 {
                    return Err("Invalid craft-fonts manifest".into());
                }
                let path = dir
                    .join(parts[2])
                    .canonicalize()
                    .map_err(|e| e.to_string())?;
                println!("cargo::rerun-if-changed={}", path.display());
                source.push_str(&format!(
                    "({:?}, include_bytes!({:?})),\n",
                    format!("{} {}", parts[0], parts[1]),
                    path
                ));
            }
            Ok(())
        })();
        if let Err(e) = result {
            if env::var_os("CRAFT_FONTS_REQUIRED").is_some() {
                panic!("craft-fonts: {e}");
            }
            println!("cargo::warning=craft-fonts unavailable: {e}");
            source = "pub static CRAFT_FONTS: &[(&str, &[u8])] = &[\n".into();
        }
    }
    source.push_str("];\n");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    fs::write(output.join("craft_fonts.rs"), source).expect("write generated font manifest");
}

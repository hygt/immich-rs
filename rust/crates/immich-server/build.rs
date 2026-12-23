use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_files(root: &Path, current: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let entries = fs::read_dir(current).map_err(|error| error.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let metadata = entry.metadata().map_err(|error| error.to_string())?;
        if metadata.is_dir() {
            collect_files(root, &path, out)?;
        } else if metadata.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((relative, path));
        }
    }
    Ok(())
}

fn rust_path(path: &Path) -> String {
    format!("{:?}", path.to_string_lossy())
}

fn main() {
    println!("cargo:rerun-if-env-changed=IMMICH_EMBED_WEB_DIR");
    println!("cargo:rerun-if-env-changed=IMMICH_EMBED_GEODATA_DIR");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));

    let web_dir = env::var("IMMICH_EMBED_WEB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../../../web/build"));
    let mut entries = Vec::new();
    if web_dir.is_dir() {
        println!("cargo:rerun-if-changed={}", web_dir.display());
        if collect_files(&web_dir, &web_dir, &mut entries).is_err() {
            entries.clear();
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let web_entries = entries
        .iter()
        .map(|(relative, path)| {
            format!(
                "    ({:?}, include_bytes!({})),",
                relative,
                rust_path(path)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let geodata_dir = env::var("IMMICH_EMBED_GEODATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../../geodata"));
    let mut geodata_cache = String::from("None");
    let mut geodata_sources = Vec::new();
    if geodata_dir.is_dir() {
        println!("cargo:rerun-if-changed={}", geodata_dir.display());
        let cache = geodata_dir.join(".geodata-index-v1.bin");
        if cache.is_file() {
            geodata_cache = format!("Some(include_bytes!({}))", rust_path(&cache));
        } else {
            for name in [
                "admin1CodesASCII.txt",
                "admin2Codes.txt",
                "countryInfo.txt",
                "cities500.txt",
            ] {
                let path = geodata_dir.join(name);
                if path.is_file() {
                    geodata_sources.push(format!(
                        "    ({:?}, include_bytes!({})),",
                        name,
                        rust_path(&path)
                    ));
                }
            }
        }
    }

    let generated = format!(
        "pub static EMBEDDED_WEB_ASSETS: &[(&str, &[u8])] = &[\n{}\n];\npub static EMBEDDED_GEODATA_CACHE: Option<&[u8]> = {};\npub static EMBEDDED_GEODATA_SOURCES: &[(&str, &[u8])] = &[\n{}\n];\n",
        web_entries,
        geodata_cache,
        geodata_sources.join("\n")
    );
    fs::write(out_dir.join("embedded_assets.rs"), generated).expect("write embedded assets");
}

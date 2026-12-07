//! Loading website lists (`preset:NAME`) from disk.

use std::path::{Path, PathBuf};

use stillwater_core::engine::{Preset, PresetLibrary, resolve_includes};

/// Read every `NAME.txt` in `dirs`. A later directory overrides an earlier
/// one (downloaded lists over the copies shipped with Stillwater), then
/// `include:` lines are resolved.
pub fn load(dirs: &[PathBuf]) -> PresetLibrary {
    let mut lib = PresetLibrary::new();
    for dir in dirs {
        load_dir(dir, &mut lib);
    }
    resolve_includes(&mut lib);
    lib
}

fn load_dir(dir: &Path, lib: &mut PresetLibrary) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("txt") {
            continue;
        }
        if let (Some(name), Ok(text)) = (
            p.file_stem().and_then(|s| s.to_str()),
            std::fs::read_to_string(&p),
        ) {
            lib.insert(name.to_owned(), Preset::from_lines(&text));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_dirs_override_and_includes_resolve() -> std::io::Result<()> {
        let a = tempfile::tempdir()?;
        let b = tempfile::tempdir()?;
        std::fs::write(a.path().join("small.txt"), "one.example\n")?;
        std::fs::write(a.path().join("big.txt"), "old.example\n")?;
        std::fs::write(b.path().join("big.txt"), "include:small\nnew.example\n")?;
        let lib = load(&[a.path().to_owned(), b.path().to_owned()]);
        let big = &lib["big"];
        assert!(big.domains.contains("new.example"));
        assert!(big.domains.contains("one.example"));
        assert!(!big.domains.contains("old.example"));
        Ok(())
    }
}

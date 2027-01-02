//! Writes REA's seed file and zword's names CSV for an exe from a KB `names.tsv`, refused unless the exe is the build
//! the table's `# build:` line names: `cargo run -p quen-core --example seeds -- <names.tsv> <exe>`. They go to
//! `seeds/<stamp>-<sha256 prefix>.tsv` beside names.tsv, the path `REA_GHIDRA_SEED_FILE` then names, and to the same
//! path ending `.zword.csv`, the file zword's `interop_import` takes.
//! It writes the files itself rather than stdout, so a shell redirect can't re-encode them.

use std::path::Path;

use quen_core::build::Build;
use quen_core::seeds;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, names, exe] = &args[..] else {
        return Err("usage: seeds <names.tsv> <exe>".into());
    };
    let exe = Build::read_exe(Path::new(exe))?;
    let table = std::fs::read_to_string(names)?;
    let rea = seeds::seed_file(&table, &exe)?;
    let zword = seeds::zword_csv(&table, &exe)?;
    let kb = Path::new(names).parent().unwrap_or(Path::new(""));
    let rea_out = kb.join(seeds::path(&exe));
    let zword_out = kb.join(seeds::zword_path(&exe));
    std::fs::create_dir_all(rea_out.parent().expect("a seed file's path has a folder"))?;
    std::fs::write(&rea_out, &rea)?;
    std::fs::write(&zword_out, &zword)?;
    eprintln!(
        "for {exe}: {} REA seeds -> {}, {} zword names -> {}",
        rea.lines().count(),
        rea_out.display(),
        zword.lines().count() - 3, // two comment lines and the header
        zword_out.display()
    );
    Ok(())
}

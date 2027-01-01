//! What the model inside the app (`crates/gist`) learns from.

mod prepare;
mod said;
mod themes;

use veylo_base::bail;
use veylo_base::error::Result;

use crate::atlas::folder::Folder;
use crate::Words;

pub const HOW: &str =
    "prepare|said <folder> [--fetch]   what the model inside the app learns from, in this order:
      tools/do.sh atlas fetch <folder>               the tables of the index (hours)
      tools/do.sh gist prepare <folder> --fetch      and what is only wanted here (two hours)
      tools/do.sh gist prepare <folder>              lays it out in <folder>/gist
      tools/do.sh gist said <folder> --fetch         nets of words (12 MB), once
      tools/do.sh gist said <folder>                 and what single words mean
      cargo run --release -p veylo-gist --example train -- <folder>/gist
          learns from nine films of ten and sits the exam about the tenth
      cargo run --release -p veylo-gist --example train -- <folder>/gist apps/veylo/assets/gist.bin
          learns from all of them and writes the model the app carries";

pub fn run(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let fetches = words.flag("--fetch");
    let what = words.word()?;
    let folder = Folder::new(&words.path()?);
    match (&*what, fetches) {
        ("prepare", true) => prepare::fetch_more(&folder),
        ("prepare", false) => prepare::lay_out(&folder),
        ("said", true) => said::fetch(&folder),
        ("said", false) => said::lay_out(&folder),
        _ => bail!("{what}? What there is:\n    {HOW}"),
    }
}

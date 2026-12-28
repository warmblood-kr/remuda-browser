//! A test-only curl replacement. It copies only the prescribed staged assets
//! and records which publisher the real installer selected.

use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

fn fixture_path(url: &str, target: &str) -> Option<PathBuf> {
    let (publisher, path) = if let Some(path) =
        url.strip_prefix("https://warmblood-kr.github.io/remuda/")
    {
        return matches!(path, "browser-latest.json" | "tui-latest.json")
            .then(|| Path::new("legacy").join(path));
    } else if let Some(path) =
        url.strip_prefix("https://github.com/warmblood-kr/remuda/releases/download/")
    {
        ("legacy", path)
    } else {
        (
            "browser",
            url.strip_prefix("https://github.com/warmblood-kr/remuda-browser/releases/download/")?,
        )
    };
    let (tag, asset) = path.split_once('/')?;
    if tag == "browser-index" && publisher == "browser" {
        return matches!(asset, "browser-latest.json" | "tui-latest.json")
            .then(|| Path::new(publisher).join(asset));
    }
    let suffix = env::consts::EXE_SUFFIX;
    let gui = asset == format!("remuda-browser-{target}{suffix}");
    let tui = asset == format!("remuda-tui-{target}{suffix}");
    (gui && tag.starts_with("browser-") || tui && tag.starts_with("browser-tui-"))
        .then(|| Path::new(publisher).join(asset))
}

fn main() -> io::Result<()> {
    let directory = PathBuf::from(env::var_os("REMUDA_MIGRATION_FIXTURE").unwrap());
    let target = env::var("REMUDA_MIGRATION_TARGET").unwrap();
    let url = env::args().last().unwrap();
    writeln!(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("requests"))?,
        "{url}"
    )?;
    let relative =
        fixture_path(&url, &target).ok_or_else(|| io::Error::other("unexpected fixture URL"))?;
    io::copy(
        &mut fs::File::open(directory.join(relative))?,
        &mut io::stdout(),
    )?;
    Ok(())
}

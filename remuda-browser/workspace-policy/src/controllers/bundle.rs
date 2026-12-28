// One recipe for standalone binaries, installed resources and development snapshots.
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

fn read_module(dir: &Path, name: &str) -> io::Result<String> {
    let path = dir.join(name);
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, name.to_owned()));
    }
    let mut body = String::new();
    fs::File::open(path)?
        .take(super::MAX_SOURCE_BYTES + 1)
        .read_to_string(&mut body)?;
    Ok(body)
}

macro_rules! workspace {
    ($root:literal, $($file:literal),+ $(,)?) => {
        #[cfg(any(test, not(feature = "workspace-dist")))]
        macro_rules! prefix {
            () => {
                concat!(
                    "-- remuda-workspace:1\n-- controller:1\nreturn (function(...)\n",
                    include_str!($root),
                    "\nend)({\n",
                    $("function(...)\n", include_str!($file), "\nend,\n",)+
                )
            };
        }

        #[cfg(any(test, not(feature = "workspace-dist")))]
        pub(super) const BUNDLED: &str = concat!(prefix!(), "})\n");

        pub(super) fn external(dir: &Path) -> io::Result<String> {
            let mut body = String::from("-- remuda-workspace:1\n-- controller:1\nreturn (function(...)\n");
            body.push_str(&read_module(dir, $root)?);
            body.push_str("\nend)({\n");
            for file in [$($file),+] {
                body.push_str("function(...)\n");
                body.push_str(&read_module(dir, file)?);
                body.push_str("\nend,\n");
            }
            body.push_str("})\n");
            if body.len() as u64 > super::MAX_SOURCE_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "workspace exceeds 16 KiB"));
            }
            Ok(body)
        }
    };
}

workspace!(
    "workspace.lua",
    "session.lua",
    "cluster.lua",
    "drive.lua",
    "document_browser.lua",
    "conversation.lua",
    "document_review.lua",
);

#[cfg(test)]
pub(super) fn with_rules(rules: &str) -> String {
    let body = prefix!();
    format!("{body}function(...)\nlocal _, transitions, move = ...\n{rules}\nend,\n}})\n")
}

// Installed controllers are an immutable snapshot for this process. Never
// resolve them from the current working directory or a user's Lua search path.
#[cfg(all(feature = "workspace-dist", not(test)))]
static SOURCE: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();

#[cfg(all(feature = "workspace-dist", not(test)))]
pub(super) fn installed_source() -> Option<&'static str> {
    SOURCE.get().and_then(|result| result.as_deref().ok())
}

#[cfg(all(feature = "workspace-dist", not(test)))]
pub(super) fn load_installed(expected_build: &str) -> Result<&'static str, String> {
    SOURCE
        .get_or_init(|| {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let root = exe
                .parent()
                .and_then(Path::parent)
                .ok_or("missing installation root")?;
            let dir = root.join("share/remuda/workspace");
            let build =
                read_module(&dir, "BUILD").map_err(|e| format!("{}: {e}", dir.display()))?;
            if build.trim_end() != expected_build {
                return Err("controller and executable build IDs differ".into());
            }
            let source = external(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            super::execute(source.as_bytes(), "layout.open", "touch", false, |_| ())
                .ok_or("cannot evaluate workspace controllers")?;
            Ok(source)
        })
        .as_deref()
        .map_err(Clone::clone)
}

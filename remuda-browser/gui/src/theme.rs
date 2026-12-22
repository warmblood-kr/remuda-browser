//! Every color the GUI draws, named by role. Views read `theme()`.

use std::cell::Cell;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) struct Theme {
    /// Window and terminal background.
    pub bg: u32,
    /// Primary text.
    pub fg: u32,
    /// Sidebar and secondary panels.
    pub panel: u32,
    /// Buttons, cards and notices.
    pub surface: u32,
    /// Quiet separators and idle borders.
    pub divider: u32,
    /// Progress bar track.
    pub track: u32,
    /// Row under the pointer.
    pub hover: u32,
    /// Row holding keyboard focus.
    pub focus: u32,
    /// Control under the pointer or focus.
    pub control_hover: u32,
    /// Card and popup borders.
    pub border: u32,
    /// Selected row or active control.
    pub selected: u32,
    /// Workspace sidebar background.
    pub sidebar: u32,
    /// Split divider at rest.
    pub split: u32,
    /// Divider grip and tree guide.
    pub handle: u32,
    /// Focus ring and active edges.
    pub accent: u32,
    /// Line composer background.
    pub input: u32,
    /// Primary action background.
    pub primary: u32,
    /// Text on primary fills.
    pub on_primary: u32,
    /// Text on a focused control.
    pub on_control: u32,
    /// Selected terminal text background.
    pub selection: u32,
    /// Selected terminal text.
    pub on_selection: u32,
    /// Terminal links.
    pub link: u32,
    /// Secondary text.
    pub muted: u32,
    /// Conversation avatar background and text pairs for operator and session initials.
    pub conversation_avatars: [(u32, u32); 3],
    /// Tertiary text and local nodes.
    pub subtle: u32,
    /// Emphasized labels and active scroll thumb.
    pub info: u32,
    /// Offline, exited and attention states.
    pub danger: u32,
    /// Stale and connecting states.
    pub warning: u32,
    /// Online and fresh states.
    pub success: u32,
    /// Running sessions.
    pub running: u32,
    /// Unavailable sessions.
    pub unavailable: u32,
    /// Scroll thumb at rest.
    pub thumb: u32,
    /// Scroll thumb under the pointer.
    pub thumb_hover: u32,
    /// Text on selected or hovered document controls.
    pub on_selected: u32,
    /// Document control under the pointer or focus.
    pub doc_hover: u32,
    /// Selected document tab or row.
    pub doc_selected: u32,
    /// Document tab at rest.
    pub doc_tab: u32,
    /// Document toolbars.
    pub doc_bar: u32,
    /// Document page.
    pub doc_paper: u32,
    /// Document text.
    pub doc_ink: u32,
    /// Document table and rule lines.
    pub doc_rule: u32,
    /// Document secondary text.
    pub doc_muted: u32,
    /// Document code background.
    pub doc_code: u32,
    /// Document quote background.
    pub doc_quote: u32,
    /// Document links.
    pub doc_link: u32,
    /// The sixteen ANSI terminal colors, normal then bright.
    pub ansi: [u32; 16],
}

pub(crate) const DARK: Theme = Theme {
    bg: 0x171719,
    fg: 0xefeff1,
    panel: 0x202022,
    surface: 0x28282b,
    divider: 0x35353a,
    track: 0x27272b,
    hover: 0x303238,
    focus: 0x293544,
    control_hover: 0x343b46,
    border: 0x3b3b40,
    selected: 0x273342,
    sidebar: 0x1d2530,
    split: 0x34343a,
    handle: 0x495b70,
    accent: 0x91aac1,
    input: 0x202022,
    primary: 0xbce9a8,
    on_primary: 0x172517,
    on_control: 0xefeff1,
    selection: 0x354760,
    on_selection: 0xefeff1,
    link: 0xa9bdd2,
    muted: 0xb0b0b7,
    conversation_avatars: [
        (0x314552, 0xc7e9ef),
        (0x4c3e54, 0xe8d9f1),
        (0x384944, 0xd9ead2),
    ],
    subtle: 0x94949c,
    info: 0xa9bdd2,
    danger: 0xffad9f,
    warning: 0xeac88a,
    success: 0xa4b9ce,
    running: 0xa4b9ce,
    unavailable: 0x94949c,
    thumb: 0x55555e,
    thumb_hover: 0x777783,
    on_selected: 0xefeff1,
    doc_hover: 0x303238,
    doc_selected: 0x273342,
    doc_tab: 0x28282b,
    doc_bar: 0x202022,
    doc_paper: 0x171719,
    doc_ink: 0xefeff1,
    doc_rule: 0x3b3b40,
    doc_muted: 0xb0b0b7,
    doc_code: 0x28282b,
    doc_quote: 0x202022,
    doc_link: 0xa9bdd2,
    ansi: [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ],
};

pub(crate) const LIGHT: Theme = Theme {
    bg: 0xf4f5f7,
    fg: 0x111418,
    panel: 0xf0f2f5,
    surface: 0xe3e7ed,
    divider: 0xd5dbe3,
    track: 0xdde2e8,
    hover: 0xe6eaf0,
    focus: 0xdee5ee,
    control_hover: 0xd3dde9,
    border: 0xc3ccd8,
    selected: 0xd6e4f4,
    sidebar: 0xeaf0f6,
    split: 0xc6cfdb,
    handle: 0x8593a5,
    accent: 0x3a6ea5,
    input: 0xeef2f7,
    primary: 0x2f6aa8,
    on_primary: 0xffffff,
    on_control: 0x1c2027,
    selection: 0xbcd5f0,
    on_selection: 0x1c2027,
    link: 0x0b5cad,
    muted: 0x4a5565,
    conversation_avatars: [
        (0xdcecf4, 0x294a63),
        (0xede3f4, 0x553660),
        (0xe2eee0, 0x304e36),
    ],
    subtle: 0x4b5d72,
    info: 0x1f5a91,
    danger: 0xb3261e,
    warning: 0x7a4f00,
    success: 0x146c3f,
    running: 0x116a3b,
    unavailable: 0x80460a,
    thumb: 0xa6b0bd,
    thumb_hover: 0x7d8899,
    // Darker than VS Code Light+ where needed so each color reads on `bg`.
    ansi: [
        0x000000, 0xcd3131, 0x107c10, 0x7a6a00, 0x0451a5, 0xbc05bc, 0x00728f, 0x555555, 0x666666,
        0xb52a2a, 0x1a7f37, 0x8a6d00, 0x1a5fb4, 0xa626a4, 0x007a8c, 0x8a8a8a,
    ],
    on_selected: 0xf4f6fc,
    doc_hover: 0x52647a,
    doc_selected: 0x365370,
    doc_tab: 0xd7dcde,
    doc_bar: 0xe5e8e8,
    doc_paper: 0xf7f7f5,
    doc_ink: 0x1c2327,
    doc_rule: 0xa8b5c2,
    doc_muted: 0x465565,
    doc_code: 0xe8edf1,
    doc_quote: 0xf1f4f7,
    doc_link: 0x235495,
};

/// Which palette the user asked for; `System` follows the OS appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Preference {
    #[default]
    System,
    Light,
    Dark,
}

impl Preference {
    /// The next choice for the toolbar button: System, Light, Dark, System.
    pub(crate) fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::System => "Theme: System",
            Self::Light => "Theme: Light",
            Self::Dark => "Theme: Dark",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::System, Self::Light, Self::Dark]
            .into_iter()
            .find(|choice| choice.name() == text.trim())
    }
}

// Views render on the main thread only; thread-local keeps tests independent.
// Another thread calling `theme()` sees the defaults (System, dark).
thread_local! {
    static PREFERENCE: Cell<Preference> = const { Cell::new(Preference::System) };
    static SYSTEM_DARK: Cell<bool> = const { Cell::new(true) };
}

pub(crate) fn is_dark() -> bool {
    match preference() {
        Preference::System => SYSTEM_DARK.get(),
        Preference::Light => false,
        Preference::Dark => true,
    }
}

pub(crate) fn theme() -> &'static Theme {
    if is_dark() {
        &DARK
    } else {
        &LIGHT
    }
}

pub(crate) fn preference() -> Preference {
    PREFERENCE.get()
}

pub(crate) fn set_preference(choice: Preference) {
    PREFERENCE.set(choice);
}

/// Records the OS appearance that `Preference::System` follows.
pub(crate) fn set_system_dark(dark: bool) {
    SYSTEM_DARK.set(dark);
}

/// Moves to the next choice and saves it for the next launch.
pub(crate) fn cycle() {
    let choice = preference().next();
    set_preference(choice);
    if let Some(Err(error)) = preference_path().map(|path| save(&path, choice)) {
        eprintln!("Remuda theme: {error}");
    }
}

/// `gui-theme` in the Remuda state directory; see `state_dir`.
pub(crate) fn preference_path() -> Option<PathBuf> {
    // Tests never read or write the developer's real state directory.
    if cfg!(test) {
        return None;
    }
    state_dir(|key| std::env::var_os(key), cfg!(windows)).map(|dir| dir.join("gui-theme"))
}

/// `$XDG_STATE_HOME/remuda`, else `~/.local/state/remuda`, or on Windows
/// `%LOCALAPPDATA%/remuda` (falling back to `%USERPROFILE%/AppData/Local/remuda`).
fn state_dir(env: impl Fn(&str) -> Option<OsString>, windows: bool) -> Option<PathBuf> {
    let absolute = |key| {
        env(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let base = absolute("XDG_STATE_HOME").or_else(|| {
        if windows {
            absolute("LOCALAPPDATA")
                .or_else(|| absolute("USERPROFILE").map(|profile| profile.join("AppData/Local")))
        } else {
            absolute("HOME").map(|home| home.join(".local/state"))
        }
    })?;
    Some(base.join("remuda"))
}

/// A missing or unreadable file means `System`.
pub(crate) fn load(path: &Path) -> Preference {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| Preference::parse(&text))
        .unwrap_or_default()
}

pub(crate) fn save(path: &Path, choice: Preference) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, format!("{}\n", choice.name()))
}

#[cfg(test)]
fn luminance(color: u32) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((color >> shift) & 0xff) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// WCAG contrast ratio between two colors, from 1 to 21.
#[cfg(test)]
pub(crate) fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failures(pairs: &[(&str, u32, u32)], minimum: f64) -> Vec<String> {
        pairs
            .iter()
            .filter(|(_, fg, bg)| contrast(*fg, *bg) < minimum)
            .map(|(name, fg, bg)| {
                format!("{name}: {fg:06x} on {bg:06x} = {:.2}", contrast(*fg, *bg))
            })
            .collect()
    }

    #[test]
    fn light_text_reads_on_every_light_background() {
        let t = &LIGHT;
        let texts = [
            ("fg", t.fg),
            ("muted", t.muted),
            ("subtle", t.subtle),
            ("info", t.info),
            ("link", t.link),
            ("danger", t.danger),
            ("warning", t.warning),
            ("success", t.success),
            ("running", t.running),
            ("unavailable", t.unavailable),
        ];
        let backgrounds = [
            t.bg,
            t.panel,
            t.sidebar,
            t.surface,
            t.hover,
            t.focus,
            t.control_hover,
            t.selected,
            t.input,
        ];
        let mut pairs: Vec<(&str, u32, u32)> = texts
            .iter()
            .flat_map(|&(name, fg)| backgrounds.iter().map(move |&bg| (name, fg, bg)))
            .collect();
        pairs.extend([
            ("on_primary", t.on_primary, t.primary),
            ("on_control", t.on_control, t.control_hover),
            ("on_selection", t.on_selection, t.selection),
            ("on_selected", t.on_selected, t.doc_hover),
            ("on_selected", t.on_selected, t.doc_selected),
            ("doc_ink", t.doc_ink, t.doc_paper),
            ("doc_ink on tab", t.doc_ink, t.doc_tab),
            ("doc_muted", t.doc_muted, t.doc_paper),
            ("doc_link", t.doc_link, t.doc_paper),
        ]);
        assert_eq!(failures(&pairs, 4.5), Vec::<String>::new());
    }

    #[test]
    fn light_ansi_colors_read_on_the_light_terminal() {
        let pairs: Vec<(&str, u32, u32)> = LIGHT
            .ansi
            .iter()
            .map(|&color| ("ansi", color, LIGHT.bg))
            .collect();
        // Black and white (0, 7, 8, 15) mostly paint backgrounds, so they need 3:1.
        let (fill, text): (Vec<_>, Vec<_>) = pairs
            .into_iter()
            .enumerate()
            .partition(|(i, _)| matches!(i, 0 | 7 | 8 | 15));
        let strip = |v: Vec<(usize, (&'static str, u32, u32))>| {
            v.into_iter().map(|(_, p)| p).collect::<Vec<_>>()
        };
        assert_eq!(failures(&strip(text), 4.5), Vec::<String>::new());
        assert_eq!(failures(&strip(fill), 3.0), Vec::<String>::new());
    }

    #[test]
    fn contrast_matches_the_wcag_reference_values() {
        assert_eq!(contrast(0x000000, 0xffffff), 21.0);
        assert!((contrast(0x767676, 0xffffff) - 4.54).abs() < 0.01);
    }

    #[test]
    fn dark_palette_preserves_legibility_and_terminal_ansi() {
        let t = &DARK;
        let text = [("foreground", t.fg), ("muted", t.muted), ("link", t.link)];
        let surfaces = [t.bg, t.panel, t.surface, t.selected, t.sidebar];
        let mut pairs: Vec<_> = text
            .into_iter()
            .flat_map(|(name, value)| {
                surfaces
                    .into_iter()
                    .map(move |surface| (name, value, surface))
            })
            .collect();
        pairs.push(("primary action", t.on_primary, t.primary));
        assert_eq!(failures(&pairs, 4.5), Vec::<String>::new());
        assert_eq!(
            t.ansi,
            [
                0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
                0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
            ]
        );
    }

    #[test]
    fn light_body_is_dimmer_than_pure_white() {
        assert!(luminance(LIGHT.bg) < luminance(0xffffff) - 0.05);
    }

    #[test]
    fn state_dir_prefers_xdg_then_the_platform_default() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        let all = &[
            ("XDG_STATE_HOME", "/xdg"),
            ("HOME", "/home/u"),
            ("LOCALAPPDATA", "/c/Users/u/AppData/Local"),
            ("USERPROFILE", "/c/Users/u"),
        ];
        assert_eq!(
            state_dir(env(all), false),
            Some(PathBuf::from("/xdg/remuda"))
        );
        assert_eq!(
            state_dir(env(all), true),
            Some(PathBuf::from("/xdg/remuda"))
        );
        assert_eq!(
            state_dir(env(&all[1..]), false),
            Some(PathBuf::from("/home/u/.local/state/remuda"))
        );
        assert_eq!(
            state_dir(env(&all[1..]), true),
            Some(PathBuf::from("/c/Users/u/AppData/Local/remuda"))
        );
        assert_eq!(
            state_dir(env(&all[3..]), true),
            Some(PathBuf::from("/c/Users/u/AppData/Local/remuda"))
        );
        assert_eq!(state_dir(env(&[("HOME", "/home/u")]), true), None);
        assert_eq!(
            state_dir(env(&[("XDG_STATE_HOME", "relative")]), false),
            None
        );
    }

    #[test]
    fn document_reader_text_is_legible_in_both_themes() {
        for theme in [&LIGHT, &DARK] {
            let pairs = [
                ("body", theme.doc_ink, theme.doc_paper),
                ("secondary", theme.doc_muted, theme.doc_paper),
                ("link", theme.doc_link, theme.doc_paper),
                ("tab", theme.doc_ink, theme.doc_tab),
                ("selected tab", theme.on_selected, theme.doc_selected),
            ];
            assert_eq!(failures(&pairs, 4.5), Vec::<String>::new());
        }
    }

    #[test]
    fn preference_picks_the_palette_and_system_follows_the_os() {
        assert_eq!(preference(), Preference::System);
        assert_eq!(theme().bg, DARK.bg);
        assert_eq!(theme().sidebar, DARK.sidebar);
        set_system_dark(false);
        assert_eq!(theme().bg, LIGHT.bg);
        assert_eq!(theme().sidebar, LIGHT.sidebar);
        assert_ne!(LIGHT.sidebar, DARK.sidebar);
        set_preference(Preference::Dark);
        assert_eq!(theme().bg, DARK.bg);
        set_preference(Preference::Light);
        set_system_dark(true);
        assert_eq!(theme().bg, LIGHT.bg);
        assert_eq!(Preference::System.next().next().next(), Preference::System);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("remuda-theme-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("remuda").join("gui-theme")
    }

    #[test]
    fn saved_preference_survives_a_restart() {
        let path = scratch("roundtrip");
        for choice in [Preference::Light, Preference::Dark, Preference::System] {
            save(&path, choice).unwrap();
            assert_eq!(load(&path), choice);
        }
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn missing_or_garbled_file_means_system() {
        let path = scratch("garbled");
        assert_eq!(load(&path), Preference::System);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [0xff, 0xfe, b'x']).unwrap();
        assert_eq!(load(&path), Preference::System);
        fs::write(&path, "sepia").unwrap();
        assert_eq!(load(&path), Preference::System);
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }
}

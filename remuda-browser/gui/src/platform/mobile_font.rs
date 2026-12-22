static TERMINAL_FONT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
pub(crate) fn register_ui_fallback(cx: &gpui::App) {
    use std::borrow::Cow;

    // Kit probes missing font families during init. Some Android installations
    // have none of the concrete fonts in GPUI's fallback list.
    let text = cx.text_system();
    if !text.all_font_names().iter().any(|name| name == "Noto Sans") {
        let bytes = include_bytes!("../../assets/NotoSans-Regular.ttf");
        let _ = text.add_fonts(vec![Cow::Borrowed(bytes)]);
    }
}

pub(crate) fn register_terminal_font(cx: &gpui::App) {
    let data = include_bytes!("../../assets/SourceCodePro-Regular.ttf");
    let text = cx.text_system();
    let family = "Source Code Pro";
    if text
        .add_fonts(vec![std::borrow::Cow::Borrowed(data)])
        .is_ok()
        && text.all_font_names().iter().any(|name| name == family)
    {
        let _ = TERMINAL_FONT.set(family);
    }
}

pub(crate) fn terminal_font() -> &'static str {
    TERMINAL_FONT.get().copied().unwrap_or(".SystemUIFont")
}

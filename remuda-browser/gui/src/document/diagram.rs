//! Rasterize Chat diagrams on an isolated native WebView and paint them with GPUI.

#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
mod renderer {
    use crate::document::{preview_protocol::Source, web, webview};
    use base64::Engine as _;
    use gpui::{AsyncWindowContext, RenderImage};
    use std::{io::Cursor, sync::Arc, time::Duration};

    const PNG_PREFIX: &str = "data:image/png;base64,";
    const MAX_ENCODED_BYTES: usize = 2 * 1024 * 1024;
    static RENDER_SLOTS: async_lock::Semaphore = async_lock::Semaphore::new(1);

    pub(crate) struct Reply(pub(super) async_channel::Sender<Result<String, &'static str>>);

    impl Reply {
        pub(crate) fn submit(&self, data: &str) {
            let result = if data.starts_with(PNG_PREFIX) && data.len() <= MAX_ENCODED_BYTES {
                Ok(data.to_owned())
            } else {
                Err("Diagram could not be rendered.")
            };
            let _ = self.0.try_send(result);
        }
    }

    pub(crate) async fn render(
        source: &str,
        dark: bool,
        cx: &mut AsyncWindowContext,
    ) -> Result<Arc<RenderImage>, &'static str> {
        #[cfg(all(test, any(target_os = "macos", windows)))]
        if let Ok(Some(result)) = cx.update(|_, app| {
            app.try_global::<super::Fixture>()
                .map(|fixture| (fixture.0)(source))
        }) {
            return result;
        }

        // The bundled JS is substantial. Limit native workers, including across
        // windows, and release the slot when a message leaves the view.
        let _slot = RENDER_SLOTS.acquire().await;
        let page = web::diagram_page(source, dark).ok_or("Diagram source is too large.")?;
        let (sender, receiver) = async_channel::bounded(1);
        let reply = Reply(sender.clone());
        let native = cx
            .update(|window, app| {
                webview::Preview::open(window, app, Arc::new(page), Source::Diagram(reply))
            })
            .map_err(|_| "Window closed.")?
            .map_err(|_| "Diagram renderer is unavailable.")?;

        let executor = cx.background_executor().clone();
        let timer = executor.timer(Duration::from_secs(10));
        let _timeout = executor.spawn(async move {
            timer.await;
            let _ = sender.try_send(Err("Diagram rendering timed out."));
        });
        let result = receiver.recv().await;
        drop(native);
        let encoded = result.map_err(|_| "Diagram renderer is unavailable.")??;
        executor
            .spawn(async move {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&encoded[PNG_PREFIX.len()..])
                    .ok()?;
                let (width, height) =
                    image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Png)
                        .into_dimensions()
                        .ok()?;
                if width > 2048 || height > 2048 {
                    return None;
                }
                crate::document::media::conversation_image(&bytes)
            })
            .await
            .ok_or("Diagram image is unavailable.")
    }
}

#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
pub(crate) use renderer::{render, Reply};

pub(crate) fn enabled() -> bool {
    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    return super::preview_protocol::enabled();
    #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
    false
}

#[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
pub(crate) async fn render(
    _: &str,
    _: bool,
    _: &mut gpui::AsyncWindowContext,
) -> Result<std::sync::Arc<gpui::RenderImage>, &'static str> {
    Err("Diagram renderer is unavailable.")
}

#[cfg(all(test, any(target_os = "macos", windows)))]
pub(crate) struct Fixture(
    pub(crate) fn(&str) -> Result<std::sync::Arc<gpui::RenderImage>, &'static str>,
);

#[cfg(all(test, any(target_os = "macos", windows)))]
impl gpui::Global for Fixture {}

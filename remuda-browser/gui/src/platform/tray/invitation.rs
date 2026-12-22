use crate::theme::theme;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, App, Bounds, Context, Window,
    WindowBounds, WindowOptions,
};
use gpui_kit::base::Button;
use qrcodegen::{QrCode, QrCodeEcc};
use remuda::cluster::{
    membership::join_token::BrowserPairingReceipt, operator::pairing::PairedInvitation,
};
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

const TITLE: &str = "Invite Remuda Browser";

struct Invitation {
    code: Arc<QrCode>,
    fingerprint: String,
}

enum Stage {
    Loading,
    Ready(Invitation),
    Accepted,
    Failed(String),
}

struct InviteWindow {
    stage: Stage,
}

pub(super) fn open() {
    gpui_kit::application().run(|app: &mut App| {
        let bounds = Bounds::centered(None, size(px(472.), px(560.)), app);
        let opened = app.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                is_resizable: false,
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(TITLE);
                crate::workspace::apply_theme(window, cx);
                #[cfg(windows)]
                crate::platform::windows::icon::install(window);
                #[cfg(target_os = "macos")]
                crate::platform::macos::icon::install();
                cx.new(|cx| {
                    let mut view = InviteWindow {
                        stage: Stage::Loading,
                    };
                    view.start(window, cx);
                    view
                })
            },
        );
        app.on_window_closed(|app, _| app.quit()).detach();
        crate::workspace::activate_when_opened(app, opened, |app, error| {
            remuda::workspace::desktop_tray::show_error(
                TITLE,
                format!("Could not open the invitation window. {error}"),
            );
            app.quit();
        });
    });
}

fn mint() -> io::Result<(Invitation, BrowserPairingReceipt)> {
    let cli = super::installed_cli()?;
    let output = super::cli_command(&cli, &["cluster", "invite", "--owner"]).output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "Could not create a Browser invitation. Check that the cluster is initialized and the listener is reachable.",
        ));
    }
    let line = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    let invite = PairedInvitation::decode(line.trim_end())?;
    if !matches!(&invite, PairedInvitation::Client(_)) {
        return Err(io::Error::other(
            "Remuda returned an unexpected invitation type.",
        ));
    }
    let link = invite.browser_link()?;
    let receipt = BrowserPairingReceipt::open(&invite.issuer().token)?;
    let invitation = Invitation {
        fingerprint: invite.issuer().issuer_fingerprint.clone(),
        code: Arc::new(QrCode::encode_text(&link, QrCodeEcc::Medium).map_err(io::Error::other)?),
    };
    Ok((invitation, receipt))
}

impl InviteWindow {
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Loading;
        cx.notify();
        let executor = cx.background_executor().clone();
        let result = executor.spawn(async move { mint() });
        cx.spawn_in(window, async move |view, cx| {
            let (invitation, receipt) = match result.await {
                Ok(result) => result,
                Err(error) => {
                    let _ = view.update_in(cx, |view, _, cx| {
                        view.stage = Stage::Failed(error.to_string());
                        cx.notify();
                    });
                    return;
                }
            };
            if view
                .update_in(cx, |view, _, cx| {
                    view.stage = Stage::Ready(invitation);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }

            let deadline = Instant::now() + Duration::from_secs(600);
            let accepted = loop {
                let receipt = receipt.clone();
                match executor.spawn(async move { receipt.accepted() }).await {
                    Ok(false) | Err(_) if Instant::now() < deadline => {
                        executor.timer(Duration::from_secs(1)).await;
                    }
                    result => break result,
                }
            };
            let stage = match accepted {
                Ok(true) => Stage::Accepted,
                Ok(false) => Stage::Failed(
                    "No pairing confirmation arrived before the invitation expired.".into(),
                ),
                Err(_) => Stage::Failed("Could not check the invitation on this node.".into()),
            };
            let accepted = matches!(stage, Stage::Accepted);
            if view
                .update_in(cx, |view, _, cx| {
                    view.stage = stage;
                    cx.notify();
                })
                .is_err()
                || !accepted
            {
                return;
            }
            #[cfg(target_os = "macos")]
            let posted = crate::platform::notifications::macos::post_pairing()
                .recv()
                .await
                .unwrap_or(false);
            #[cfg(windows)]
            let posted = executor
                .spawn(async { crate::platform::windows::notifications::post_pairing() })
                .await;
            if posted {
                let _ = view.update_in(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
    }
}

fn control(id: impl Into<gpui::ElementId>, label: impl Into<gpui::SharedString>) -> Button {
    let colors = theme();
    Button::new(id)
        .py_2()
        .px_3()
        .rounded_md()
        .bg(rgb(colors.surface))
        .hover(|button| button.bg(rgb(colors.hover)))
        .focus_visible(|button| button.bg(rgb(colors.selected)))
        .child(label.into())
}

fn qr_picture(code: Arc<QrCode>) -> impl IntoElement {
    let modules = code.size() + 8;
    let step = (340 / modules).max(1);
    let edge = px((modules * step) as f32);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            window.paint_quad(fill(bounds, gpui::white()));
            for y in 0..code.size() {
                for x in 0..code.size() {
                    if code.get_module(x, y) {
                        let left = px(((x + 4) * step) as f32);
                        let top = px(((y + 4) * step) as f32);
                        let square = px(step as f32);
                        window.paint_quad(fill(
                            Bounds::new(bounds.origin + point(left, top), size(square, square)),
                            gpui::black(),
                        ));
                    }
                }
            }
        },
    )
    .size(edge)
}

impl Render for InviteWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme();
        let mut root = div()
            .id("invite-browser")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(rgb(colors.bg))
            .text_color(rgb(colors.fg))
            .child(div().text_xl().child(TITLE));
        match &self.stage {
            Stage::Loading => root = root.child("Creating invitation…"),
            Stage::Ready(invitation) => {
                root = root
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .child(qr_picture(invitation.code.clone())),
                    )
                    .child("Scan with your phone or tablet camera and compare the fingerprints.")
                    .child(div().text_xs().child(invitation.fingerprint.clone()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(colors.muted))
                            .child("Read/write access · Single use · Expires after 10 minutes"),
                    );
            }
            Stage::Accepted => {
                root = root.child("Remuda Browser paired successfully.").child(
                    control("close-invitation", "Done")
                        .on_click(|_, window, _| window.remove_window()),
                );
            }
            Stage::Failed(error) => {
                root = root.child(error.clone()).child(
                    control("retry-invite", "Retry")
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                );
            }
        }
        root
    }
}

use crate::theme::theme;
use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, FocusHandle, KeyDownEvent, Window,
    WindowBounds, WindowOptions,
};
use remuda::workspace::onboarding::{self, LocalNode};
use remuda_client_core::ssh::valid_ssh_destination;
use std::{path::Path, process::Command};

pub(super) fn open(node: Option<LocalNode>) {
    gpui_kit::application().run(move |app: &mut App| {
        let bounds = Bounds::centered(
            None,
            size(px(480.), px(if node.is_some() { 340. } else { 175. })),
            app,
        );
        let opened = app.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                is_resizable: false,
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Open Remuda");
                crate::workspace::apply_theme(window, cx);
                #[cfg(windows)]
                crate::platform::windows::icon::install(window);
                #[cfg(target_os = "macos")]
                crate::platform::macos::icon::install();
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                cx.new(|_| Picker {
                    node,
                    setting_up: false,
                    host: String::new(),
                    replace: false,
                    error: None,
                    focus,
                })
            },
        );
        app.on_window_closed(|app, _| app.quit()).detach();
        crate::workspace::activate_when_opened(app, opened, |app, error| {
            eprintln!("remuda tray: cannot open the Browser host prompt: {error}");
            app.quit();
        });
    });
}

struct Picker {
    node: Option<LocalNode>,
    setting_up: bool,
    host: String,
    replace: bool,
    error: Option<String>,
    focus: FocusHandle,
}

fn browser_command(gui: &Path, host: &str) -> Option<Command> {
    if !valid_ssh_destination(host) {
        return None;
    }
    let mut command = Command::new(gui);
    command.args(["--browser", host]);
    Some(command)
}

fn open_local() -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    Command::new(executable)
        .arg("--browser-auto")
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Cannot open the Remuda workspace: {error}"))
}

impl Picker {
    fn submit(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let gui = match std::env::current_exe() {
            Ok(gui) => gui,
            Err(error) => {
                self.error = Some(format!("Cannot locate Browser: {error}"));
                cx.notify();
                return;
            }
        };
        match browser_command(&gui, &self.host) {
            None => self.error = Some("Enter a hostname, IP address, or SSH alias.".into()),
            Some(mut command) => match command.spawn() {
                Ok(_) => cx.quit(),
                Err(error) => self.error = Some(format!("Cannot start Browser: {error}")),
            },
        }
        cx.notify();
    }

    fn setup_local(&mut self, cx: &mut Context<Self>) {
        if self.setting_up {
            return;
        }
        let Some(action) = self.node.as_ref().and_then(LocalNode::action) else {
            return;
        };
        let Some(cli) = onboarding::desktop_cli() else {
            self.error = Some("Cannot locate the Remuda CLI.".into());
            cx.notify();
            return;
        };
        self.setting_up = true;
        self.error = None;
        cx.notify();
        let setup = cx.background_executor().spawn(async move {
            let result = onboarding::setup_local(&cli, "default", action);
            let node = onboarding::local_node(
                &remuda_client_core::ipc::socket_path("default"),
                Some(&cli),
            );
            (result, node)
        });
        cx.spawn(async move |view, cx| {
            let (result, node) = setup.await;
            let _ = view.update(cx, |view, cx| {
                view.setting_up = false;
                view.node = Some(node);
                match result.and_then(|()| open_local()) {
                    Ok(()) => cx.quit(),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn append(&mut self, text: &str) {
        if self.replace {
            self.host.clear();
            self.replace = false;
        }
        let remaining = 255usize.saturating_sub(self.host.len());
        self.host.extend(
            text.chars()
                .filter(|ch| ch.is_ascii_graphic())
                .take(remaining),
        );
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let shortcut = if cfg!(target_os = "macos") {
            key.modifiers.platform
        } else {
            key.modifiers.control
        };
        self.error = None;
        match key.key.as_str() {
            "escape" => cx.quit(),
            "enter" => self.submit(window, cx),
            "a" if shortcut => self.replace = true,
            "v" if shortcut => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.append(text.trim());
                }
            }
            "backspace" if self.replace => {
                self.host.clear();
                self.replace = false;
            }
            "backspace" => {
                self.host.pop();
            }
            _ if !shortcut => {
                if let Some(text) = &key.key_char {
                    self.append(text);
                }
            }
            _ => {}
        }
        cx.stop_propagation();
        cx.notify();
    }
}

#[cfg(test)]
#[test]
fn browser_picker_uses_the_installed_gui_and_one_validated_host() {
    let gui = Path::new("/installed/remuda-gui");
    let command = browser_command(gui, "alice@studio").unwrap();
    assert_eq!(command.get_program(), gui.as_os_str());
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["--browser", "alice@studio"]
    );
    for host in ["", "-F", "studio other", "studio;other"] {
        assert!(browser_command(gui, host).is_none());
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("browser-host-picker")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .p_4()
            .bg(rgb(theme().panel))
            .text_color(rgb(theme().fg))
            .when(cfg!(target_os = "macos"), |root| root.font_family("Menlo"))
            .when_some(self.node.as_ref(), |root, node| {
                root.child(
                    div()
                        .mb_3()
                        .child("Use this device")
                        .child(div().text_sm().child(node.description().to_owned()))
                        .when(self.setting_up, |section| {
                            section.child("Preparing local daemon…")
                        })
                        .when_some(
                            node.action().filter(|_| !self.setting_up),
                            |section, action| {
                                section.child(
                                    div()
                                        .id("prepare-local")
                                        .mt_1()
                                        .px_2()
                                        .py_1()
                                        .bg(rgb(theme().selected))
                                        .cursor_pointer()
                                        .child(action.label())
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.setup_local(cx)),
                                        ),
                                )
                            },
                        ),
                )
            })
            .child("SSH host or alias")
            .child(
                div()
                    .my_2()
                    .px_2()
                    .py_1()
                    .border_1()
                    .border_color(rgb(theme().accent))
                    .bg(rgb(if self.replace {
                        theme().selected
                    } else {
                        theme().bg
                    }))
                    .truncate()
                    .child(if self.host.is_empty() {
                        "user@host".into()
                    } else {
                        self.host.clone()
                    }),
            )
            .child(
                div()
                    .id("connect-browser")
                    .px_2()
                    .py_1()
                    .bg(rgb(theme().selected))
                    .cursor_pointer()
                    .child("Connect")
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
            .when(self.node.is_some(), |root| {
                root.child(
                    div()
                        .id("workspace-updates")
                        .mt_2()
                        .cursor_pointer()
                        .child("Versions, updates and tray settings")
                        .on_click(|_, _, _| super::open_updates()),
                )
            })
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    div()
                        .pt_1()
                        .text_sm()
                        .text_color(rgb(theme().danger))
                        .child(error),
                )
            })
    }
}

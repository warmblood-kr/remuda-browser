use crate::theme::theme;
use gpui::{
    div, prelude::*, px, relative, rgb, size, Animation, AnimationExt, App, Bounds, Context,
    FontWeight, ScrollHandle, SharedString, Window, WindowBounds, WindowOptions,
};
use gpui_kit::base::Button;
use remuda::workspace::onboarding::{self, UpdateRow, UpdateStatus};
use std::{
    cell::Cell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

mod details;
mod job;
use job::{Action, Operation, Phase};

pub(super) fn open() {
    gpui_kit::application().run(|app: &mut App| {
        crate::widgets::init_kit(app);
        let updating = Rc::new(Cell::new(false));
        keep_alive_during_update(app, updating.clone());
        let bounds = Bounds::centered(None, size(px(650.), px(590.)), app);
        let opened = app.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| updates_view(window, cx, onboarding::desktop_cli(), updating),
        );
        crate::workspace::activate_when_opened(app, opened, |app, error| {
            eprintln!("Cannot open Remuda Updates: {error}");
            app.quit();
        });
    });
}

fn keep_alive_during_update(app: &mut App, updating: Rc<Cell<bool>>) {
    // Windows otherwise quits automatically on the last window. Keep the CLI's
    // pipes open until the worker exits even if the user dismisses Updates.
    app.set_quit_mode(gpui::QuitMode::Explicit);
    app.on_window_closed(move |app, _| {
        if !updating.get() {
            app.quit();
        }
    })
    .detach();
}

fn updates_view(
    window: &mut Window,
    cx: &mut App,
    cli: Option<PathBuf>,
    updating: Rc<Cell<bool>>,
) -> gpui::Entity<Updates> {
    window.set_window_title("Remuda Updates");
    crate::workspace::apply_theme(window, cx);
    cx.new(|cx| {
        let mut view = Updates::new(cli, updating);
        view.refresh(cx);
        view
    })
}

pub(super) fn read_status(cli: &Path) -> Result<UpdateStatus, String> {
    serde_json::from_slice(&command_output(cli, &["upgrade", "--status-json"])?)
        .map_err(|error| format!("Cannot read update status: {error}"))
}

fn command_output(cli: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = super::cli_command(cli, args);
    if let Some(directory) = cli.parent() {
        command.env("REMUDA_INSTALL_DIR", directory);
    }
    let output = command.output().map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .lines()
        .last()
        .filter(|line| !line.is_empty())
        .map_or_else(
            || format!("Remuda exited with {}", output.status),
            str::to_owned,
        ))
}

#[derive(Clone, Debug)]
enum Outcome {
    Running(Phase),
    Completed,
    Failed(Phase, String),
}

struct Updates {
    cli: Option<PathBuf>,
    status: Option<UpdateStatus>,
    checking: bool,
    status_error: Option<String>,
    login: Option<Result<bool, String>>,
    settings_open: bool,
    list_scroll: ScrollHandle,
    updating: Rc<Cell<bool>>,
    outcomes: BTreeMap<String, Outcome>,
}

const SETTINGS: &str = "settings";

impl Updates {
    fn new(cli: Option<PathBuf>, updating: Rc<Cell<bool>>) -> Self {
        let status_error = cli
            .is_none()
            .then(|| "Cannot locate the Remuda CLI. Open Updates from the installed tray.".into());
        Self {
            cli,
            status: None,
            checking: false,
            status_error,
            login: None,
            settings_open: false,
            list_scroll: ScrollHandle::new(),
            updating,
            outcomes: BTreeMap::new(),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(cli) = self.cli.clone().filter(|_| !self.checking) else {
            return;
        };
        self.checking = true;
        self.status_error = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            (
                read_status(&cli),
                super::login::status(&cli).map_err(|error| error.to_string()),
            )
        });
        cx.spawn(async move |view, cx| {
            let (status, login) = task.await;
            let _ = view.update(cx, |view, cx| {
                view.checking = false;
                match status {
                    Ok(status) => view.status = Some(status),
                    Err(error) => view.status_error = Some(error),
                }
                view.login = Some(login);
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&mut self, key: String, action: Action, cx: &mut Context<Self>) {
        let Some(cli) = self.cli.clone().filter(|_| self.can_update()) else {
            return;
        };
        let phase = action.initial_phase();
        let events = match Operation::start(cli, action) {
            Ok(events) => events,
            Err(error) => {
                self.outcomes
                    .insert(key, Outcome::Failed(phase, error.to_string()));
                cx.notify();
                return;
            }
        };
        let updating = self.updating.clone();
        updating.set(true);
        self.outcomes.insert(key.clone(), Outcome::Running(phase));
        cx.notify();
        cx.spawn(async move |view, cx| {
            while let Ok(progress) = events.progress.recv().await {
                let _ = view.update(cx, |view, cx| {
                    view.outcomes
                        .insert(key.clone(), Outcome::Running(progress));
                    cx.notify();
                });
            }
            let result = events
                .result
                .recv()
                .await
                .unwrap_or_else(|_| Err("The update worker stopped.".into()));
            updating.set(false);
            let _ = view.update(cx, |view, cx| {
                let phase = match view.outcomes.get(&key) {
                    Some(Outcome::Running(phase)) => *phase,
                    _ => phase,
                };
                view.outcomes.insert(
                    key,
                    match result {
                        Ok(()) => Outcome::Completed,
                        Err(error) => Outcome::Failed(phase, error),
                    },
                );
                view.refresh(cx);
                cx.notify();
            });
            cx.update(|app| {
                if app.windows().is_empty() {
                    app.quit();
                }
            });
        })
        .detach();
    }

    fn can_update(&self) -> bool {
        !self.updating.get() && !self.checking && self.status_error.is_none()
    }

    fn row(&self, row: &UpdateRow, cx: &mut Context<Self>) -> impl IntoElement {
        let args: Option<Vec<String>> = row
            .upgrade_args()
            .map(|args| args.into_iter().map(str::to_owned).collect());
        let colors = theme();
        let outcome = self.outcomes.get(&row.component);
        let title = match row.component.as_str() {
            "cli" => "Remuda CLI",
            "daemon" => "Remuda Node",
            "app browser" => "Remuda Browser",
            "app tui" => "Remuda TUI",
            "app tray" => "Remuda Tray",
            "mod butler" => "Butler",
            name => name.strip_prefix("mod ").unwrap_or(name),
        };
        let label = match row.status.as_str() {
            "upgrade available" => "Update available",
            "up to date" => "Up to date",
            "not installed" => "Not installed",
            other => other,
        };
        div()
            .id(SharedString::from(format!("update-row-{}", row.component)))
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .p_3()
            .bg(rgb(colors.bg))
            .border_1()
            .border_color(rgb(colors.divider))
            .rounded_md()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_3()
                    .gap_y_1()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_owned()),
                    )
                    .when_some(args, |line, args| {
                        let control_id = format!("update-{}", row.component);
                        let label = match outcome {
                            Some(Outcome::Running(_)) => "Updating",
                            Some(Outcome::Failed(..)) => "Retry",
                            _ => "Update",
                        };
                        line.child(
                            update_button(SharedString::from(control_id), label)
                                .disabled(!self.can_update())
                                .on_click(cx.listener({
                                    let key = row.component.clone();
                                    move |view, _, _, cx| {
                                        view.start(
                                            key.clone(),
                                            Action::Command(args.clone(), Phase::Starting),
                                            cx,
                                        )
                                    }
                                })),
                        )
                    }),
            )
            .child(match outcome {
                Some(outcome) => outcome_view(outcome).into_any_element(),
                None => div()
                    .debug_selector(|| format!("update-status-{}", row.component))
                    .id(SharedString::from(format!(
                        "update-status-{}",
                        row.component
                    )))
                    .text_sm()
                    .text_color(rgb(if row.upgrade_args().is_some() {
                        colors.info
                    } else {
                        colors.muted
                    }))
                    .child(label.to_owned())
                    .into_any_element(),
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_1()
                    .text_xs()
                    .text_color(rgb(colors.muted))
                    .child(detail("Installed", &row.installed))
                    .when(row.available != row.installed, |info| {
                        info.child(detail("Available", &row.available))
                    })
                    .when(!matches!(row.source.as_str(), "" | "-"), |info| {
                        info.child(detail("Source", &row.source))
                    }),
            )
    }
}

fn update_button(id: impl Into<SharedString>, label: &'static str) -> Button {
    let id = id.into();
    let colors = theme();
    Button::new(id.clone())
        .debug_selector(move || id.to_string())
        .px_2()
        .py_1()
        .rounded_sm()
        .text_sm()
        .line_height(gpui::TextStyle::default().line_height)
        .border_1()
        .border_color(rgb(colors.border))
        .bg(rgb(colors.surface))
        .text_color(rgb(colors.fg))
        .cursor_pointer()
        .hover(move |button| button.bg(rgb(colors.control_hover)))
        .focus_visible(move |button| button.border_color(rgb(colors.accent)))
        .styles(move |styles| {
            styles.disabled(|button| button.bg(rgb(colors.bg)).text_color(rgb(colors.muted)))
        })
        .child(label)
}

fn detail(name: &'static str, value: &str) -> gpui::Div {
    // Keep the full build ID readable at narrow widths, even without spaces.
    let value = value.replace(['\r', '\n'], " ");
    let mut wrapped = String::with_capacity(value.len());
    for (index, ch) in value.chars().enumerate() {
        if index > 0 && index % 24 == 0 {
            wrapped.push('\u{200b}');
        }
        wrapped.push(ch);
    }
    div()
        .min_w_0()
        .max_w_full()
        .child(format!("{name}  {wrapped}"))
}

fn outcome_view(outcome: &Outcome) -> impl IntoElement {
    let colors = theme();
    let text = |color, label: String| div().text_sm().text_color(rgb(color)).child(label);
    div().flex().flex_col().gap_1().children(match outcome {
        Outcome::Running(phase) => vec![
            text(colors.info, phase.description())
                .id("update-phase")
                .into_any_element(),
            progress_bar(phase.fraction()).into_any_element(),
        ],
        Outcome::Completed => vec![text(colors.success, "Update completed".into())
            .id("update-completed")
            .debug_selector(|| "update-completed".into())
            .into_any_element()],
        Outcome::Failed(phase, error) => vec![
            text(colors.danger, phase.failure().into())
                .id("update-failed")
                .debug_selector(|| "update-failed".into())
                .into_any_element(),
            detail("Details", error)
                .text_xs()
                .text_color(rgb(colors.muted))
                .into_any_element(),
        ],
    })
}

fn progress_bar(fraction: Option<f32>) -> impl IntoElement {
    let colors = theme();
    let bar = div().h_full().rounded_full().bg(rgb(colors.info));
    div()
        .id("update-progress")
        .relative()
        .w_full()
        .h(px(5.))
        .rounded_full()
        .bg(rgb(colors.track))
        .overflow_hidden()
        .child(match fraction {
            Some(fraction) => bar.w(relative(fraction)).into_any_element(),
            None => bar
                .absolute()
                .w(relative(0.28))
                .with_animation(
                    "indeterminate-update",
                    Animation::new(Duration::from_millis(1400))
                        .repeat()
                        .with_max_fps(20.),
                    |bar, phase| bar.left(relative(0.72 * (1. - (2. * phase - 1.).abs()))),
                )
                .into_any_element(),
        })
}

impl Render for Updates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme();
        div()
            .id("remuda-updates")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(colors.panel))
            .text_color(rgb(colors.fg))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(colors.divider))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Updates on this device"),
                    )
                    .child(
                        update_button(
                            "refresh-updates",
                            if self.checking {
                                "Checking…"
                            } else {
                                "Check again"
                            },
                        )
                        .disabled(self.cli.is_none() || self.checking || self.updating.get())
                        .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                    ),
            )
            .child(crate::widgets::scroll_area(
                &self.list_scroll,
                gpui_kit::base::ScrollbarMode::Always,
                colors,
                div()
                    .id("remuda-update-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.list_scroll)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .when_some(self.status_error.as_ref(), |root, error| {
                        root.child(
                            detail("Could not check updates.", error)
                                .text_sm()
                                .text_color(rgb(colors.danger)),
                        )
                    })
                    .when(self.status.is_none() && self.checking, |root| {
                        root.child(
                            div()
                                .text_sm()
                                .text_color(rgb(colors.muted))
                                .child("Checking installed and available versions…"),
                        )
                    })
                    .when_some(self.status.as_ref(), |root, status| {
                        root.when_some(status.activation.as_ref(), |list, message| {
                            list.child(
                                div()
                                    .flex_none()
                                    .text_sm()
                                    .text_color(rgb(colors.warning))
                                    .child(message.clone()),
                            )
                        })
                        .children(status.components.iter().map(|row| self.row(row, cx)))
                        .child(
                            update_button(
                                "update-settings",
                                if self.settings_open {
                                    "Hide Node and Tray details"
                                } else {
                                    "Node and Tray details"
                                },
                            )
                            .self_start()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.settings_open = !view.settings_open;
                                cx.notify();
                            })),
                        )
                        .when(self.settings_open, |root| {
                            root.child(self.settings(status, cx))
                        })
                    }),
            ))
    }
}

#[cfg(test)]
mod tests;

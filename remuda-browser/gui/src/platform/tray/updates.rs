use crate::theme::theme;
use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, SharedString, Window, WindowBounds,
    WindowOptions,
};
use gpui_kit::base::Button;
use remuda::workspace::onboarding::{self, UpdateRow, UpdateStatus};
use std::path::{Path, PathBuf};

pub(super) fn open() {
    gpui_kit::application().run(|app: &mut App| {
        crate::widgets::init_kit(app);
        let bounds = Bounds::centered(None, size(px(650.), px(490.)), app);
        let opened = app.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("Remuda Updates");
                crate::workspace::apply_theme(window, cx);
                cx.new(|cx| {
                    let mut view = Updates {
                        cli: onboarding::desktop_cli(),
                        status: None,
                        busy: false,
                        message: None,
                        login: None,
                    };
                    view.load(None, cx);
                    view
                })
            },
        );
        app.on_window_closed(|app, _| app.quit()).detach();
        crate::workspace::activate_when_opened(app, opened, |app, error| {
            eprintln!("Cannot open Remuda Updates: {error}");
            app.quit();
        });
    });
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

struct Updates {
    cli: Option<PathBuf>,
    status: Option<UpdateStatus>,
    busy: bool,
    message: Option<String>,
    login: Option<Result<bool, String>>,
}

impl Updates {
    fn load(&mut self, args: Option<Vec<String>>, cx: &mut Context<Self>) {
        let Some(cli) = self.cli.clone() else {
            self.message = Some(
                "Cannot locate the Remuda CLI. Open this window from remuda or the installed tray."
                    .into(),
            );
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.message = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let applied = args.as_ref().map(|args| {
                let args: Vec<_> = args.iter().map(String::as_str).collect();
                command_output(&cli, &args)
            });
            (
                applied,
                read_status(&cli),
                super::login::status(&cli).map_err(|error| error.to_string()),
            )
        });
        cx.spawn(async move |view, cx| {
            let (applied, status, login) = task.await;
            let _ = view.update(cx, |view, cx| {
                view.busy = false;
                view.login = Some(login);
                view.message = applied.map(|result| match result {
                    Ok(_) => {
                        "Update command completed. See the installed and running versions below."
                            .into()
                    }
                    Err(error) => error,
                });
                match status {
                    Ok(status) => view.status = Some(status),
                    Err(error) => {
                        view.status = None;
                        view.message = Some(view.message.take().map_or_else(
                            || error.clone(),
                            |previous| format!("{previous}\n{error}"),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_login(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(cli) = self.cli.as_deref() else {
            return;
        };
        self.login = Some(
            super::login::set(cli, enabled)
                .and_then(|()| super::login::status(cli))
                .map_err(|error| error.to_string()),
        );
        cx.notify();
    }

    fn rollout(
        &self,
        progress: &remuda::distribution::RolloutOverview,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let paused = progress.paused;
        div()
            .py_2()
            .child(format!(
                "Cluster rollout · {} of {} verified",
                progress.verified,
                progress.targets.len()
            ))
            .children(progress.targets.iter().enumerate().map(|(index, target)| {
                let state = if index < progress.verified {
                    "Verified"
                } else if index == progress.verified && !paused {
                    "Current target"
                } else {
                    "Waiting"
                };
                let butler = target
                    .butler_release
                    .as_deref()
                    .map(|version| format!(" · Butler {version}"))
                    .unwrap_or_default();
                div().text_sm().child(format!(
                    "{} · {} · target Node {}{butler}",
                    target.node, state, target.daemon_build
                ))
            }))
            .when_some(progress.message.as_ref(), |root, message| {
                root.child(div().text_sm().child(message.clone()))
            })
            .when(
                (progress.follow_releases || progress.verified < progress.targets.len())
                    && !self.busy,
                |root| {
                    root.child(
                        Button::new("pause-resume-cluster-rollout")
                            .child(if paused {
                                "Resume rollout"
                            } else {
                                "Pause rollout"
                            })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let action = if paused { "resume" } else { "pause" };
                                view.load(
                                    Some(["daemon", "rollout", action].map(str::to_owned).to_vec()),
                                    cx,
                                );
                            })),
                    )
                },
            )
    }

    fn row(&self, row: &UpdateRow, cx: &mut Context<Self>) -> impl IntoElement {
        let args: Option<Vec<String>> = row
            .upgrade_args()
            .map(|args| args.into_iter().map(str::to_owned).collect());
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(theme().selected))
            .child(
                div()
                    .min_w_0()
                    .child(format!("{} · {}", row.component, row.status))
                    .child(div().text_sm().child(format!(
                        "Installed {}   Available {}   {}",
                        row.installed, row.available, row.source
                    ))),
            )
            .when_some(args.filter(|_| !self.busy), |line, args| {
                line.child(
                    Button::new(SharedString::from(format!("update-{}", row.component)))
                        .child("Update")
                        .on_click(
                            cx.listener(move |view, _, _, cx| view.load(Some(args.clone()), cx)),
                        ),
                )
            })
    }
}

impl Render for Updates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme();
        div()
            .id("remuda-updates")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .bg(rgb(colors.panel))
            .text_color(rgb(colors.fg))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Updates on this device")
                    .when(!self.busy, |heading| {
                        heading.child(
                            Button::new("refresh-updates")
                                .child("Check again")
                                .on_click(cx.listener(|view, _, _, cx| view.load(None, cx))),
                        )
                    }),
            )
            .child(div().text_sm().child(format!(
                "This window: {}",
                remuda::distribution::BUILD_VERSION
            )))
            .when(self.busy, |root| root.child("Checking update status…"))
            .when_some(self.message.as_ref(), |root, message| {
                root.child(message.clone())
            })
            .when_some(self.login.as_ref(), |root, login| {
                root.child(match login {
                    Ok(enabled) => div().py_2().child(
                        Button::new("tray-at-login")
                            .child(if *enabled {
                                "Remove tray login registration"
                            } else {
                                "Start tray at login"
                            })
                            .on_click(cx.listener({
                                let enable = !*enabled;
                                move |view, _, _, cx| view.toggle_login(enable, cx)
                            })),
                    ),
                    Err(error) => div()
                        .text_sm()
                        .child(format!("Tray login setting: {error}")),
                })
            })
            .when_some(self.status.as_ref(), |root, status| {
                root.child(
                    div()
                        .py_2()
                        .child(format!(
                            "Daemon {} · {}",
                            status.server, status.running_daemon
                        ))
                        .when_some(status.running_butler.as_deref(), |node, butler| {
                            node.child(format!(
                                "Butler running · {}",
                                if butler.is_empty() {
                                    "inactive"
                                } else {
                                    butler
                                }
                            ))
                        })
                        .when_some(status.activation.as_ref(), |node, activation| {
                            node.child(activation.clone())
                        }),
                )
                .when_some(status.auto_prepare.as_ref(), |root, prepare| {
                    let enabled = prepare.enabled;
                    root.child(
                        div()
                            .py_2()
                            .child(
                                Button::new("auto-prepare-updates")
                                    .child(if enabled {
                                        "Pause automatic preparation"
                                    } else {
                                        "Enable automatic preparation"
                                    })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        let setting = if enabled { "off" } else { "on" };
                                        let args = ["daemon", "auto-prepare", setting]
                                            .map(str::to_owned)
                                            .to_vec();
                                        view.load(Some(args), cx);
                                    })),
                            )
                            .when_some(prepare.result.as_ref(), |node, result| {
                                node.child(div().text_sm().child(result.clone()))
                            })
                            .when_some(prepare.selection.as_ref(), |node, candidate| {
                                let id = candidate.id.clone();
                                let result = if candidate.active == Some(true) {
                                    "Active"
                                } else {
                                    "Prepared"
                                };
                                node.child(
                                    div()
                                        .text_sm()
                                        .child(format!("{result} Node {}", candidate.node_build)),
                                )
                                .when_some(candidate.butler_release.as_deref(), |node, butler| {
                                    node.child(
                                        div().text_sm().child(format!("{result} Butler {butler}")),
                                    )
                                })
                                .when(candidate.verification_pending, |node| {
                                    node.child(
                                        div().text_sm().child(
                                            "The previous activation still needs verification.",
                                        ),
                                    )
                                })
                                .when(
                                    candidate.can_apply && !self.busy,
                                    |node| {
                                        node.child(
                                            Button::new("apply-prepared-update")
                                                .child(if candidate.verification_pending {
                                                    "Resume interrupted update"
                                                } else {
                                                    "Apply prepared update"
                                                })
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.load(
                                                        Some(vec![
                                                            "daemon".into(),
                                                            "apply".into(),
                                                            id.clone(),
                                                        ]),
                                                        cx,
                                                    );
                                                })),
                                        )
                                    },
                                )
                            }),
                    )
                })
                .when_some(status.rollout.as_ref(), |root, rollout| {
                    root.child(self.rollout(rollout, cx))
                })
                .children(status.components.iter().map(|row| self.row(row, cx)))
            })
    }
}

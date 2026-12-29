use super::{
    detail, outcome_view, theme, update_button, Action, Phase, UpdateStatus, Updates, SETTINGS,
};
use gpui::{div, prelude::*, rgb, Context};

impl Updates {
    fn settings_command(&mut self, args: impl IntoIterator<Item = String>, cx: &mut Context<Self>) {
        self.start(
            SETTINGS.into(),
            Action::Command(args.into_iter().collect(), Phase::Applying),
            cx,
        );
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
                    && self.can_update(),
                |root| {
                    root.child(
                        update_button(
                            "pause-resume-cluster-rollout",
                            if paused {
                                "Resume rollout"
                            } else {
                                "Pause rollout"
                            },
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let action = if paused { "resume" } else { "pause" };
                            view.settings_command(
                                ["daemon", "rollout", action].map(str::to_owned),
                                cx,
                            );
                        })),
                    )
                },
            )
    }

    pub(super) fn settings(
        &self,
        status: &UpdateStatus,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .text_color(rgb(theme().muted))
            .when_some(self.outcomes.get(SETTINGS), |root, outcome| {
                root.child(outcome_view(outcome))
            })
            .when_some(self.login.as_ref(), |root, login| {
                root.child(match login {
                    Ok(enabled) => div().py_2().child(
                        update_button(
                            "tray-at-login",
                            if *enabled {
                                "Remove tray login registration"
                            } else {
                                "Start tray at login"
                            },
                        )
                        .disabled(!self.can_update())
                        .on_click(cx.listener({
                            let enable = !*enabled;
                            move |view, _, _, cx| {
                                view.start(SETTINGS.into(), Action::Login(enable), cx)
                            }
                        })),
                    ),
                    Err(error) => div()
                        .text_sm()
                        .child(format!("Tray login setting: {error}")),
                })
            })
            .child(
                div()
                    .py_2()
                    .child(detail("This window", remuda::distribution::BUILD_VERSION))
                    .child(detail(
                        "Running Node",
                        &format!("{} · {}", status.server, status.running_daemon),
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
                    }),
            )
            .when_some(status.auto_prepare.as_ref(), |root, prepare| {
                let enabled = prepare.enabled;
                root.child(
                    div()
                        .py_2()
                        .child(
                            update_button(
                                "auto-prepare-updates",
                                if enabled {
                                    "Pause automatic preparation"
                                } else {
                                    "Enable automatic preparation"
                                },
                            )
                            .disabled(!self.can_update())
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    let setting = if enabled { "off" } else { "on" };
                                    let args = ["daemon", "auto-prepare", setting]
                                        .map(str::to_owned)
                                        .to_vec();
                                    view.settings_command(args, cx);
                                },
                            )),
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
                                    div()
                                        .text_sm()
                                        .child("The previous activation still needs verification."),
                                )
                            })
                            .when(
                                candidate.can_apply && self.can_update(),
                                |node| {
                                    node.child(
                                        update_button(
                                            "apply-prepared-update",
                                            if candidate.verification_pending {
                                                "Resume interrupted update"
                                            } else {
                                                "Apply prepared update"
                                            },
                                        )
                                        .on_click(
                                            cx.listener(move |view, _, _, cx| {
                                                view.settings_command(
                                                    ["daemon".into(), "apply".into(), id.clone()],
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                },
                            )
                        }),
                )
            })
            .when_some(status.rollout.as_ref(), |root, rollout| {
                root.child(self.rollout(rollout, cx))
            })
    }
}
